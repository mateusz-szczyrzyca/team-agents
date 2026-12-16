package main

// Tests of the harness's rating of a worker result it asked for (written first): a step the harness gave out is
// rated `used` when its result is brought in or passed on, so the requester's next step is not held back by
// unrated_result. An agent's own request is never rated by the harness, and a rating already given is kept.

import "testing"

// harnessResult — H<id>, a done result of n1's request in task-n1, made by the harness (byHarness) or by the agent
func harnessResult(t *testing.T, b *Bus, id int64, byHarness bool) {
	t.Helper()
	mustWith(t, b, func(st *State) {
		if st.NextHelperID < id {
			st.NextHelperID = id
		}
		st.Helpers[helperKey(id)] = &Helper{ID: id, From: "n1", FromTask: "task-n1", Worker: "w", Request: "Goal: count",
			Status: HelperDone, Summary: "STATUS: DONE\nResult: 42", ByHarness: byHarness}
	})
}

func TestHelperRateRatesARequestTheHarnessMade(t *testing.T) {
	b := newBus(t)
	harnessResult(t, b, 1, true)
	out := chk(t).ok(toolResult(helperRate(b, 1, "used", "n")))
	if out != "rated H1" {
		t.Fatalf("answer = %q, want %q", out, "rated H1")
	}
	mustWith(t, b, func(st *State) {
		h := st.Helpers[helperKey(1)]
		if h.Verdict != VerdictUsed || h.VerdictNote != "n" {
			t.Errorf("verdict = %q note = %q, want used and n", h.Verdict, h.VerdictNote)
		}
	})
}

func TestHelperRateKeepsTheRequestersRating(t *testing.T) {
	b := newBus(t)
	harnessResult(t, b, 1, true)
	mustWith(t, b, func(st *State) {
		st.Helpers[helperKey(1)].Verdict = VerdictCorrected
		st.Helpers[helperKey(1)].VerdictNote = "x"
	})
	out := chk(t).ok(toolResult(helperRate(b, 1, "used", "n")))
	if out != "kept H1" {
		t.Fatalf("answer = %q, want %q", out, "kept H1")
	}
	mustWith(t, b, func(st *State) {
		h := st.Helpers[helperKey(1)]
		if h.Verdict != VerdictCorrected || h.VerdictNote != "x" {
			t.Errorf("verdict = %q note = %q, want corrected and x", h.Verdict, h.VerdictNote)
		}
	})
}

func TestHelperRateKeepsAnAgentsOwnRequest(t *testing.T) {
	b := newBus(t)
	harnessResult(t, b, 1, false)
	out := chk(t).ok(toolResult(helperRate(b, 1, "used", "n")))
	if out != "kept H1" {
		t.Fatalf("answer = %q, want %q", out, "kept H1")
	}
	mustWith(t, b, func(st *State) {
		if v := st.Helpers[helperKey(1)].Verdict; v != "" {
			t.Errorf("verdict = %q, want none: an agent rates its own requests", v)
		}
	})
}

func TestHelperRateRefusals(t *testing.T) {
	b := newBus(t)
	harnessResult(t, b, 1, true)
	failsWith(t, CmdHelperRateInvalidVerdict)(helperRate(b, 1, "great", ""))
	failsWith(t, CmdHelperRateNoSuchRequest)(helperRate(b, 9, "used", ""))
}

func TestTheHarnessRatingLetsTheNextRequestThrough(t *testing.T) {
	b := newBus(t)
	harnessResult(t, b, 1, true)
	n := server(b, "n1")
	failsWith(t, DelegateUnratedResult)(n.delegateFields(fields(t.TempDir())))
	chk(t).ok(toolResult(helperRate(b, 1, "used", "")))
	chk(t).ok(toolResult(n.delegateFields(fields(t.TempDir()))))
}

func TestHelperRateRatesOnlyTheNamedRequest(t *testing.T) {
	b := newBus(t)
	harnessResult(t, b, 1, true)
	harnessResult(t, b, 2, true)
	out := chk(t).ok(toolResult(helperRate(b, 2, "used", "n")))
	if out != "rated H2" {
		t.Fatalf("answer = %q, want %q", out, "rated H2")
	}
	mustWith(t, b, func(st *State) {
		if v := st.Helpers[helperKey(2)].Verdict; v != VerdictUsed {
			t.Errorf("H2 verdict = %q, want used", v)
		}
		if v := st.Helpers[helperKey(1)].Verdict; v != "" {
			t.Errorf("H1 verdict = %q, want none: only the named request is rated", v)
		}
	})
}
