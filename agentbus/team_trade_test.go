package main

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"testing"
	"time"
)

// tradeFixture records distinct bindings, member metadata and unread messages.
func tradeFixture(t *testing.T, b *Bus) {
	t.Helper()
	replacementFixture(t, b)
	replacementMessage(t, b, "T", "M", "preserved unread message")
	mustWith(t, b, func(st *State) {
		team := st.Teams["T"]
		*team.Members["L"] = TeamMember{Agent: "L", Task: "task-L", Branch: "agents/lead", Worktree: "/tmp/lead", State: MemberSleeping, Tier: TierWorker, Provider: "google", BoardSeen: 9}
		st.Cursors[messageCursor("L", "T")] = 17
	})
}

// TestTeamTradeChangesOnlyTaskBindings asserts the complete state and message log.
func TestTeamTradeChangesOnlyTaskBindings(t *testing.T) {
	b := newBus(t)
	tradeFixture(t, b)
	want := replacementState(t, b)
	a, other := want.Teams["T"].Members["L"], want.Teams["T"].Members["M"]
	a.Task, other.Task = other.Task, a.Task
	a.Branch, other.Branch = other.Branch, a.Branch
	a.Worktree, other.Worktree = other.Worktree, a.Worktree
	before, err := os.ReadFile(b.path("messages.jsonl"))
	if err != nil {
		t.Fatal(err)
	}
	wakes := captureWakes(t)
	logs := captureLogs(t)
	out, tradeErr := teamTrade(b, "T", "L", "M")
	if tradeErr != nil {
		t.Fatal(tradeErr)
	}
	if out != "TRADED L M" {
		t.Fatalf("output = %q, want TRADED L M", out)
	}
	if got := replacementState(t, b); !reflect.DeepEqual(got, want) {
		t.Fatalf("trade changed unexpected state: got %+v, want %+v", got.Teams["T"], want.Teams["T"])
	}
	after, err := os.ReadFile(b.path("messages.jsonl"))
	if err != nil {
		t.Fatal(err)
	}
	if string(after) != string(before) {
		t.Fatal("trade changed messages")
	}
	if len(*wakes) != 0 {
		t.Fatalf("trade woke members: %v", *wakes)
	}
	count := 0
	for _, r := range records(t, logs) {
		if r["event"] == "members_traded" {
			count++
			if r["level"] != "info" || r["team"] != "T" || r["a"] != "L" || r["b"] != "M" || r["a_task"] != "task-M" || r["b_task"] != "task-L" {
				t.Fatalf("trade log = %v", r)
			}
		}
	}
	if count != 1 {
		t.Fatalf("trade logs = %d, want 1", count)
	}
}

// TestTeamTradeRoutesWakeToNewTask ensures sleeping state stays with the member name.
func TestTeamTradeRoutesWakeToNewTask(t *testing.T) {
	b := newBus(t)
	tradeFixture(t, b)
	wakes := captureWakes(t)
	if _, err := teamTrade(b, "T", "L", "M"); err != nil {
		t.Fatal(err)
	}
	chk(t).ok(toolResult(server(b, "M", inTeam("T")).send("L", "wake on the traded task")))
	if !reflect.DeepEqual(*wakes, []string{"task-M"}) {
		t.Fatalf("woken tasks = %v, want [task-M]", *wakes)
	}
}

// TestTeamTradeRefusalsPreserveState covers every domain cause and either missing name.
func TestTeamTradeRefusalsPreserveState(t *testing.T) {
	cases := []struct {
		name  string            // scenario name
		team  string            // target team
		a     string            // first member
		b     string            // second member
		done  bool              // whether the team has ended
		cause CmdTeamTradeCause // expected refusal
	}{
		{"missing a", "T", "", "M", false, CmdTeamTradeMissingArgument},
		{"missing b", "T", "L", "", false, CmdTeamTradeMissingArgument},
		{"same agent", "T", "L", "L", false, CmdTeamTradeSameAgent},
		{"missing team", "missing", "L", "M", false, CmdTeamTradeNoSuchTeam},
		{"ended team", "T", "L", "M", true, CmdTeamTradeNoSuchTeam},
		{"missing first", "T", "missing", "M", false, CmdTeamTradeNoSuchMember},
		{"missing second", "T", "L", "missing", false, CmdTeamTradeNoSuchMember},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			b := newBus(t)
			tradeFixture(t, b)
			mustWith(t, b, func(st *State) { st.Teams["T"].Done = tc.done })
			want := replacementState(t, b)
			failsWith(t, tc.cause)(teamTrade(b, tc.team, tc.a, tc.b))
			if got := replacementState(t, b); !reflect.DeepEqual(got, want) {
				t.Fatal("refusal changed persisted state")
			}
		})
	}
}

