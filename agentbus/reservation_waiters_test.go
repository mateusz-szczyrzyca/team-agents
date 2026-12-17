package main

import (
	_ "embed"
	"fmt"
	"strings"
	"testing"
)

// stateBeforeReservationWaiters is a state.json with a reservation written before Reservation.Waiters existed.
//
//go:embed testdata/state-before-reservation-waiters.json
var stateBeforeReservationWaiters []byte

// unreadFreedMessages returns unread KindFreed messages addressed to s's session.
func unreadFreedMessages(t *testing.T, b *Bus, s *Server) []Message {
	t.Helper()
	var out []Message
	mustWith(t, b, func(st *State) {
		msgs, serr := b.messages()
		if serr != nil {
			t.Fatal(serr)
		}
		cur := cursor(st, s.me, s.team)
		for _, m := range msgs {
			if m.ID > cur && isForSession(st, m, s.me, s.team, s.info.Task, true) && m.Kind == KindFreed {
				out = append(out, m)
			}
		}
	})
	return out
}

// setupCrossTeamContention creates team A (holder active) and team B (waiter sleeping), reserves resource for A,
// and has B attempt to reserve it with wait_seconds=0 (getting TAKEN).
func setupCrossTeamContention(t *testing.T, b *Bus, resource string) (*Server, *Server) {
	t.Helper()
	createTeam(t, b, "A", map[string][3]string{"a": {"normal", "", "active"}})
	createTeam(t, b, "B", map[string][3]string{"b": {"normal", "", "sleeping"}})
	sa := server(b, "a", inTeam("A"))
	sb := server(b, "b", inTeam("B"))

	if out := chk(t).ok(toolResult(sa.reserve(resource, "gate", 0))); !strings.HasPrefix(out, "OK: reserved") {
		t.Fatalf("holder reserve: %s", out)
	}
	if out := chk(t).ok(toolResult(sb.reserve(resource, "tests", 0))); !strings.HasPrefix(out, "TAKEN") {
		t.Fatalf("waiter reserve should be TAKEN, got: %s", out)
	}
	return sa, sb
}

// assertWaiterWokenWithFreed verifies that waiter received one unread KindFreed message for resource and was woken.
func assertWaiterWokenWithFreed(t *testing.T, b *Bus, waiter *Server, woken *[]string, resource string) {
	t.Helper()
	wantText := resource + " is free now"
	freed := unreadFreedMessages(t, b, waiter)
	if len(freed) != 1 {
		t.Fatalf("got %d unread KindFreed messages for %s (%+v), want 1", len(freed), waiter.info.Task, freed)
	}
	if freed[0].Text != wantText || freed[0].Task != waiter.info.Task || freed[0].To != waiter.me {
		t.Fatalf("freed message = %+v, want to=%q task=%q text=%q", freed[0], waiter.me, waiter.info.Task, wantText)
	}
	if len(*woken) != 1 || (*woken)[0] != waiter.info.Task {
		t.Fatalf("woken = %v, want [%s]", *woken, waiter.info.Task)
	}
}

func TestReleaseWakesAWaiterOfAnotherTeam(t *testing.T) {
	b := newBus(t)
	woken := captureWakes(t)
	sa, sb := setupCrossTeamContention(t, b, "rust-tests")

	chk(t).ok(toolResult(sa.release("rust-tests")))

	assertWaiterWokenWithFreed(t, b, sb, woken, "rust-tests")

	// After B reads its messages, takes the reservation, and releases it, B is not notified as a waiter.
	chk(t).ok(toolResult(sb.read(0)))
	if out := chk(t).ok(toolResult(sb.reserve("rust-tests", "now mine", 0))); !strings.HasPrefix(out, "OK: reserved") {
		t.Fatalf("new holder reserve: %s", out)
	}
	chk(t).ok(toolResult(sb.release("rust-tests")))
	if got := unreadFreedMessages(t, b, sb); len(got) != 0 {
		t.Fatalf("new holder should not be told when releasing its own reservation, got %+v", got)
	}
}

func TestFreedReachesWaitersWhenTheHolderRunEnds(t *testing.T) {
	b := newBus(t)
	woken := captureWakes(t)
	sa, sb := setupCrossTeamContention(t, b, "rust-tests")

	sa.unregister()

	assertWaiterWokenWithFreed(t, b, sb, woken, "rust-tests")
}

func TestFreedReachesWaitersOnGC(t *testing.T) {
	b := newBus(t)
	woken := captureWakes(t)
	sa, sb := setupCrossTeamContention(t, b, "rust-tests")

	// Mark the holder as gone (no PID, no presence), then trigger gc on the next locked call.
	mustWith(t, b, func(st *State) {
		st.Reservations["rust-tests"].PID = 0
		delete(st.Agents, sa.me)
	})
	mustWith(t, b, func(*State) {})

	assertWaiterWokenWithFreed(t, b, sb, woken, "rust-tests")
}

