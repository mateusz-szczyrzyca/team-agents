package main

import (
	"strings"
	"testing"
	"time"
)

// waitResult is what a tool call that may wait returned, with how long it took.
type waitResult struct {
	text    string
	err     error
	elapsed time.Duration
}

// within runs a waiting tool call and fails the test when it has not returned after limit. The call runs in its own
// goroutine; one that never returns is abandoned (the test binary exits after the failure).
func within(t *testing.T, limit time.Duration, call func() (string, error)) waitResult {
	t.Helper()
	done := make(chan waitResult, 1)
	start := time.Now()
	go func() {
		text, err := call()
		done <- waitResult{text: text, err: err, elapsed: time.Since(start)}
	}()
	select {
	case r := <-done:
		if r.err != nil {
			t.Fatalf("the call failed: %v", r.err)
		}
		return r
	case <-time.After(limit):
		t.Fatalf("the call did not return within %s", limit)
		return waitResult{}
	}
}

// outTeam creates team T with a waiting member "w", a sender "s" in state sender, and a third member "x".
func outTeam(t *testing.T, sender MemberState) *Bus {
	t.Helper()
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{
		"w": {"normal", "anthropic", "active"},
		"s": {"normal", "openai", string(sender)},
		"x": {"normal", "google", "active"},
	})
	return b
}

func TestWaitForMessageFromAMemberThatIsOutReturnsAtOnce(t *testing.T) {
	for _, out := range []MemberState{MemberDone, MemberStopped, MemberHung, MemberExcluded} {
		t.Run(string(out), func(t *testing.T) {
			b := outTeam(t, out)
			w := server(b, "w", inTeam("T"))
			r := within(t, 5*time.Second, func() (string, error) { return toolResult(w.waitForMessage("s", 600, false)) })
			if !strings.Contains(r.text, "s will not write: its task is "+string(out)) {
				t.Fatalf("the answer does not name the member and its state %s: %q", out, r.text)
			}
		})
	}
}

func TestWaitForMessageEndsWhenTheSenderGoesOutDuringTheWait(t *testing.T) {
	b := outTeam(t, MemberActive)
	w := server(b, "w", inTeam("T"))
	flipped := make(chan *StorageError, 1)
	time.AfterFunc(3*time.Second, func() {
		flipped <- b.locked(func(st *State) { st.Teams["T"].Members["s"].State = MemberDone })
	})
	r := within(t, 20*time.Second, func() (string, error) { return toolResult(w.waitForMessage("s", 30, false)) })
	if serr := <-flipped; serr != nil {
		t.Fatal(serr)
	}
	if !strings.Contains(r.text, "s will not write: its task is done") {
		t.Fatalf("the wait ended without the reason: %q", r.text)
	}
	if r.elapsed >= 15*time.Second {
		t.Fatalf("the wait took %s, it should end soon after the sender went out", r.elapsed)
	}
}

func TestWaitForMessageFromASleepingOrPausedMemberStillWaits(t *testing.T) {
	for _, state := range []MemberState{MemberSleeping, MemberPaused} {
		t.Run(string(state), func(t *testing.T) {
			b := outTeam(t, state)
			w := server(b, "w", inTeam("T"))
			r := within(t, 15*time.Second, func() (string, error) { return toolResult(w.waitForMessage("s", 3, false)) })
			if !strings.Contains(r.text, "No new messages") {
				t.Fatalf("a %s sender must not end the wait: %q", state, r.text)
			}
			if r.elapsed < 2500*time.Millisecond {
				t.Fatalf("the wait ended after %s, before its timeout", r.elapsed)
			}
		})
	}
}

func TestWaitForMessageReturnsTheUnreadMessagesWithTheReason(t *testing.T) {
	b := outTeam(t, MemberDone)
	w, x := server(b, "w", inTeam("T")), server(b, "x", inTeam("T"))
	chk(t).ok(toolResult(x.send("w", "the build is green")))
	r := within(t, 5*time.Second, func() (string, error) { return toolResult(w.waitForMessage("s", 600, false)) })
	if !strings.Contains(r.text, "s will not write: its task is done") || !strings.Contains(r.text, "the build is green") {
		t.Fatalf("the answer lacks the reason or the unread message: %q", r.text)
	}
	if again := chk(t).ok(toolResult(w.read(0))); !strings.Contains(again, "No new messages") {
		t.Fatalf("the cursor did not move, the message is unread again: %q", again)
	}
}

