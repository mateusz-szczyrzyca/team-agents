package main

// Tests of one request per step (#704, written first): a step of a plan that is out to a request of the same task that
// no worker runs yet is refused to a second request, whoever asks — the member by its tool or the harness for it — so
// that two requests made seconds apart do not send two workers to the same step.

import (
	"strings"
	"testing"
)

// twoFreeWorkers is the members of team T: the member m and two sleeping workers, so that no refusal comes from the
// lack of a free worker.
var twoFreeWorkers = map[string][3]string{"m": {"normal", "a", "active"}, "w": {"worker", "z", "sleeping"},
	"v": {"worker", "z", "sleeping"}}

func TestASecondRequestForAStepThatIsOutIsRefused(t *testing.T) {
	for _, status := range []HelperStatus{HelperQueued, HelperStarting} {
		t.Run(string(status), func(t *testing.T) {
			b := newBus(t)
			m := planMember(t, b, twoFreeWorkers)
			chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
			setHelperStatus(t, b, 1, status)

			err := failure(t, DelegateStepOut)(m.delegateFields(namedFields(t.TempDir())))

			if !strings.Contains(err.Message, "1.1") || !strings.Contains(err.Message, "H1") {
				t.Fatalf("the refusal should name the step and the request that has it: %q", err.Message)
			}
			mustWith(t, b, func(st *State) {
				if len(st.Helpers) != 1 {
					t.Fatalf("the refused request is not queued: %+v", st.Helpers)
				}
			})
		})
	}
}

func TestAStepIsGivenAgainOnceItsRequestHasFinished(t *testing.T) {
	for _, status := range []HelperStatus{HelperDone, HelperFailed, HelperUnclear} {
		t.Run(string(status), func(t *testing.T) {
			b := newBus(t)
			m := planMember(t, b, twoFreeWorkers)
			chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
			setHelperStatus(t, b, 1, status)
			mustWith(t, b, func(st *State) {
				st.Helpers[helperKey(1)].Verdict = VerdictUsed // a rated result does not hold the next request
			})

			chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
		})
	}
}

// TestARunningRequestDoesNotHoldItsStep keeps what the worker request process tests ask for: a requester may ask for a
// step again while its first request runs or is being checked, and a free worker takes it.
func TestARunningRequestDoesNotHoldItsStep(t *testing.T) {
	b := newBus(t)
	m := planMember(t, b, twoFreeWorkers)
	chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
	setHelperStatus(t, b, 1, HelperRunning)

	chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
}

func TestAnotherStepOrAnotherTaskIsNotHeldByAStepThatIsOut(t *testing.T) {
	b := newBus(t)
	m := planMember(t, b, twoFreeWorkers)
	chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
	mustWith(t, b, func(st *State) {
		st.Helpers[helperKey(1)].FromTask = "another-task"
	})

	chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))

	next := namedFields(t.TempDir())
	next.Step = "1.2"
	chk(t).ok(toolResult(m.delegateFields(next)))
}

// setHelperStatus sets the status of request id in the bus state of b.
func setHelperStatus(t *testing.T, b *Bus, id int64, status HelperStatus) {
	t.Helper()
	mustWith(t, b, func(st *State) {
		h := st.Helpers[helperKey(id)]
		if h == nil {
			t.Fatalf("no request H%d", id)
		}
		h.Status = status
	})
}