func TestFreedReachesWaitersOnCLIRelease(t *testing.T) {
	b := newBus(t)
	woken := captureWakes(t)
	_, sb := setupCrossTeamContention(t, b, "rust-tests")

	cmdRelease([]string{"--dir", b.dir, "rust-tests"})

	assertWaiterWokenWithFreed(t, b, sb, woken, "rust-tests")
}

func TestAWaiterIsRecordedOnce(t *testing.T) {
	b := newBus(t)
	sa := server(b, "a")
	sb := server(b, "b")

	if out := chk(t).ok(toolResult(sa.reserve("rust-tests", "gate", 0))); !strings.HasPrefix(out, "OK: reserved") {
		t.Fatalf("holder reserve: %s", out)
	}
	for range 2 {
		if out := chk(t).ok(toolResult(sb.reserve("rust-tests", "", 0))); !strings.HasPrefix(out, "TAKEN") {
			t.Fatalf("waiter reserve should be TAKEN, got: %s", out)
		}
	}
	mustWith(t, b, func(st *State) {
		r := st.Reservations["rust-tests"]
		if r == nil || len(r.Waiters) != 1 || r.Waiters[0].Agent != "b" || r.Waiters[0].Task != "task-b" {
			t.Fatalf("waiters after two refusals = %+v, want 1 waiter (b/task-b)", r)
		}
	})

	// 16 more distinct tasks refused (17 total): capped at 16 waiters.
	for i := 2; i <= 17; i++ {
		name := fmt.Sprintf("agent-%d", i)
		s := server(b, name)
		if out := chk(t).ok(toolResult(s.reserve("rust-tests", "", 0))); !strings.HasPrefix(out, "TAKEN") {
			t.Fatalf("waiter %d reserve should be TAKEN, got: %s", i, out)
		}
	}
	mustWith(t, b, func(st *State) {
		r := st.Reservations["rust-tests"]
		if r == nil || len(r.Waiters) != 16 {
			t.Fatalf("waiters after 17 distinct refusals = %d, want 16", len(r.Waiters))
		}
	})
}

func TestStateBeforeReservationWaitersLoads(t *testing.T) {
	b := installState(t, stateBeforeReservationWaiters)
	st, serr := b.load()
	if serr != nil {
		t.Fatalf("load failed: %v", serr)
	}
	r := st.Reservations["rust-tests"]
	if r == nil || r.Agent != "codex-1" || r.Task != "task-codex-1" || len(r.Waiters) != 0 {
		t.Fatalf("reservation from pre-waiters state = %+v, want codex-1/task-codex-1 with no waiters", r)
	}
}

func TestReleaseWakesWaiterWithDifferentResourceName(t *testing.T) {
	b := newBus(t)
	woken := captureWakes(t)
	sa, sb := setupCrossTeamContention(t, b, "probe-1")

	chk(t).ok(toolResult(sa.release("probe-1")))

	assertWaiterWokenWithFreed(t, b, sb, woken, "probe-1")
}

func TestReleaseWakesEveryWaiterAcrossTeams(t *testing.T) {
	b := newBus(t)
	woken := captureWakes(t)
	sa, sb := setupCrossTeamContention(t, b, "rust-tests")
	createTeam(t, b, "C", map[string][3]string{"c": {"normal", "", "sleeping"}})
	sc := server(b, "c", inTeam("C"))
	if out := chk(t).ok(toolResult(sc.reserve("rust-tests", "tests", 0))); !strings.HasPrefix(out, "TAKEN") {
		t.Fatalf("second waiter reserve should be TAKEN, got: %s", out)
	}

	chk(t).ok(toolResult(sa.release("rust-tests")))

	for _, waiter := range []*Server{sb, sc} {
		freed := unreadFreedMessages(t, b, waiter)
		if len(freed) != 1 {
			t.Fatalf("got %d unread KindFreed messages for %s (%+v), want 1", len(freed), waiter.info.Task, freed)
		}
		if freed[0].Text != "rust-tests is free now" || freed[0].Task != waiter.info.Task || freed[0].To != waiter.me {
			t.Fatalf("freed message = %+v, want to=%q task=%q text=%q", freed[0], waiter.me, waiter.info.Task, "rust-tests is free now")
		}
	}
	if len(*woken) != 2 || (*woken)[0] != sb.info.Task || (*woken)[1] != sc.info.Task {
		t.Fatalf("woken = %v, want [%s %s]", *woken, sb.info.Task, sc.info.Task)
	}
}
