package main

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"
)

// TestDelegateStepCLI exercises the real subcommand with an isolated bus and a fake harness.
func TestDelegateStepCLI(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	bin := filepath.Join(t.TempDir(), "agentbus")
	build := exec.CommandContext(ctx, "go", "build", "-o", bin, ".") // #nosec G204 -- fixed Go compiler builds this package into a test-owned directory.
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build: %v\n%s", err, out)
	}
	for _, tc := range []struct {
		name   string        // scenario being checked
		step   string        // the plan step when the flag is given
		named  bool          // whether --for is explicitly given
		worker bool          // whether the team has a free worker
		cause  DelegateCause // zero for success
	}{
		{name: "step", step: "1.1", named: true, worker: true},
		{name: "legacy"},
		{name: "empty step", named: true, worker: true, cause: DelegateMissingFor},
		{name: "unknown step", step: "9.9", named: true, worker: true, cause: DelegateNoSuchStep},
		{name: "no worker", step: "1.1", named: true, cause: DelegateNoFreeWorker},
	} {
		t.Run(tc.name, func(t *testing.T) {
			b := newBus(t)
			members := map[string][3]string{"m": {"normal", "a", "active"}}
			if tc.worker {
				members["w"] = [3]string{"worker", "z", "sleeping"}
			}
			createTeam(t, b, "T", members)
			home := t.TempDir()
			harness := filepath.Join(home, "harness")
			script := `#!/bin/sh
set -eu
if [ "$1" = _dispatch-helpers ]; then exit 0; fi
printf '%s\n' "$@" > "$AGENTS_HOME/check-args"
if [ "$5" = 9.9 ]; then
 printf 'REFUSED NO-SUCH-STEP\nThe step is absent.\n'
else
 printf 'ACCEPTED\nStep 1.1 Write it\nRequest files: docs/guide.md\nRequest check: exists docs/guide.md\nDo: Write the guide.\n'
fi
`
			if err := os.WriteFile(harness, []byte(script), 0o700); err != nil { // #nosec G306 -- the fake harness must be executable; only the test user can access it.
				t.Fatal(err)
			}
			plan := planPath(t)
			args := []string{"delegate", "--dir", b.dir, "--team", "T", "--as", "m", "--task", "a", "--repo", "example", "--branch", "main", "--worktree", home, "--agent-cmd", harness, "--home", home, "--request", "Legacy request", "--context", "Legacy context"}
			if tc.named {
				args = append(args, "--plan", plan, "--for", tc.step, "--files", "docs/guide.md", "--check", "exists docs/guide.md", "--do", "Write the guide.", "--goal", "Write a guide: żółć", "--workdir", home, "--steps", "Write docs/guide.md", "--returns", "The guide commit")
			}
			cmd := exec.CommandContext(ctx, bin, args...) // #nosec G204 -- binary and all arguments belong to this isolated fixture.
			cmd.Env = append(os.Environ(), "AGENTS_HOME="+home)
			out, err := cmd.Output()
			if tc.cause != 0 {
				var exit *exec.ExitError
				if !errors.As(err, &exit) || exit.ExitCode() != tc.cause.info().class.ExitCode() {
					t.Fatalf("exit = %v, stdout = %q; want %v", err, out, tc.cause.info().class)
				}
				mustWith(t, b, func(st *State) {
					if len(st.Helpers) != 0 {
						t.Fatalf("refusal queued requests: %+v", st.Helpers)
					}
				})
				return
			}
			if err != nil {
				t.Fatalf("delegate: %v; output %q", err, out)
			}
			if !strings.HasPrefix(string(out), "Request H1 accepted.") || strings.Count(string(out), "\n") != 1 {
				t.Fatalf("stdout = %q; want one request ID line", out)
			}
			mustWith(t, b, func(st *State) {
				h := st.Helpers["1"]
				if h == nil || h.Status != HelperQueued || h.Step != tc.step || h.From != "m" || h.FromTask != "a" || h.Repo != "example" || h.Branch != "main" || h.Worktree != home {
					t.Fatalf("queued request = %+v", h)
				}
				if !tc.named {
					if h.Request != "Legacy request" || h.Context != "Legacy context" {
						t.Fatalf("legacy request = %+v", h)
					}
				} else {
					if !reflect.DeepEqual(h.Files, []string{"docs/guide.md"}) || h.Check != "exists docs/guide.md" || h.Doing != "Write the guide." || !strings.Contains(h.Request, "Goal: Write a guide: żółć") || !strings.Contains(h.Request, "Steps:\nWrite docs/guide.md") || !strings.Contains(h.Request, "Return: The guide commit") || h.Context != "Working directory: "+home {
						t.Fatalf("step request = %+v", h)
					}
				}
			})
			if tc.named {
				got, readErr := os.ReadFile(filepath.Join(home, "check-args")) // #nosec G304 -- reads the fake harness's record inside this test's temporary home.
				if readErr != nil {
					t.Fatal(readErr)
				}
				want := strings.Join([]string{"_delegation-check", "--plan", plan, "--for", tc.step, "--files", "docs/guide.md", "--check", "exists docs/guide.md", "--do", "Write the guide.", ""}, "\n")
				if string(got) != want {
					t.Fatalf("harness arguments = %q; want %q", got, want)
				}
			}
		})
	}
}
