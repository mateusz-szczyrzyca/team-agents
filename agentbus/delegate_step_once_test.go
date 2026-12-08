package main

// Tests of one request per step (#704, written first): a step of a plan that is out to an unfinished request of the
// same task is refused to a second request when one of the two is the harness's — the member asked by its tool and the
// harness gave the step for it seconds apart — so that the race does not send two workers to the same step. Two
// requests of the member itself are its own choice and are served.

import (
	"strings"
	"testing"
)

// twoFreeWorkers is the members of team T: the member m and two sleeping workers, so that no refusal comes from the
// lack of a free worker.
var twoFreeWorkers = map[string][3]string{"m": {"normal", "a", "active"}, "w": {"worker", "z", "sleeping"},
	"v": {"worker", "z", "sleeping"}}

// openStatuses are the statuses of a request that has not finished.
var openStatuses = []HelperStatus{HelperQueued, HelperStarting, HelperRunning}

func TestAMemberRequestForAStepOutToTheHarnessIsRefused(t *testing.T) {
	for _, status := range openStatuses {
		t.Run(string(status), func(t *testing.T) {
			b := newBus(t)
			m := planMember(t, b, twoFreeWorkers)
			m.harness = true
			chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
			m.harness = false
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

func TestAHarnessRequestForAStepOutToTheMemberIsRefused(t *testing.T) {
	for _, status := range openStatuses {
		t.Run(string(status), func(t *testing.T) {
			b := newBus(t)
			m := planMember(t, b, twoFreeWorkers)
			chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
			setHelperStatus(t, b, 1, status)
			m.harness = true

			failsWith(t, DelegateStepOut)(m.delegateFields(namedFields(t.TempDir())))
		})
	}
}

func TestTheHarnessMarksItsRequestAndTheMemberDoesNot(t *testing.T) {
	b := newBus(t)
	m := planMember(t, b, twoFreeWorkers)
	chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
	next := namedFields(t.TempDir())
	next.Step = "1.2"
	m.harness = true
	chk(t).ok(toolResult(m.delegateFields(next)))

	mustWith(t, b, func(st *State) {
		if st.Helpers[helperKey(1)].ByHarness || !st.Helpers[helperKey(2)].ByHarness {
			t.Fatalf("only the harness's request is marked: %+v %+v", st.Helpers[helperKey(1)], st.Helpers[helperKey(2)])
		}
	})
}

func TestTwoRequestsOfTheMemberForOneStepAreServed(t *testing.T) {
	for _, status := range openStatuses {
		t.Run(string(status), func(t *testing.T) {
			b := newBus(t)
			m := planMember(t, b, twoFreeWorkers)
			chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
			setHelperStatus(t, b, 1, status)

			chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
		})
	}
}

func TestAStepIsGivenAgainOnceItsRequestHasFinished(t *testing.T) {
	for _, status := range []HelperStatus{HelperDone, HelperFailed, HelperUnclear} {
		t.Run(string(status), func(t *testing.T) {
			b := newBus(t)
			m := planMember(t, b, twoFreeWorkers)
			m.harness = true
			chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
			m.harness = false
			setHelperStatus(t, b, 1, status)
			mustWith(t, b, func(st *State) {
				st.Helpers[helperKey(1)].Verdict = VerdictUsed // a rated result does not hold the next request
			})

			chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
		})
	}
}

func TestAnotherStepOrAnotherTaskIsNotHeldByAStepThatIsOut(t *testing.T) {
	b := newBus(t)
	m := planMember(t, b, twoFreeWorkers)
	m.harness = true
	chk(t).ok(toolResult(m.delegateFields(namedFields(t.TempDir()))))
	m.harness = false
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
