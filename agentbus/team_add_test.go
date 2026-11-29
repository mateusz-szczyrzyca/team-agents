package main

import (
	"strings"
	"testing"
)

// addedMemberJSON is a complete member record for team-add, as team-create's members map holds it.
const addedMemberJSON = `{"task":"task-N","branch":"agents/new","worktree":"/tmp/new","tier":"normal","state":"active","provider":"anthropic"}`

// memberSnapshot copies the members of a team by agent name, for whole-value comparisons.
func memberSnapshot(t *testing.T, b *Bus, team string) map[string]TeamMember {
	t.Helper()
	out := map[string]TeamMember{}
	st := replacementState(t, b)
	for name, m := range st.Teams[team].Members {
		out[name] = *m
	}
	return out
}

// addedMessages returns the messages of the kind member_added, in log order.
func addedMessages(t *testing.T, b *Bus) []Message {
	t.Helper()
	msgs, serr := b.messages()
	if serr != nil {
		t.Fatal(serr)
	}
	var out []Message
	for _, m := range msgs {
		if m.Kind == KindMemberAdded {
			out = append(out, m)
		}
	}
	return out
}

func TestTeamAddRefusals(t *testing.T) {
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{"L": {"normal", "", "active"}, "M": {"normal", "openai", "active"}})
	createTeam(t, b, "D", map[string][3]string{"X": {"normal", "", "done"}})
	mustWith(t, b, func(st *State) { st.Teams["D"].Done = true })

	t.Run("no such team", func(t *testing.T) {
		failsWith(t, CmdTeamAddNoSuchTeam)(teamAdd(b, "nope", "N", addedMemberJSON))
	})
	t.Run("finished team", func(t *testing.T) {
		failsWith(t, CmdTeamAddNoSuchTeam)(teamAdd(b, "D", "N", addedMemberJSON))
	})
	t.Run("the agent is already a member", func(t *testing.T) {
		failsWith(t, CmdTeamAddAlreadyMember)(teamAdd(b, "T", "M", addedMemberJSON))
	})
	t.Run("the task is already a member's", func(t *testing.T) {
		// addedMemberJSON names task-N; the member M of the fixture holds task-M, so the check is on the task too.
		failsWith(t, CmdTeamAddAlreadyMember)(teamAdd(b, "T", "M", `{"task":"task-M","branch":"agents/x","worktree":"/tmp/x","tier":"normal","state":"active"}`))
	})
	t.Run("missing team or agent", func(t *testing.T) {
		failsWith(t, CmdTeamAddMissingArgument)(teamAdd(b, "", "N", addedMemberJSON))
		failsWith(t, CmdTeamAddMissingArgument)(teamAdd(b, "T", "", addedMemberJSON))
	})
	t.Run("member JSON does not decode", func(t *testing.T) {
		failsWith(t, CmdTeamAddInvalidMember)(teamAdd(b, "T", "N", `{"task":`))
		failsWith(t, CmdTeamAddInvalidMember)(teamAdd(b, "T", "N", `{"task":"task-N","tier":"gold","state":"active"}`))
	})
	t.Run("refusals leave the team and the messages unchanged", func(t *testing.T) {
		if got := len(memberSnapshot(t, b, "T")); got != 2 {
			t.Fatalf("a refused add changed the team: %d members, want 2", got)
		}
		if got := len(addedMessages(t, b)); got != 0 {
			t.Fatalf("a refused add posted %d member_added messages, want 0", got)
		}
	})
}

func TestTeamAddAddsMember(t *testing.T) {
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{"L": {"normal", "", "active"}, "M": {"normal", "openai", "active"}})
	before := memberSnapshot(t, b, "T")

	out, err := teamAdd(b, "T", "N", addedMemberJSON)
	if err != nil {
		t.Fatal(err)
	}
	if out != "ADDED N" {
		t.Fatalf("output %q, want %q", out, "ADDED N")
	}

	after := memberSnapshot(t, b, "T")
	if len(after) != 3 {
		t.Fatalf("team has %d members, want 3", len(after))
	}
	for name, m := range before {
		if after[name] != m {
			t.Fatalf("member %s changed: %+v became %+v", name, m, after[name])
		}
	}
	want := TeamMember{Agent: "N", Task: "task-N", Branch: "agents/new", Worktree: "/tmp/new", State: MemberActive, Tier: TierNormal, Provider: "anthropic"}
	if after["N"] != want {
		t.Fatalf("new member %+v, want %+v", after["N"], want)
	}
}