func TestWaitForMessageFromANonMemberIsUnchanged(t *testing.T) {
	for _, from := range []string{"human", "inv-1", "stranger", ""} {
		t.Run("from="+from, func(t *testing.T) {
			b := outTeam(t, MemberDone)
			w := server(b, "w", inTeam("T"))
			r := within(t, 15*time.Second, func() (string, error) { return toolResult(w.waitForMessage(from, 3, false)) })
			if !strings.Contains(r.text, "No new messages") {
				t.Fatalf("a wait for %q must run to its timeout: %q", from, r.text)
			}
			if r.elapsed < 2500*time.Millisecond {
				t.Fatalf("the wait for %q ended after %s, before its timeout", from, r.elapsed)
			}
		})
	}
}

func TestReserveWaitForAHolderThatIsOutAnswersTakenAtOnce(t *testing.T) {
	b := outTeam(t, MemberActive)
	holder, w := server(b, "s", inTeam("T")), server(b, "w", inTeam("T"))
	chk(t).ok(toolResult(holder.reserve("probe-1", "flash", 0)))
	mustWith(t, b, func(st *State) { st.Teams["T"].Members["s"].State = MemberDone })
	r := within(t, 5*time.Second, func() (string, error) { return toolResult(w.reserve("probe-1", "", 600)) })
	if !strings.HasPrefix(r.text, "TAKEN") || !strings.Contains(r.text, string(MemberDone)) {
		t.Fatalf("the answer is not TAKEN with the holder's state: %q", r.text)
	}
	mustWith(t, b, func(st *State) {
		if res := st.Reservations["probe-1"]; res == nil || res.Agent != "s" {
			t.Fatalf("the reservation is no longer the holder's: %#v", res)
		}
	})
}

func TestWaitEndedMemberOutIsLogged(t *testing.T) {
	logs := captureLogs(t)
	b := outTeam(t, MemberStopped)
	w := server(b, "w", inTeam("T"))
	within(t, 5*time.Second, func() (string, error) { return toolResult(w.waitForMessage("s", 600, false)) })
	for _, r := range records(t, logs) {
		if r["event"] == string(LogWaitEndedMemberOut) {
			if r["agent"] != "w" || r["team"] != "T" || r["from"] != "s" || r["state"] != "stopped" {
				t.Fatalf("the record has wrong fields: %v", r)
			}
			return
		}
	}
	t.Fatalf("no wait_ended_member_out record:\n%s", logs)
}

func TestReserveWithoutAWaitAgainstAHolderThatIsOutKeepsTheOldAnswer(t *testing.T) {
	logs := captureLogs(t)
	b := outTeam(t, MemberActive)
	holder, w := server(b, "s", inTeam("T")), server(b, "w", inTeam("T"))
	chk(t).ok(toolResult(holder.reserve("probe-1", "flash", 0)))
	mustWith(t, b, func(st *State) { st.Teams["T"].Members["s"].State = MemberDone })
	got := chk(t).ok(toolResult(w.reserve("probe-1", "", 0)))
	if !strings.HasPrefix(got, "TAKEN") || !strings.HasSuffix(got, ". You can message that agent or retry with wait_seconds.") {
		t.Fatalf("a reserve without a wait must keep the usual TAKEN answer: %q", got)
	}
	for _, r := range records(t, logs) {
		if r["event"] == string(LogWaitEndedMemberOut) {
			t.Fatalf("no wait ended, yet the event was logged: %v", r)
		}
	}
}

func TestReserveWaitEndedMemberOutIsLogged(t *testing.T) {
	logs := captureLogs(t)
	b := outTeam(t, MemberActive)
	holder, w := server(b, "s", inTeam("T")), server(b, "w", inTeam("T"))
	chk(t).ok(toolResult(holder.reserve("probe-1", "flash", 0)))
	mustWith(t, b, func(st *State) { st.Teams["T"].Members["s"].State = MemberHung })
	within(t, 5*time.Second, func() (string, error) { return toolResult(w.reserve("probe-1", "", 600)) })
	for _, r := range records(t, logs) {
		if r["event"] == string(LogWaitEndedMemberOut) {
			if r["agent"] != "w" || r["team"] != "T" || r["from"] != "s" || r["state"] != "hung" {
				t.Fatalf("the record has wrong fields: %v", r)
			}
			return
		}
	}
	t.Fatalf("no wait_ended_member_out record:\n%s", logs)
}