// TestTeamTradeReportsStorageFailure covers the generated storage cause.
func TestTeamTradeReportsStorageFailure(t *testing.T) {
	b := newBus(t)
	if err := os.WriteFile(b.path("state.json"), []byte("invalid json"), 0600); err != nil {
		t.Fatal(err)
	}
	failsWith(t, CmdTeamTradeStorage)(teamTrade(b, "T", "L", "M"))
}

// TestTeamTradeAcceptsUnicodeNames swaps complete bindings without normalizing names.
func TestTeamTradeAcceptsUnicodeNames(t *testing.T) {
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{"旧": {"normal", "", "active"}, "新": {"worker", "", "sleeping"}})
	mustWith(t, b, func(st *State) {
		st.Teams["T"].Members["旧"].Task = "task-old"
		st.Teams["T"].Members["新"].Task = "task-new"
	})
	out, err := teamTrade(b, "T", "旧", "新")
	if err != nil {
		t.Fatal(err)
	}
	if out != "TRADED 旧 新" {
		t.Fatalf("output = %q", out)
	}
	got := replacementState(t, b).Teams["T"]
	if got.Members["旧"].Task != "task-new" || got.Members["新"].Task != "task-old" {
		t.Fatalf("tasks were not swapped: %+v", got.Members)
	}
}

// TestTeamTradeCLIShowsSwappedBindingsAndExitClasses covers the daemon-facing interface.
func TestTeamTradeCLIShowsSwappedBindingsAndExitClasses(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	bin := filepath.Join(t.TempDir(), "agentbus")
	build := exec.CommandContext(ctx, "go", "build", "-o", bin, ".") // #nosec G204 -- fixed Go command builds this package into a test-owned directory.
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build: %v\n%s", err, out)
	}
	cases := []struct {
		name string // CLI case
		team string // target team
		a    string // first agent
		b    string // second agent
		code int    // expected exit status
	}{
		{"success", "T", "L", "M", 0},
		{"no team", "missing", "L", "M", ClassNotFound.ExitCode()},
		{"no member", "T", "L", "missing", ClassNotFound.ExitCode()},
		{"same agent", "T", "L", "L", ClassInvalidArgument.ExitCode()},
		{"missing argument", "T", "", "M", ClassInvalidArgument.ExitCode()},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			b := newBus(t)
			tradeFixture(t, b)
			cmd := exec.CommandContext(ctx, bin, "team-trade", "--dir", b.dir, "--team", tc.team, "--a", tc.a, "--b", tc.b) // #nosec G204 -- binary and arguments belong to this isolated test fixture.
			cmd.Env = append(os.Environ(), "AGENTS_HOME="+t.TempDir())
			out, err := cmd.Output()
			code := 0
			if err != nil {
				var exit *exec.ExitError
				if !errors.As(err, &exit) {
					t.Fatal(err)
				}
				code = exit.ExitCode()
			}
			if code != tc.code {
				t.Fatalf("exit = %d, want %d: %v", code, tc.code, err)
			}
			if tc.code != 0 {
				if len(out) != 0 {
					t.Fatalf("refusal stdout = %q", out)
				}
				return
			}
			if string(out) != "TRADED L M\n" {
				t.Fatalf("stdout = %q", out)
			}
			get := exec.CommandContext(ctx, bin, "team-get", "--dir", b.dir, "--team", "T") // #nosec G204 -- binary and state directory belong to this isolated test fixture.
			got, err := get.Output()
			if err != nil {
				t.Fatal(err)
			}
			var team Team // decoded public team-get output
			if err := json.Unmarshal(got, &team); err != nil {
				t.Fatal(err)
			}
			a, other := team.Members["L"], team.Members["M"]
			if a.Task != "task-M" || a.Branch != "agents/member" || a.Worktree != "/tmp/member" || other.Task != "task-L" || other.Branch != "agents/lead" || other.Worktree != "/tmp/lead" {
				t.Fatalf("team-get bindings = %+v, %+v", a, other)
			}
		})
	}
}