func TestTeamAddPostsMemberAdded(t *testing.T) {
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{"L": {"normal", "", "active"}, "M": {"normal", "openai", "active"}})

	if _, err := teamAdd(b, "T", "N", addedMemberJSON); err != nil {
		t.Fatal(err)
	}

	added := addedMessages(t, b)
	if len(added) != 1 {
		t.Fatalf("%d member_added messages, want 1", len(added))
	}
	if added[0].To != teamRecipient("T") || added[0].From != "agentbus" {
		t.Fatalf("message from %q to %q, want from agentbus to %s", added[0].From, added[0].To, teamRecipient("T"))
	}
	const want = "N joined the team as task-N (normal): the harness gives it the next item that is ready."
	if added[0].Text != want {
		t.Fatalf("text %q, want %q", added[0].Text, want)
	}
}

func TestTeamAddNewMemberDoesNotReadBeforeItsJoin(t *testing.T) {
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{"L": {"normal", "", "active"}})
	older := replacementMessage(t, b, "T", "L", "written before the join")

	if _, err := teamAdd(b, "T", "N", addedMemberJSON); err != nil {
		t.Fatal(err)
	}

	added := addedMessages(t, b)
	if len(added) != 1 {
		t.Fatalf("%d member_added messages, want 1", len(added))
	}
	st := replacementState(t, b)
	if got := st.Cursors[messageCursor("N", "T")]; got != int64(added[0].ID) {
		t.Fatalf("new member's cursor %d, want the join notice %d (not the message before it, %d)", got, added[0].ID, older.ID)
	}
}

func TestTeamAddSameTaskIsAlreadyMember(t *testing.T) {
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{"L": {"normal", "", "active"}, "M": {"normal", "openai", "active"}})
	before := memberSnapshot(t, b, "T")

	// A different agent name with the task of the existing member M: only the task check refuses it.
	failsWith(t, CmdTeamAddAlreadyMember)(teamAdd(b, "T", "N", `{"task":"task-M","branch":"agents/x","worktree":"/tmp/x","tier":"normal","state":"active"}`))

	after := memberSnapshot(t, b, "T")
	if len(after) != len(before) || after["M"] != before["M"] {
		t.Fatalf("a refused add changed the team: %+v became %+v", before, after)
	}
}

func TestTeamAddMissingMemberIsMissingArgument(t *testing.T) {
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{"L": {"normal", "", "active"}})

	failsWith(t, CmdTeamAddMissingArgument)(teamAdd(b, "T", "N", ""))
	if got := len(memberSnapshot(t, b, "T")); got != 1 {
		t.Fatalf("a refused add changed the team: %d members, want 1", got)
	}
}

func TestTeamAddEachOldMemberReadsOneNotice(t *testing.T) {
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{"L": {"normal", "", "active"}, "M": {"normal", "openai", "active"}})

	if _, err := teamAdd(b, "T", "N", addedMemberJSON); err != nil {
		t.Fatal(err)
	}

	const notice = "joined the team as task-N"
	for _, reader := range []string{"L", "M"} {
		out, err := server(b, reader, inTeam("T")).read(0)
		if err != nil {
			t.Fatal(err)
		}
		if got := strings.Count(out, notice); got != 1 {
			t.Fatalf("%s read %d join notices, want 1:\n%s", reader, got, out)
		}
	}
	out, err := server(b, "N", inTeam("T")).read(0)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(out, notice) {
		t.Fatalf("the new member read its own join notice:\n%s", out)
	}
}
