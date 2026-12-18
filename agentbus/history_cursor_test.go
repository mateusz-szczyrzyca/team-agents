package main

// read_messages with history shows messages; when every unread message of the session is among them, they are read
// (#986): the agent going to sleep is not woken again for a message it was already shown.

import (
	"strings"
	"testing"
)

// historyTeam stores team T with a lead and one member, both working, and returns their servers.
func historyTeam(t *testing.T, b *Bus) (lead, member *Server) {
	t.Helper()
	createTeam(t, b, "T", map[string][3]string{
		"lead": {string(TierNormal), "claude", string(MemberActive)},
		"m1":   {string(TierNormal), "opencode", string(MemberActive)},
	})
	return server(b, "lead", inTeam("T")), server(b, "m1", inTeam("T"))
}

// sleepState puts agent of team T to sleep and returns what setMemberState answered ("waking" when an unread message
// woke it).
func sleepState(t *testing.T, b *Bus, agent string) string {
	t.Helper()
	var woke string
	mustWith(t, b, func(st *State) {
		var err *CmdTeamSetError
		woke, err = setMemberState(b, st, "T", agent, MemberSleeping)
		if err != nil {
			t.Fatal(err)
		}
	})
	return woke
}

func TestAHistoryThatShowsEveryUnreadMessageMarksThemRead(t *testing.T) {
	b := newBus(t)
	woken := captureWakes(t)
	lead, member := historyTeam(t, b)
	chk(t).ok(toolResult(member.send("lead", "item 1.1 is done")))

	shown := chk(t).ok(toolResult(lead.read(6)))
	if !strings.Contains(shown, "item 1.1 is done") {
		t.Fatalf("the history lacks the unread message:\n%s", shown)
	}
	if n, serr := lead.unreadCount(); serr != nil || n != 0 {
		t.Fatalf("unread after a history that showed it: %d (%v), want 0", n, serr)
	}
	if got := sleepState(t, b, "lead"); got != "" || len(*woken) != 0 {
		t.Fatalf("the lead going to sleep was woken (%q, %v) for a message the history showed", got, *woken)
	}
	if again := chk(t).ok(toolResult(lead.read(0))); !strings.Contains(again, "No new messages.") {
		t.Fatalf("read_messages after the history shows the message again:\n%s", again)
	}
}

func TestAHistoryTooShortForAnUnreadMessageLeavesItUnread(t *testing.T) {
	b := newBus(t)
	woken := captureWakes(t)
	lead, member := historyTeam(t, b)
	chk(t).ok(toolResult(member.send("lead", "first, outside the window")))
	chk(t).ok(toolResult(member.send("lead", "second")))
	chk(t).ok(toolResult(member.send("lead", "third")))

	shown := chk(t).ok(toolResult(lead.read(1)))
	if strings.Contains(shown, "first, outside the window") {
		t.Fatalf("a history of 1 shows the first message:\n%s", shown)
	}
	if n, serr := lead.unreadCount(); serr != nil || n != 3 {
		t.Fatalf("unread after a short history: %d (%v), want 3", n, serr)
	}
	if got := sleepState(t, b, "lead"); got != "waking" || len(*woken) != 1 {
		t.Fatalf("the lead with an unshown message went to sleep unwoken (%q, %v)", got, *woken)
	}
	if again := chk(t).ok(toolResult(lead.read(0))); !strings.Contains(again, "first, outside the window") {
		t.Fatalf("read_messages after a short history lost the unshown message:\n%s", again)
	}
}
