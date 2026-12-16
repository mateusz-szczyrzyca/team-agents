// Collaboration: qualification quiz, team task board and worker requests.
//
// Quiz: the coordinator asks one precise question (quiz_start), members answer
// privately (quiz_answer — answers do NOT go to the bus), the coordinator grades
// (quiz_results) and excludes those who failed (team_exclude).
//
// Board: team subtasks (easy — for workers, normal — for normal models).
// Adding an item wakes one sleeping member who can take it.
//
// Requests (delegate): a normal agent — also outside a team — hands a simple task to a free
// worker; the `agent` script starts the worker as a helper task and the result comes back
// as a message to the requester.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

// quizSeconds is the time members have to answer the qualification quiz; later answers count as failed.
const quizSeconds = 60

// QuizAnswer is a member's private quiz answer (never posted to the message log).
type QuizAnswer struct {
	Answer string    `json:"answer"` // the answer exactly as submitted
	At     Timestamp `json:"at"`     // submission time
	Secs   int       `json:"secs"`   // seconds after the question was asked (> quizSeconds = late)
}

// Quiz is the team's qualification round: the coordinator asks one precise question and
// grades the answers; members who fail are excluded for this task.
type Quiz struct {
	Question string                 `json:"question"` // the question, including the required answer format
	AskedBy  string                 `json:"asked_by"` // the coordinator who asked it
	AskedAt  Timestamp              `json:"asked_at"` // when it was asked (for display)
	Answers  map[string]*QuizAnswer `json:"answers"`  // by member name
}

// BoardItem is a subtask on the team board.
type BoardItem struct {
	ID       string      `json:"id"`                 // "B<n>"
	Title    string      `json:"title"`              // short description shown in board_list
	Details  string      `json:"details"`            // exactly what to do and how to return the result
	Level    BoardLevel  `json:"level"`              // easy (for workers) | normal (for normal models)
	Status   BoardStatus `json:"status"`             // todo | claimed | done
	Creator  string      `json:"creator"`            // receives the result as a message
	Assignee string      `json:"assignee,omitempty"` // who claimed it
	For      string      `json:"for,omitempty"`      // the only member that may claim it ("" = anyone at its level)
	Result   string      `json:"result,omitempty"`   // the result submitted with board_done
	Updated  Timestamp   `json:"updated"`            // last change
	Progress string      `json:"progress,omitempty"` // the claimant's latest progress note (board_progress), kept when the item goes back
	Previous string      `json:"previous,omitempty"` // who held the item before it went back to the board
}

// Helper is a worker request created with delegate: a normal model hands a simple task to a
// free worker; the `agent` script starts the worker as a helper task on a copy of the
// requester's branch and sends the result back as a message.
type Helper struct {
	Recovery   bool   `json:"recovery,omitempty"`    // new local requests use durable execution ownership
	AttemptRun string `json:"attempt_run,omitempty"` // optional execution fence; absent keeps legacy settlement

	Requires  []string    `json:"requires,omitempty"`   // required declared capabilities; absent means ordinary local delegation
	BaseSHA   string      `json:"base_sha,omitempty"`   // requester HEAD captured at delegation time
	RemoteJob *JobRequest `json:"remote_job,omitempty"` // immutable verified submission retained for retry

	ID          int64           `json:"id"`                     // sequential number shown as "H<ID>"
	From        string          `json:"from"`                   // requesting agent
	FromTask    string          `json:"from_task"`              // requesting task
	Repo        string          `json:"repo"`                   // repository name
	Branch      string          `json:"branch"`                 // requester's branch (the helper starts from its tip)
	Worktree    string          `json:"worktree"`               // requester's worktree (read-only for the helper)
	Request     string          `json:"request"`                // what to do and in what form to return the result
	Context     string          `json:"context"`                // paths, commands, what to look for
	Status      HelperStatus    `json:"status"`                 // queued | starting | running | done | failed | unclear
	Worker      string          `json:"worker,omitempty"`       // assigned worker agent
	HelperTask  string          `json:"helper_task,omitempty"`  // task ID of the helper run
	Summary     string          `json:"summary,omitempty"`      // result text sent back to the requester
	Created     Timestamp       `json:"created"`                // when the request was made
	Verdict     FeedbackVerdict `json:"verdict,omitempty"`      // the requester's rating of a done result
	VerdictNote string          `json:"verdict_note,omitempty"` // what was wrong with a corrected or discarded result
	AnsweredBy  int64           `json:"answered_by,omitempty"`  // the request that answered this unclear one's questions
	FollowsUp   int64           `json:"follows_up,omitempty"`   // the unclear request whose questions this one answers
	Step        string          `json:"step,omitempty"`         // the step of the requester's plan the work is for (absent: a request before a step existed, or the old form)
	Files       []string        `json:"files,omitempty"`        // the paths the worker may write, as the request named them (absent: the old form)
	Check       string          `json:"check,omitempty"`        // what shows the result right: a command or "exists PATH" (absent: no check)
	Doing       string          `json:"doing,omitempty"`        // what to do, in the requester's words (absent: the old form)
	ByHarness   bool            `json:"by_harness,omitempty"`   // the harness made it for the requester's plan step (absent: the requester or an older bus)
}

// AgentCheckVerdict is the harness's answer to a check the bus asks it (runAgentCheck).
type AgentCheckVerdict int

const (
	AgentCheckYes     AgentCheckVerdict = iota // the harness allows it: exit 0
	AgentCheckNo                               // the harness refuses it: exit agentCheckRefusal; its output says why
	AgentCheckUnknown                          // no answer: no harness configured, it failed otherwise, or it timed out
)

// agentCheckRefusal is the exit status by which the harness refuses: not 1, which any failure of the script under
// set -e gives — a failing harness must not be taken for a refusal.
const agentCheckRefusal = 3

// agentCheckTimeout bounds a check the bus waits for.
const agentCheckTimeout = 60 * time.Second

// agentCheckFn asks the harness a check and waits for its answer; a variable so that tests can intercept it.
var agentCheckFn = runAgentCheck

// runAgentCheck runs `agentCmd args...` (AGENTS_HOME=home) and waits at most agentCheckTimeout: its verdict, its
// output, and for AgentCheckUnknown the failure.
func runAgentCheck(agentCmd, home string, args ...string) (AgentCheckVerdict, string, *ProcessError) {
	if agentCmd == "" {
		return AgentCheckUnknown, "", processErr("agent", nil, "no --agent-cmd configured")
	}
	ctx, cancel := context.WithTimeout(context.Background(), agentCheckTimeout)
	defer cancel()
	cmd := exec.CommandContext(ctx, agentCmd, args...) //nolint:gosec // G204: the operator configures the local agent command; no shell is involved.
	cmd.Env = append(os.Environ(), "AGENTS_HOME="+home)
	out, err := cmd.CombinedOutput()
	text := strings.TrimSpace(string(out))
	if err == nil {
		return AgentCheckYes, text, nil
	}
	var exit *exec.ExitError
	if errors.As(err, &exit) && ctx.Err() == nil && exit.ExitCode() == agentCheckRefusal {
		return AgentCheckNo, text, nil
	}
	return AgentCheckUnknown, text, processErr(agentCmd, err, "the check %v gave no answer", args)
}

// agentCmdFn runs an `agent` subcommand in the background; a variable so that tests can intercept it.
var agentCmdFn = spawnAgentCmd

// spawnAgentCmd runs `agent <args>` in the background, detached (like waking). A failure is a side effect:
// the calling operation has already succeeded, so it is logged, not returned.
func spawnAgentCmd(agentCmd, home string, args ...string) {
	spawnAgentCmdWith("", agentCmd, home, args...)
}

// spawnAgentCmdWith uses an optional explicit launcher and retains the missing-command diagnostic.
func spawnAgentCmdWith(setsid, agentCmd, home string, args ...string) {
	if agentCmd == "" {
		warnSideEffect("spawn agent", processErr("agent", nil, "no --agent-cmd configured"), "args", args)
		return
	}
	spawnDetachedWith(home, setsid, agentCmd, args...)
}

// spawnDetached starts `program args...` detached from this process (setsid -f when available), with
// AGENTS_HOME set. Start and exit failures are logged as *ProcessError side effects.
func spawnDetached(home, program string, args ...string) {
	spawnDetachedWith(home, "", program, args...)
}

// spawnDetachedWith uses a supplied launcher directly, without fallback to a PATH lookup.
func spawnDetachedWith(home, setsid, program string, args ...string) {
	cmd := exec.Command(program, args...) //nolint:gosec // G204: the operator configures the local agent command; no shell is involved.
	if setsid != "" {
		cmd = exec.Command(setsid, append([]string{"-f", program}, args...)...) // #nosec G204 -- explicitly configured absolute launcher wraps the operator-selected command without a shell.
	} else if _, err := exec.LookPath("setsid"); err == nil {
		cmd = exec.Command("setsid", append([]string{"-f", program}, args...)...) //nolint:gosec // G204: fixed setsid wraps the same operator-configured command.
	}
	cmd.Env = append(os.Environ(), "AGENTS_HOME="+home)
	if err := cmd.Start(); err != nil {
		warnSideEffect("spawn", processErr(program, err, "cannot start %s", program), "args", args)
		return
	}
	go func() {
		if err := cmd.Wait(); err != nil {
			warnSideEffect("spawn", processErr(program, err, "%s exited with an error", program), "args", args)
		}
	}()
}

// leadCheck is the result of requireLead.
type leadCheck int

const (
	leadOK             leadCheck = iota // the caller coordinates its team
	leadNotInTeam                       // the caller is not in a team
	leadNotCoordinator                  // the caller is a member, but another agent (or nobody yet) coordinates
)

// requireLead returns the caller's team and whether the caller is its coordinator. Each operation turns a
// failed check into its own cause.
func (s *Server) requireLead(st *State) (*Team, leadCheck) {
	t := s.myTeam(st)
	if t == nil {
		return nil, leadNotInTeam
	}
	if t.Lead != s.me {
		return t, leadNotCoordinator
	}
	return t, leadOK
}

// notCoordinatorMessage explains who coordinates.
func notCoordinatorMessage(lead string) string {
	if lead == "" {
		lead = "nobody yet"
	}
	return fmt.Sprintf("only the coordinator (%s) can do this", lead)
}

// ---------------------------------------------------------------- qualification quiz

// quizAge returns how many whole seconds ago the quiz question was asked.
func quizAge(q *Quiz) int { return int(time.Since(q.AskedAt.Time).Seconds()) }

// quizStart (MCP quiz_start): the coordinator asks the team its qualification question.
func (s *Server) quizStart(question string) (string, *QuizStartError) {
	question = strings.TrimSpace(question)
	if question == "" {
		return "", opErr(QuizStartMissingQuestion, "%s", missing("question"))
	}
	err := transact(s.bus, QuizStartStorage, func(st *State) *QuizStartError {
		s.touch(st)
		t, check := s.requireLead(st)
		switch check {
		case leadNotInTeam:
			return opErr(QuizStartNotInTeam, "you are not in a team")
		case leadNotCoordinator:
			return opErr(QuizStartNotCoordinator, "%s", notCoordinatorMessage(t.Lead))
		}
		if t.Quiz != nil {
			return opErr(QuizStartAlreadyHeld, "the quiz has already taken place in this team (see quiz_results)")
		}
		if t.Resumed != "" {
			return opErr(QuizStartResumedTeam, "the team has been resumed — members already passed the quiz, skip it")
		}
		t.Quiz = &Quiz{Question: question, AskedBy: s.me, AskedAt: Now(), Answers: map[string]*QuizAnswer{}}
		_, serr := s.bus.post(st, s.me, teamRecipient(t.ID), EventQuizQuestion{Question: question, Seconds: quizSeconds})
		return fromStorage(QuizStartStorage, serr)
	})
	if err != nil {
		return "", err
	}
	return fmt.Sprintf("Quiz started. In %d s call quiz_results(wait=true) and grade the answers.", quizSeconds), nil
}

// quizAnswer (MCP quiz_answer): a member submits its final, private answer.
func (s *Server) quizAnswer(answer string) (string, *QuizAnswerError) {
	answer = strings.TrimSpace(answer)
	if answer == "" {
		return "", opErr(QuizAnswerMissingAnswer, "%s", missing("answer"))
	}
	var secs int
	err := transact(s.bus, QuizAnswerStorage, func(st *State) *QuizAnswerError {
		s.touch(st)
		t := s.myTeam(st)
		switch {
		case t == nil:
			return opErr(QuizAnswerNotInTeam, "you are not in a team")
		case t.Quiz == nil:
			return opErr(QuizAnswerNoQuiz, "no quiz in progress — wait for the coordinator's question")
		case t.Lead == s.me:
			return opErr(QuizAnswerCoordinatorAnswers, "the coordinator does not answer the quiz")
		case t.Quiz.Answers[s.me] != nil:
			return opErr(QuizAnswerAlreadyAnswered, "you already answered — the answer is final")
		}
		secs = quizAge(t.Quiz)
		t.Quiz.Answers[s.me] = &QuizAnswer{Answer: answer, At: Now(), Secs: secs}
		return nil
	})
	if err != nil {
		return "", err
	}
	if secs > quizSeconds {
		return fmt.Sprintf("Answer accepted, but LATE (%d s > %d s). Wait for the coordinator's decision.", secs, quizSeconds), nil
	}
	return fmt.Sprintf("Answer accepted (after %d s). Wait for the coordinator's decision (wait_for_message).", secs), nil
}

// quizResults (MCP quiz_results): the coordinator sees all answers with timings; with wait it
// blocks until everyone answered or the time limit passed.
func (s *Server) quizResults(wait bool) (string, *QuizResultsError) {
	for {
		var sb strings.Builder
		complete := false
		err := transact(s.bus, QuizResultsStorage, func(st *State) *QuizResultsError {
			s.touch(st)
			t, check := s.requireLead(st)
			switch check {
			case leadNotInTeam:
				return opErr(QuizResultsNotInTeam, "you are not in a team")
			case leadNotCoordinator:
				return opErr(QuizResultsNotCoordinator, "%s", notCoordinatorMessage(t.Lead))
			}
			if t.Quiz == nil {
				return opErr(QuizResultsNoQuiz, "no quiz has taken place yet (quiz_start)")
			}
			elapsed := quizAge(t.Quiz)
			missing := 0
			fmt.Fprintf(&sb, "Question: %s\nTime since the question was asked: %d s (limit %d s)\n\n", t.Quiz.Question, elapsed, quizSeconds)
			for _, n := range t.names() {
				m := t.Members[n]
				if n == t.Lead || m.State == MemberExcluded {
					continue
				}
				a := t.Quiz.Answers[n]
				if a == nil {
					missing++
					fmt.Fprintf(&sb, "- %s: NO ANSWER\n", n)
					continue
				}
				late := ""
				if a.Secs > quizSeconds {
					late = " (LATE)"
				}
				fmt.Fprintf(&sb, "- %s: %q after %d s%s\n", n, a.Answer, a.Secs, late)
			}
			complete = missing == 0 || elapsed >= quizSeconds
			return nil
		})
		if err != nil {
			return "", err
		}
		if complete || !wait {
			return sb.String() + "\nGrade strictly against your reference answer. No answer or a late answer = fail. " +
				"Exclude everyone who failed: team_exclude(agent, reason).", nil
		}
		time.Sleep(2 * time.Second)
	}
}

// teamExclude (MCP team_exclude): the coordinator excludes a member; its claimed board items return to "todo".
func (s *Server) teamExclude(agent, reason string) (string, *TeamExcludeError) {
	err := transact(s.bus, TeamExcludeStorage, func(st *State) *TeamExcludeError {
		s.touch(st)
		t, check := s.requireLead(st)
		switch check {
		case leadNotInTeam:
			return opErr(TeamExcludeNotInTeam, "you are not in a team")
		case leadNotCoordinator:
			return opErr(TeamExcludeNotCoordinator, "%s", notCoordinatorMessage(t.Lead))
		}
		m := t.Members[agent]
		if m == nil || agent == s.me {
			return opErr(TeamExcludeNotMember, "%s is not a member of your team (or it is you)", agent)
		}
		m.State = MemberExcluded
		t.releaseItemsOf(agent)
		if _, serr := s.bus.postIn(st, t.ID, s.me, agent, EventExcludedNotice{Team: t.ID, Reason: reason}); serr != nil {
			return fromStorage(TeamExcludeStorage, serr)
		}
		_, serr := s.bus.post(st, "agentbus", teamRecipient(t.ID), EventMemberExcluded{Member: agent, Reason: reason})
		return fromStorage(TeamExcludeStorage, serr)
	})
	if err != nil {
		return "", err
	}
	return "Excluded " + agent + ".", nil
}

// ---------------------------------------------------------------- task board

// sortedBoardIDs returns the board item IDs in creation order ("B2" before "B10": shorter IDs first).
func (t *Team) sortedBoardIDs() []string {
	ids := make([]string, 0, len(t.Board))
	for id := range t.Board {
		ids = append(ids, id)
	}
	sort.Slice(ids, func(i, j int) bool {
		if len(ids[i]) != len(ids[j]) {
			return len(ids[i]) < len(ids[j])
		}
		return ids[i] < ids[j]
	})
	return ids
}

// releaseItemsOf returns every item claimed by agent to "todo", and frees every item designated for it and not yet
// claimed (nobody else may take one while it is reserved); it returns their IDs.
func (t *Team) releaseItemsOf(agent string) []string {
	var released []string
	for _, id := range t.sortedBoardIDs() {
		it := t.Board[id]
		if it.Assignee == agent && it.Status == BoardClaimed {
			it.Status, it.Assignee, it.Previous, it.Updated = BoardTodo, "", agent, Now()
			if it.For == agent { // designated for it too: for nobody now, or nobody could take it
				it.For = ""
			}
			released = append(released, id)
		} else if it.For == agent && it.Status == BoardTodo {
			it.For, it.Previous, it.Updated = "", agent, Now()
			released = append(released, id)
		}
	}
	if len(released) > 0 {
		t.bumpBoard()
	}
	return released
}

// tierForLevel returns the tier that should take items of a level.
func tierForLevel(l BoardLevel) Tier {
	if l == LevelEasy {
		return TierWorker
	}
	return TierNormal
}

// wakeOne wakes one sleeping member of the given tier. It balances providers: it picks the member
// from the provider that currently has the fewest working members (tie — alphabetical order).
func (b *Bus) wakeOne(t *Team, tier Tier, except string) {
	busy := map[string]int{}
	for _, m := range t.Members {
		if m.State.Working() {
			busy[m.Provider]++
		}
	}
	var pick *TeamMember
	for _, n := range t.names() {
		m := t.Members[n]
		if n == except || m.State != MemberSleeping || m.Tier != tier {
			continue
		}
		if pick == nil || busy[m.Provider] < busy[pick.Provider] {
			pick = m
		}
	}
	if pick != nil {
		pick.State = MemberWaking
		pick.BoardSeen = t.BoardRev
		b.wakeMember(t, pick.Task)
	}
}

// wakeDesignated wakes the member an item is designated to, if it sleeps.
func (b *Bus) wakeDesignated(t *Team, name string) {
	if m := t.Members[name]; m != nil && m.State == MemberSleeping {
		m.State = MemberWaking
		m.BoardSeen = t.BoardRev
		b.wakeMember(t, m.Task)
	}
}

// boardAdd adds an open board item (see boardAddFor).
func (s *Server) boardAdd(title, details, level string) (string, *BoardAddError) {
	return s.boardAddFor(title, details, level, "")
}

// boardAddFor (MCP board_add) adds a board item and wakes one sleeping member who can take it: the designated
// member when forMember is given, otherwise one of the matching tier.
func (s *Server) boardAddFor(title, details, level, forMember string) (string, *BoardAddError) {
	forMember = strings.TrimSpace(forMember)
	title = strings.TrimSpace(title)
	if title == "" {
		return "", opErr(BoardAddMissingTitle, "%s", missing("title"))
	}
	lvl, verr := parseBoardLevel(level)
	if verr != nil {
		return "", fromValue(BoardAddInvalidLevel, verr)
	}
	var id string
	err := transact(s.bus, BoardAddStorage, func(st *State) *BoardAddError {
		s.touch(st)
		t := s.myTeam(st)
		if t == nil {
			return opErr(BoardAddNotInTeam, "the board exists only in a team — outside a team use delegate")
		}
		if forMember != "" {
			m := t.Members[forMember]
			if m == nil || m.State == MemberExcluded {
				return opErr(BoardAddUnknownMember, "%s is not a member of your team (see team_status)", forMember)
			}
			if m.Tier == TierWorker && lvl != LevelEasy {
				return opErr(BoardAddForWorkerNeedsEasy, "%s is a worker: items for workers must be level easy", forMember)
			}
		}
		if t.Board == nil {
			t.Board = map[string]*BoardItem{}
		}
		t.NextBID++
		id = "B" + strconv.Itoa(t.NextBID)
		t.Board[id] = &BoardItem{ID: id, Title: title, Details: strings.TrimSpace(details), Level: lvl, Status: BoardTodo,
			Creator: s.me, For: forMember, Updated: Now()}
		t.bumpBoard()
		if _, serr := s.bus.post(st, s.me, "all", EventBoardItemAdded{ID: id, Level: lvl, Title: title, For: forMember}); serr != nil {
			return fromStorage(BoardAddStorage, serr)
		}
		if forMember != "" {
			s.bus.wakeDesignated(t, forMember)
		} else {
			s.bus.wakeOne(t, tierForLevel(lvl), s.me)
		}
		return nil
	})
	if err != nil {
		return "", err
	}
	return fmt.Sprintf("Added %s (%s). The result will arrive as a message from whoever does it.", id, lvl), nil
}

// boardList (MCP board_list) renders the team board.
func (s *Server) boardList() (string, *BoardListError) {
	var sb strings.Builder
	err := transact(s.bus, BoardListStorage, func(st *State) *BoardListError {
		s.touch(st)
		t := s.myTeam(st)
		if t == nil {
			return opErr(BoardListNotInTeam, "you are not in a team")
		}
		if me := t.Members[s.me]; me != nil {
			me.BoardSeen = t.BoardRev // the member has now seen every item on the board
		}
		ids := t.sortedBoardIDs()
		if len(ids) == 0 {
			sb.WriteString("The board is empty.\n")
		}
		for _, id := range ids {
			it := t.Board[id]
			who := ""
			if it.Assignee != "" {
				who = " → " + it.Assignee
			}
			if it.For != "" && it.Status == BoardTodo {
				who = " — for " + it.For + " only"
			}
			fmt.Fprintf(&sb, "- %s [%s, %s%s] %s (from %s)\n", id, it.Level, it.Status, who, it.Title, it.Creator)
			if it.Status != BoardDone && it.Details != "" {
				fmt.Fprintf(&sb, "    %s\n", strings.ReplaceAll(it.Details, "\n", "\n    "))
			}
			if it.Previous != "" && it.Status != BoardDone {
				fmt.Fprintf(&sb, "    previously: %s — continue from its branch unless its progress note says otherwise\n", it.Previous)
			}
			if it.Progress != "" && it.Status != BoardDone {
				fmt.Fprintf(&sb, "    progress: %s\n", trunc(it.Progress, 400))
			}
			if it.Status == BoardDone && it.Result != "" {
				fmt.Fprintf(&sb, "    result: %s\n", trunc(it.Result, 300))
			}
		}
		return nil
	})
	if err != nil {
		return "", err
	}
	return sb.String(), nil
}

// boardClaim (MCP board_claim) assigns a "todo" item to the caller (workers may claim only easy items).
func (s *Server) boardClaim(id string) (string, *BoardClaimError) {
	var it BoardItem
	err := transact(s.bus, BoardClaimStorage, func(st *State) *BoardClaimError {
		s.touch(st)
		t := s.myTeam(st)
		if t == nil {
			return opErr(BoardClaimNotInTeam, "you are not in a team")
		}
		item := t.Board[strings.TrimSpace(id)]
		if item == nil {
			return opErr(BoardClaimNoSuchItem, "no board item %s (see board_list)", id)
		}
		if item.For != "" && item.For != s.me && item.Status == BoardTodo {
			return opErr(BoardClaimReservedForOther, "%s is reserved for %s", item.ID, item.For)
		}
		if me := t.Members[s.me]; me != nil && me.Tier == TierWorker && item.Level != LevelEasy {
			return opErr(BoardClaimWorkerNeedsEasy, "as a worker you only take easy items")
		}
		if item.Status != BoardTodo {
			return opErr(BoardClaimAlreadyTaken, "%s is already %s (by %s)", item.ID, item.Status, item.Assignee)
		}
		item.Status, item.Assignee, item.Updated = BoardClaimed, s.me, Now()
		it = *item
		return nil
	})
	if err != nil {
		return "", err
	}
	return fmt.Sprintf("You take %s: %s\n%s\nWhen done: board_done(%s, result).", it.ID, it.Title, it.Details, it.ID), nil
}

// boardDone (MCP board_done) stores the result and sends it to the item's creator.
func (s *Server) boardDone(id, result string) (string, *BoardDoneError) {
	return s.boardDoneWith(id, result, "")
}

// gateNotVerified marks the result of an item submitted with a gate exception, for whoever requested it.
const gateNotVerified = "⚠ gate not verified — "

// boardDoneWith is board_done with its gate: a local agent whose item's work changed code submits its result only
// when the harness finds a gate pass of its HEAD (gateCheck); gateException — a reason outside the work — lets it
// through without asking, marked gateNotVerified.
func (s *Server) boardDoneWith(id, result, gateException string) (string, *BoardDoneError) {
	result = strings.TrimSpace(result)
	if result == "" {
		return "", opErr(BoardDoneMissingResult, "%s", missing("result"))
	}
	if gateException = strings.TrimSpace(gateException); gateException != "" {
		result = gateNotVerified + gateException + "\n\n" + result
	} else if err := s.gateCheck(); err != nil {
		return "", err
	}
	var done string
	err := transact(s.bus, BoardDoneStorage, func(st *State) *BoardDoneError {
		s.touch(st)
		t := s.myTeam(st)
		if t == nil {
			return opErr(BoardDoneNotInTeam, "you are not in a team")
		}
		it := t.Board[strings.TrimSpace(id)]
		if it == nil || it.Assignee != s.me {
			return opErr(BoardDoneNotYourItem, "%s is not your item", id)
		}
		it.Status, it.Result, it.Updated = BoardDone, result, Now()
		done = it.ID
		if it.Creator == s.me {
			return nil
		}
		_, serr := s.bus.postIn(st, s.team, s.me, it.Creator, EventBoardResult{ID: it.ID, Title: it.Title, Result: result})
		return fromStorage(BoardDoneStorage, serr)
	})
	if err != nil {
		return "", err
	}
	return "Result saved for " + done + ". Check board_list before you sleep — there may be something for you.", nil
}

// gateCheck asks the harness whether this agent may submit an item's result: agent _board_done_check <task>. A remote
// member (its worktree is on its node) and an agent without a task directory are not checked; a harness that gives
// no answer lets the result through, logged.
func (s *Server) gateCheck() *BoardDoneError {
	if s.remote != "" || s.taskDir == "" {
		return nil
	}
	task := filepath.Base(s.taskDir)
	verdict, out, perr := agentCheckFn(s.agentCmd, s.home, "_board_done_check", task)
	switch verdict {
	case AgentCheckYes:
		return nil
	case AgentCheckNo:
		return opErr(BoardDoneGateNotPassed, "%s", out)
	case AgentCheckUnknown:
		warnSideEffect("board_done gate check", perr, "task", task, "output", out)
	}
	return nil
}

// boardRelease (MCP board_release) returns a claimed item to "todo" with a note to its creator.
// boardProgress (MCP board_progress) records how far the caller got with its claimed item — what is done, the
// last commit, what comes next. The note stays with the item when it goes back to the board, for whoever takes
// it over.
func (s *Server) boardProgress(id, note string) (string, *BoardProgressError) {
	note = strings.TrimSpace(note)
	if note == "" {
		return "", opErr(BoardProgressEmptyNote, "the progress note is empty")
	}
	id = strings.TrimSpace(id)
	err := transact(s.bus, BoardProgressStorage, func(st *State) *BoardProgressError {
		s.touch(st)
		t := s.myTeam(st)
		if t == nil {
			return opErr(BoardProgressNotInTeam, "you are not in a team")
		}
		it := t.Board[id]
		if it == nil || it.Assignee != s.me || it.Status != BoardClaimed {
			return opErr(BoardProgressNotYourItem, "%s is not your item", id)
		}
		it.Progress, it.Updated = note+" ("+s.me+", "+Now().String()+")", Now()
		t.bumpBoard()
		return nil
	})
	if err != nil {
		return "", err
	}
	return "Progress on " + id + " recorded.", nil
}

func (s *Server) boardRelease(id, note string) (string, *BoardReleaseError) {
	var released string
	err := transact(s.bus, BoardReleaseStorage, func(st *State) *BoardReleaseError {
		s.touch(st)
		t := s.myTeam(st)
		if t == nil {
			return opErr(BoardReleaseNotInTeam, "you are not in a team")
		}
		it := t.Board[strings.TrimSpace(id)]
		if it == nil || it.Assignee != s.me {
			return opErr(BoardReleaseNotYourItem, "%s is not your item", id)
		}
		it.Status, it.Assignee, it.Previous, it.Updated = BoardTodo, "", s.me, Now()
		t.bumpBoard()
		if note != "" {
			it.Details += "\n[returned by " + s.me + ": " + note + "]"
		}
		released = it.ID
		_, serr := s.bus.postIn(st, s.team, s.me, it.Creator, EventBoardReturned{ID: it.ID, Title: it.Title, Note: note})
		return fromStorage(BoardReleaseStorage, serr)
	})
	if err != nil {
		return "", err
	}
	return "Returned " + released + " to the board.", nil
}

// ---------------------------------------------------------------- worker requests (delegate)

// delegate (MCP delegate) queues a worker request and spawns the `agent` helper dispatcher.
// boardInstructionRE matches a request that tells a worker to use the board: its tools by name, claiming a board
// item, or taking "the newest easy item" — a worker has no board tools and sees nothing of the team's board.
var boardInstructionRE = regexp.MustCompile(`(?i)\bboard_(claim|done|progress|list|add)\b` +
	`|\bclaim\b[^.\n]{0,40}\bboard item\b` +
	`|\b(newest|next|latest)\s+(easy\s+board|easy|board)\s+item\b`)

// FeedbackVerdict is a requester's rating of a worker's done result (delegation_feedback).
type FeedbackVerdict string

const (
	VerdictUsed      FeedbackVerdict = "used"      // the result was used as it came
	VerdictCorrected FeedbackVerdict = "corrected" // the result was used after fixing it
	VerdictDiscarded FeedbackVerdict = "discarded" // the result could not be used
)

// Valid reports whether v is one of the verdicts.
func (v FeedbackVerdict) Valid() bool {
	return v == VerdictUsed || v == VerdictCorrected || v == VerdictDiscarded
}

// delegationFeedback (MCP delegation_feedback) records the requester's rating of a worker's done result: a worker's
// "done" said nothing of whether its result was right. A corrected or discarded result needs a note; a result is rated
// once, by its requester.
func (s *Server) delegationFeedback(id, verdict, note string) (string, *DelegationFeedbackError) {
	v := FeedbackVerdict(strings.TrimSpace(verdict))
	if !v.Valid() {
		return "", opErr(DelegationFeedbackInvalidVerdict, "verdict %q: used, corrected or discarded", verdict)
	}
	note = strings.TrimSpace(note)
	if v != VerdictUsed && note == "" {
		return "", opErr(DelegationFeedbackMissingNote, "a %s result needs a note: what was wrong with it", v)
	}
	n, err := strconv.ParseInt(strings.TrimPrefix(strings.TrimSpace(id), "H"), 10, 64)
	if err != nil || n <= 0 {
		return "", opErr(DelegationFeedbackNoSuchRequest, "%q is no request (H<n>)", id)
	}
	serr := transact(s.bus, DelegationFeedbackStorage, func(st *State) *DelegationFeedbackError {
		h := st.Helpers[helperKey(n)]
		switch {
		case h == nil:
			return opErr(DelegationFeedbackNoSuchRequest, "no worker request H%d", n)
		case h.From != s.me:
			return opErr(DelegationFeedbackNotYours, "H%d is %s's request", n, h.From)
		case h.Status != HelperDone:
			return opErr(DelegationFeedbackNotDone, "H%d is %s: only a done result is rated", n, h.Status)
		case h.Verdict != "":
			return opErr(DelegationFeedbackAlreadyRated, "H%d was rated %s already", n, h.Verdict)
		}
		h.Verdict, h.VerdictNote = v, note
		return nil
	})
	if serr != nil {
		return "", serr
	}
	return fmt.Sprintf("H%d rated %s.", n, v), nil
}

// rated — " rated <verdict>" for a rated result (after its state in a listing), else nothing
func rated(h *Helper) string {
	if h.Verdict == "" {
		return ""
	}
	return " rated " + string(h.Verdict)
}

// unratedResults lists the done worker results of the agent's current task it has not rated, sorted (H<n>).
func unratedResults(st *State, me, task string) []string {
	var ids []int64
	for _, h := range st.Helpers {
		if h.From == me && h.FromTask == task && h.Status == HelperDone && h.Verdict == "" {
			ids = append(ids, h.ID)
		}
	}
	sort.Slice(ids, func(i, j int) bool { return ids[i] < ids[j] })
	out := make([]string, len(ids))
	for i, id := range ids {
		out[i] = fmt.Sprintf("H%d", id)
	}
	return out
}

// DelegateFields is a worker request as the delegate tool takes it: the worker sees nothing but what it says.
type DelegateFields struct {
	Goal      string   // what the work is for, in a sentence
	Workdir   string   // the absolute path of the directory the worker works in
	Steps     string   // the exact commands or actions, one a line
	Returns   string   // what to return, and in what form
	Terms     string   // definitions, "term: meaning" one a line, of what the worker cannot know
	Requires  []string // capabilities the worker's node must have
	AnswersTo string   // "H<n>": the requester's unclear request whose worker's questions this one answers
	Answers   string   // the answers to those questions (required with AnswersTo)
	Step      string   // the step of the requester's plan the work is for; empty for an agent without a plan
	Files     string   // the paths the worker may read and write, as a step's Files: line lists them
	Check     string   // how the result is shown to be right, as a step's Check: line
	Doing     string   // what to do, in the requester's words
}

// harnessIDRE matches the harness's identifiers — a round (R12, R10B), a board item (B80), a request (H1091) — which
// a worker cannot know; PR71 or SHA-like words are not matched.
var harnessIDRE = regexp.MustCompile(`\b[RBH][0-9]+[A-Z]?\b`)

// delegateFields (MCP delegate) checks a request's fields and composes from them what the worker gets: requests
// resting on the requester's own words came back UNCLEAR (H1091, H1093). Required: goal, workdir (absolute; an
// existing directory for a local agent — a remote member's worktree is on its node), steps, returns; a harness
// identifier in goal, steps or returns needs its definition in terms.
func (s *Server) delegateFields(f DelegateFields) (string, *DelegateError) {
	for _, req := range []struct{ name, value string }{
		{"goal", f.Goal}, {"workdir", f.Workdir}, {"steps", f.Steps}, {"returns", f.Returns},
	} {
		if strings.TrimSpace(req.value) == "" {
			return "", opErr(DelegateMissingField, "the request's %s is empty: a worker sees only the request — give "+
				"its goal, workdir (an absolute path), steps (exact commands) and what it returns", req.name)
		}
	}
	dir := strings.TrimSpace(f.Workdir)
	if !filepath.IsAbs(dir) {
		return "", opErr(DelegateWorkdirInvalid, "workdir %q is not an absolute path", dir)
	}
	if s.remote == "" {
		if fi, err := os.Stat(dir); err != nil || !fi.IsDir() {
			return "", opErr(DelegateWorkdirInvalid, "workdir %s is not an existing directory", dir)
		}
	}
	if st, serr := s.bus.load(); serr != nil {
		return "", fromStorage(DelegateStorage, serr)
	} else if unrated := unratedResults(st, s.me, s.info.Task); len(unrated) > 0 {
		return "", opErr(DelegateUnratedResult, "first rate your task's worker results — %s: delegation_feedback(id, "+
			"verdict: used | corrected | discarded, note: what was wrong, for the last two)", strings.Join(unrated, ", "))
	}
	var step string
	if strings.TrimSpace(s.plan) != "" {
		named, why := s.planCheck(f)
		if why != nil {
			return "", why
		}
		step = named
	}
	var follows int64
	var first *Helper
	if at := strings.TrimSpace(f.AnswersTo); at != "" {
		if strings.TrimSpace(f.Answers) == "" {
			return "", opErr(DelegateMissingField, "answers_to %s needs answers: the answers to its worker's questions", at)
		}
		n, err := strconv.ParseInt(strings.TrimPrefix(at, "H"), 10, 64)
		if err != nil || n <= 0 {
			return "", opErr(DelegateAnswersToInvalid, "answers_to %q is no request (H<n>)", at)
		}
		st, serr := s.bus.load()
		if serr != nil {
			return "", fromStorage(DelegateStorage, serr)
		}
		if first = st.Helpers[helperKey(n)]; answerable(first, s.me) != "" {
			return "", opErr(DelegateAnswersToInvalid, "H%d: %s", n, answerable(first, s.me))
		}
		follows = n
	}
	var undefined []string
	seen := map[string]bool{}
	for _, id := range harnessIDRE.FindAllString(f.Goal+"\n"+f.Steps+"\n"+f.Returns+"\n"+f.Answers, -1) {
		if seen[id] {
			continue
		}
		seen[id] = true
		if !regexp.MustCompile(`(?m)^\s*` + regexp.QuoteMeta(id) + `\s*:`).MatchString(f.Terms) {
			undefined = append(undefined, id)
		}
	}
	if len(undefined) > 0 {
		return "", opErr(DelegateUndefinedTerm, "the worker cannot know %s: define each in terms (\"%s: what it is\"), "+
			"or say what is meant instead", strings.Join(undefined, ", "), undefined[0])
	}
	request := "Goal: " + strings.TrimSpace(f.Goal) + "\n\nSteps:\n" + strings.TrimSpace(f.Steps) +
		"\n\nReturn: " + strings.TrimSpace(f.Returns)
	if step != "" {
		request = strings.TrimPrefix(step, acceptedLine) + "\n\n" + request
	}
	context := "Working directory: " + dir
	if terms := strings.TrimSpace(f.Terms); terms != "" {
		context += "\n\nTerms:\n" + terms
	}
	if first != nil {
		context += fmt.Sprintf("\n\nThis request follows H%d, which its worker could not do without answers.\n"+
			"H%d's request:\n%s\n\nIts worker's questions:\n%s\n\nThe answers:\n%s", follows, follows,
			trunc(first.Request, 2000), trunc(first.Summary, 2000), strings.TrimSpace(f.Answers))
	}
	// Only a request the harness accepted for a step carries it; after NO-PLAN the request is in the old form.
	var named DelegateFields
	if step != "" {
		named.Step = strings.TrimSpace(f.Step)
		named.Files, named.Check, named.Doing = f.Files, f.Check, f.Doing
	}
	return s.delegateWith(request, context, follows, named, f.Requires...)
}

// acceptedKeyword is what `agent _delegation-check` prints first when it accepts a request.
const acceptedKeyword = "ACCEPTED"

// noPlanKeyword is what `agent _delegation-check` prints when the requester's plan file is not there: the request is
// one of an agent without a plan.
const noPlanKeyword = "NO-PLAN"

// acceptedLine starts what planCheck keeps of an accepted answer: the harness's output, quoted as it came.
const acceptedLine = acceptedKeyword + "\n"

// planCheck asks the harness, at the moment of the request, whether the request names a step of the requester's
// plan: agent _delegation-check reads the plan file and the [plan] check_refuse then. It returns what the worker
// reads — the step quoted as the plan has it, then the request's own pieces —, nothing when the plan file is not there
// (the request is in the old form), or the cause of the first missing or wrong one. A harness that gives no answer is a failure of the check, never an accepted request: nothing is queued
// when it cannot say the request is complete.
func (s *Server) planCheck(f DelegateFields) (string, *DelegateError) {
	if s.agentCmd == "" || s.home == "" {
		return "", opErr(DelegateCheckFailed, "no harness is configured for this run (--agent-cmd and --home): "+
			"the request cannot be checked against your plan — end this run and start it again from `agent`")
	}
	step, files, check, doing := strings.TrimSpace(f.Step), strings.TrimSpace(f.Files), strings.TrimSpace(f.Check), strings.TrimSpace(f.Doing)
	// The harness is asked first: only it knows whether the plan file is there, and a run without one sends the old
	// form, whose four pieces are not required.
	verdict, out, perr := agentCheckFn(s.agentCmd, s.home, "_delegation-check", "--plan", s.plan, "--for", step,
		"--files", files, "--check", check, "--do", doing)
	switch verdict {
	case AgentCheckYes:
	case AgentCheckNo, AgentCheckUnknown:
		return "", &DelegateError{Cause: DelegateCheckFailed, Message: fmt.Sprintf("the harness could not check the "+
			"request against your plan: %s", trunc(strings.TrimSpace(out), 500)), Err: perr}
	}
	lines := strings.Split(strings.TrimSpace(out), "\n")
	head := strings.TrimSpace(lines[0])
	advice := ""
	if len(lines) > 1 {
		advice = strings.TrimSpace(strings.Join(lines[1:], " "))
	}
	if head == noPlanKeyword {
		return "", nil
	}
	if why := delegatePlanMissing(step, files, check, doing); why != nil {
		return "", why
	}
	switch head {
	case acceptedKeyword:
		// Everything the harness printed after ACCEPTED is the step and the request's pieces, quoted as they came; the
		// step the request is for is its own `for`.
		return acceptedLine + strings.TrimSpace(strings.Join(lines[1:], "\n")), nil
	}
	cause := delegatePlanCause(strings.TrimPrefix(head, "REFUSED "))
	return "", opErr(cause, "%s", trunc(advice, 1000))
}

// delegatePlanMissing refuses a request of an agent with a plan that lacks one of its four pieces: planCheck asks it
// after the harness has answered that the plan file is there (any answer but NO-PLAN). Each missing piece has its own
// cause and says what to add.
func delegatePlanMissing(step, files, check, doing string) *DelegateError {
	switch {
	case step == "":
		return opErr(DelegateMissingFor, "the request names no step of your plan: add for, the ID of a step still to "+
			"do or in hand (2.3), and the worker gets the step in full")
	case files == "":
		return opErr(DelegateMissingFiles, "the request names no files: add files, the paths the worker may read and "+
			"write, comma-separated, relative to the repository, no globs")
	case check == "":
		return opErr(DelegateMissingCheck, "the request names no check: add check, a command or `exists PATH` that "+
			"shows the result is right (never reviewer, never the repository's gate)")
	case doing == "":
		return opErr(DelegateMissingDo, "the request says nothing to do: add do, what the worker is to do, in your words")
	}
	return nil
}

// delegatePlanCause is the cause of the refusal keyword of `agent _delegation-check`, which is part of the
// interface between the bus and the harness.
func delegatePlanCause(keyword string) DelegateCause {
	switch keyword {
	case "MISSING-STEP":
		return DelegateMissingFor
	case "MISSING-FILES":
		return DelegateMissingFiles
	case "MISSING-CHECK":
		return DelegateMissingCheck
	case "MISSING-DO":
		return DelegateMissingDo
	case "NO-SUCH-STEP":
		return DelegateNoSuchStep
	case "STEP-CLOSED":
		return DelegateStepClosed
	case "PATH-OUTSIDE":
		return DelegatePathOutside
	case "CHECK-REFUSED":
		return DelegateCheckRefused
	case "PLAN-UNREADABLE":
		return DelegatePlanUnreadable
	default:
		return DelegateCheckFailed
	}
}

// answerable says why request h cannot be answered by requester me (empty: it can): it must be me's own, unclear,
// and not answered yet.
func answerable(h *Helper, me string) string {
	switch {
	case h == nil:
		return "no such request"
	case h.From != me:
		return "not your request"
	case h.Status != HelperUnclear:
		return fmt.Sprintf("its state is %s, not unclear", h.Status)
	case h.AnsweredBy != 0:
		return fmt.Sprintf("answered already, by H%d", h.AnsweredBy)
	}
	return ""
}

func (s *Server) delegate(request, context string, requires ...string) (string, *DelegateError) {
	return s.delegateWith(request, context, 0, DelegateFields{}, requires...)
}

// delegateWith is delegate for a request that may answer an unclear one (follows: its ID, or 0): checked again, and
// both linked, in the transaction that writes the new request.
func (s *Server) delegateWith(request, context string, follows int64, named DelegateFields, requires ...string) (string, *DelegateError) {
	if s.tier == TierWorker {
		return "", opErr(DelegateNotNormalTier, "delegate is for normal models: a worker does its own job and "+
			"hands nothing on")
	}
	request = strings.TrimSpace(request)
	if request == "" {
		return "", opErr(DelegateMissingRequest, "%s", missing("request"))
	}
	if boardInstructionRE.MatchString(request + "\n" + context) {
		return "", opErr(DelegateBoardInstruction, "a worker has no board tools and sees nothing of the board: it cannot "+
			"claim, read or finish a board item. Copy into the request what the item asks — absolute paths, the exact "+
			"commands, what to return — and keep the item yourself (board_claim), finishing it (board_done) when the result arrives")
	}
	caps, cerr := canonicalJobCapabilities(requires)
	if cerr != nil {
		return "", opErr(DelegateInvalidCapabilities, "%v", cerr)
	}
	sha := "" // ordinary local requests preserve the existing no-Git path
	if len(caps) > 0 {
		git := callNodeGit
		if s.bus.programs.git != "" {
			git = func(root string, args ...string) ([]byte, *ProcessError) {
				return runGitProgram(s.bus.programs.git, root, args...)
			}
		}
		out, perr := git(s.info.Worktree, "rev-parse", "--verify", "HEAD^{commit}")
		if perr != nil {
			return "", &DelegateError{Cause: DelegateSnapshotFailed, Message: perr.Error(), Err: perr}
		}
		sha = strings.ToLower(strings.TrimSpace(string(out)))
		if !validJobSHA(sha) {
			return "", opErr(DelegateSnapshotFailed, "cannot capture a valid requester HEAD commit")
		}
	}
	var id int64
	err := transact(s.bus, DelegateStorage, func(st *State) *DelegateError {
		s.touch(st)
		// A request for a step of a plan is checked in the transaction that queues it: two requests at once cannot
		// both take the last free worker.
		if named.Step != "" {
			team := st.Teams[s.team]
			if team != nil || len(s.workers) > 0 {
				var free int
				if s.skipWorkspaceScan {
					// Under full Landlock sandboxing, AGENTS_HOME/tasks is intentionally unreadable;
					// bus-state checks still run here and the unsandboxed daemon enforces unsettled-workspace guards.
					free = freeWorkersState(st, team, s.workers)
				} else {
					free = freeWorkersState(st, team, s.workers, s.tasksDir)
				}
				if free <= 0 {
					msg := fmt.Sprintf("no worker of the pool is free now: do step %s yourself, or ask again for a later step", named.Step)
					if len(s.workers) == 0 || (team != nil && teamHasWorkers(team)) {
						msg = fmt.Sprintf("no worker of your team is free now: do step %s yourself, or ask again for a later step", named.Step)
					}
					return opErr(DelegateNoFreeWorker, "%s", msg)
				}
			}
			// The member's own request and the harness's request for it can race (#704): one step, one worker.
			if held := s.stepOutTo(st, named.Step); held != 0 {
				return opErr(DelegateStepOut, "step %s is with H%d already: wait for its result (wait_for_message), "+
					"or ask for another step", named.Step, held)
			}
		}
		st.NextHelperID++
		if follows != 0 {
			first := st.Helpers[helperKey(follows)]
			if why := answerable(first, s.me); why != "" {
				return opErr(DelegateAnswersToInvalid, "H%d: %s", follows, why)
			}
			first.AnsweredBy = st.NextHelperID
		}
		h := &Helper{Recovery: true, ID: st.NextHelperID, From: s.me, FromTask: s.info.Task, Repo: s.info.Repo, Branch: s.info.Branch,
			Worktree: s.info.Worktree, Request: request, Context: strings.TrimSpace(context), Status: HelperQueued, Created: Now(), Requires: caps, BaseSHA: sha,
			FollowsUp: follows, Step: named.Step, Files: requestFiles(named.Files), Check: strings.TrimSpace(named.Check),
			Doing: strings.TrimSpace(named.Doing), ByHarness: s.harness}
		st.Helpers[helperKey(h.ID)] = h
		id = h.ID
		_, serr := s.bus.post(st, s.me, "all", EventWorkerRequest{ID: h.ID, Request: request})
		return fromStorage(DelegateStorage, serr)
	})
	if err != nil {
		return "", err
	}
	if s.bus.programs.setsid == "" {
		agentCmdFn(s.agentCmd, s.home, "_dispatch-helpers")
	} else {
		spawnAgentCmdWith(s.bus.programs.setsid, s.agentCmd, s.home, "_dispatch-helpers")
	}
	if len(caps) > 0 {
		return fmt.Sprintf("Request H%d accepted with capabilities %s at commit %s. The local dispatcher or node daemon will route it; the result returns as a helper message.", id, strings.Join(caps, ","), sha), nil
	}
	return fmt.Sprintf("Request H%d accepted. The worker gets the state of your branch's last commit and the path to your worktree "+
		"(read-only). The result will arrive as a message from the worker (wait_for_message) — meanwhile do your own work.", id), nil
}

// stepOutTo is the lowest ID of an unfinished (queued, starting or running) request of task for step that races the
// request about to be made — one of the two is the harness's (#704: the member and the harness asked seconds apart) —
// or 0 when no such request exists. Two requests of the requester itself are its own choice and are served (the worker
// request process tests ask for a step again while its first request runs). A finished request frees the step.
func (s *Server) stepOutTo(st *State, step string) int64 {
	var held int64
	for _, h := range st.Helpers {
		races := s.harness || h.ByHarness
		if races && h.FromTask == s.info.Task && h.Step == step && h.Status.Open() && (held == 0 || h.ID < held) {
			held = h.ID
		}
	}
	return held
}

// requestFiles reads the request's files field as the request names them: the paths of a step's Files: line, separated
// by commas, each trimmed; an empty field names none (a request for facts only, or the old form).
func requestFiles(field string) []string {
	var files []string
	for _, path := range strings.Split(field, ",") {
		if path = strings.TrimSpace(path); path != "" {
			files = append(files, path)
		}
	}
	return files
}

// delegationStatus (MCP delegation_status) lists the caller's requests and the pending queue.
func (s *Server) delegationStatus() (string, *DelegationStatusError) {
	var sb strings.Builder
	err := transact(s.bus, DelegationStatusStorage, func(st *State) *DelegationStatusError {
		s.touch(st)
		for _, h := range sortedHelpers(st) {
			if h.FromTask != s.info.Task && h.Status != HelperQueued && h.Status != HelperRunning {
				continue
			}
			w := ""
			if h.Worker != "" {
				w = " → " + h.Worker
			}
			fmt.Fprintf(&sb, "- H%d [%s%s]%s from %s: %s\n", h.ID, h.Status, w, rated(h), h.From, trunc(h.Request, 120))
			if h.Summary != "" && h.FromTask == s.info.Task {
				fmt.Fprintf(&sb, "    result: %s\n", trunc(h.Summary, 300))
			}
		}
		if sb.Len() == 0 {
			sb.WriteString("No requests.\n")
		}
		return nil
	})
	if err != nil {
		return "", err
	}
	return sb.String(), nil
}

// helperKey converts a worker request ID to its State map key.
func helperKey(id int64) string { return strconv.FormatInt(id, 10) }

// sortedHelpers returns worker requests ordered by ID (FIFO).
func sortedHelpers(st *State) []*Helper {
	out := make([]*Helper, 0, len(st.Helpers))
	for _, h := range st.Helpers {
		out = append(out, h)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out
}

// collabToolDefs returns the MCP definitions of the quiz/board tools (team only), checkpoint,
// and delegate (normal tier only).
func collabToolDefs(inTeam bool, tier Tier) []map[string]any {
	str := func(d string) map[string]any { return map[string]any{"type": "string", "description": d} }
	obj := func(props map[string]any, req ...string) map[string]any {
		m := map[string]any{"type": "object", "properties": props}
		if len(req) > 0 {
			m["required"] = req
		}
		return m
	}
	tool := func(name, desc string, schema map[string]any) map[string]any {
		return map[string]any{"name": name, "description": desc, "inputSchema": schema}
	}
	var defs []map[string]any
	if inTeam {
		defs = append(defs,
			tool("quiz_start", "Coordinator: ask members one precise qualification question (a single unambiguous answer). Answers are private.",
				obj(map[string]any{"question": str("A question with a clearly specified answer format, e.g. 'reply with a number only'")}, "question")),
			tool("quiz_answer", "Member: answer the quiz question (once, final, within 60 s). The answer only.",
				obj(map[string]any{"answer": str("The answer only")}, "answer")),
			tool("quiz_results", "Coordinator: members' answers with timings. wait=true waits until everyone answered or 60 s passed.",
				obj(map[string]any{"wait": map[string]any{"type": "boolean", "description": "Wait for all answers / the time limit"}})),
			tool("team_exclude", "Coordinator: exclude a member from the team for this task (e.g. failed the quiz).",
				obj(map[string]any{"agent": str("Member"), "reason": str("Reason")}, "agent", "reason")),
			tool("board_add", "Add a subtask to the team board. level=easy: simple, mechanical work for workers (listing, grep, checking "+
				"file contents, running a known command and summarising its output); level=normal: for normal models. Wakes one sleeping member "+
				"who can take it (only the designated member when for is given).",
				obj(map[string]any{"title": str("Short title"), "details": str("Exactly what to do and in what form to return the result"),
					"level": map[string]any{"type": "string", "enum": []string{string(LevelEasy), string(LevelNormal)}},
					"for": str("Optional: the member that must do it. Only that member may claim the item and only it is woken. " +
						"Use this instead of writing \"for X\" or \"wait for assignment\" in the text — an open item is for anyone at its level.")},
					"title", "details", "level")),
			tool("board_list", "Show the team board (todo / in progress / done).", obj(map[string]any{})),
			tool("board_claim", "Take an item from the board (workers: easy only).", obj(map[string]any{"id": str("e.g. B3")}, "id")),
			tool("board_done", "Submit the result of an item — it is sent as a message to whoever requested it. When "+
				"the item's work changed code, its gate must have passed at your HEAD first (agent gate).",
				obj(map[string]any{"id": str("e.g. B3"), "result": str("Result"),
					"gate_exception": str("Only when the gate fails for a reason outside your work (a flaky test, a " +
						"broken tool): why — the result is then marked not verified")}, "id", "result")),
			tool("board_release", "Return an item to the board (e.g. too hard for you), with a note.",
				obj(map[string]any{"id": str("e.g. B3"), "note": str("Why")}, "id")),
			tool("board_progress", "Record how far you got with your claimed item: what is done, the last commit (pushed), "+
				"what comes next. Do it after every push — if you drop out, whoever takes the item over starts from this note.",
				obj(map[string]any{"id": str("e.g. B3"), "note": str("Done so far, the last pushed commit, what comes next")}, "id", "note")),
		)
	}
	defs = append(defs, tool("checkpoint", "Save a work checkpoint: what is done (commits, findings, decisions) and what comes next. "+
		"Do it after each completed stage and about every 30 min of work — after an interruption the team resumes from the coordinator's last checkpoint instead of from scratch. "+
		"A non-coordinator member's own task record is archived with its task and is not carried into a resume. Commit and push your branch before the checkpoint.",
		obj(map[string]any{"summary": str("State: what is done, where (commits/files), key findings and decisions"),
			"next_steps": str("What next, in which order, by whom")}, "summary")))
	if tier != TierWorker {
		defs = append(defs, delegationToolDefs()...)
	}
	return defs
}

// delegationToolDefs returns the tools that hand a mechanical task to a worker: delegate, delegation_status and
// delegation_feedback. A worker has none; an investigator has these and nothing of the board or the quiz.
func delegationToolDefs() []map[string]any {
	str := func(d string) map[string]any { return map[string]any{"type": "string", "description": d} }
	obj := func(props map[string]any, req ...string) map[string]any {
		m := map[string]any{"type": "object", "properties": props}
		if len(req) > 0 {
			m["required"] = req
		}
		return m
	}
	tool := func(name, desc string, schema map[string]any) map[string]any {
		return map[string]any{"name": name, "description": desc, "inputSchema": schema}
	}
	return []map[string]any{
		tool("delegate", "Delegate a simple, mechanical task to a free worker (a cheap model) instead of doing it yourself and spending expensive tokens: "+
			"listing and searching files, checking whether something exists, running a known command and summarising its output. "+
			"The result will arrive as a message. In a team use the board first (board_add level=easy). "+
			"The worker sees only this request and its context — not your conversation, notes, team or board (it has no board tools): "+
			"write full sentences without shorthand, with absolute paths and the exact commands, and say what to return. "+
			"Do not delegate what runs for minutes, such as a full gate.",
			obj(map[string]any{
				"goal":    str("What the work is for, in a sentence"),
				"workdir": str("The absolute path of the directory the worker works in"),
				"steps":   str("The exact commands or actions, one a line"),
				"returns": str("What to return, and in what form"),
				"terms": str("Definitions, one a line (\"term: meaning\"), of what the worker cannot know: a round, board " +
					"item or request identifier (R12, B80, H1091) used above must be defined here"),
				"requires":   map[string]any{"type": "array", "items": map[string]any{"type": "string"}, "description": "Required declared capabilities; push your commit first when this needs another node"},
				"answers_to": str("Only when this request answers a worker's questions: the unclear request, e.g. H12"),
				"answers":    str("With answers_to: the answers to its worker's questions"),
				"for": str("The step of your plan the work is for, e.g. 2.3. Required when your role keeps a plan: " +
					"the worker sees the step in full"),
				"files": str("The paths the worker may read and, when it produces something, write: comma-separated, " +
					"relative to the repository, no globs"),
				"check": str("How the result is shown to be right, as a step's Check: line: a command, or `exists PATH`. " +
					"Never reviewer, never the repository's gate"),
				"do": str("What to do, in your own words"),
			}, "goal", "workdir", "steps", "returns")),
		tool("delegation_status", "Status of your worker requests and of the queue.", obj(map[string]any{})),
		tool("delegation_feedback", "Rate a worker's done result: used, corrected (used after fixing it) or "+
			"discarded. Your next request waits until your task's done results are rated.",
			obj(map[string]any{"id": str("The request, e.g. H12"), "verdict": str("used | corrected | discarded"),
				"note": str("For corrected or discarded: what was wrong")}, "id", "verdict")),
	}
}

// ---------------------------------------------------------------- CLI used by the `agent` script

// helper-next: the oldest queued request → "starting" (JSON); empty output when none.
func cmdHelperNext(args []string) {
	fs := newFlagSet("helper-next")
	dir := fs.String("dir", defaultDir(), "state directory")
	worker := fs.String("worker", "", "worker that gets it")
	caps := fs.String("capabilities", "[]", "local capabilities JSON array")
	reqID := fs.Int64("id", 0, "request number to take; 0 for oldest")
	parseFlags(fs, args)
	capabilities, cerr := helperCapabilities(*caps)
	if cerr != nil {
		exitOn(opErr(CmdHelperNextInvalidCapabilities, "%v", cerr).asError())
		return
	}
	b := &Bus{dir: *dir}
	exitOn(transact(b, CmdHelperNextStorage, func(st *State) *CmdHelperNextError {
		if h := takeLocalHelper(st, *worker, capabilities, *reqID); h != nil {
			return fromStorage(CmdHelperNextStorage, printJSON(h))
		}
		return nil
	}).asError())
}

// helper-set: updates a worker request (status, helper task, result summary).
func cmdHelperSet(args []string) {
	fs := newFlagSet("helper-set")
	dir := fs.String("dir", defaultDir(), "state directory")
	id := fs.Int64("id", 0, "request number")
	status := fs.String("status", "", "new status")
	task := fs.String("task", "", "worker task")
	summary := fs.String("summary", "", "result")
	parseFlags(fs, args)
	var newStatus HelperStatus
	if *status != "" {
		v, verr := parseEnum[HelperStatus](*status, "worker request status")
		exitOn(fromValue(CmdHelperSetInvalidStatus, verr).asError())
		newStatus = v
	}
	b := &Bus{dir: *dir}
	exitOn(transact(b, CmdHelperSetStorage, func(st *State) *CmdHelperSetError {
		h := st.Helpers[helperKey(*id)]
		if h == nil {
			return opErr(CmdHelperSetNoSuchRequest, "no worker request H%d", *id)
		}
		if newStatus != "" {
			h.Status = newStatus
		}
		if *task != "" {
			h.HelperTask = *task
		}
		if *summary != "" {
			h.Summary = *summary
		}
		return nil
	}).asError())
}

// helperRate records the harness's rating of a worker request the harness made itself (ByHarness): a result it
// brought in or passed on as a report is rated used, so the requester's next step is not held back. An agent's own
// request is never rated here, and a request already rated keeps its rating; both answer "kept" (not an error). The
// request's status is not looked at: the daemon may rate before its answer marks the request done.
func helperRate(b *Bus, id int64, verdict, note string) (string, *CmdHelperRateError) {
	v := FeedbackVerdict(strings.TrimSpace(verdict))
	if !v.Valid() {
		return "", opErr(CmdHelperRateInvalidVerdict, "verdict %q: used, corrected or discarded", verdict)
	}
	var answer string
	serr := transact(b, CmdHelperRateStorage, func(st *State) *CmdHelperRateError {
		h := st.Helpers[helperKey(id)]
		switch {
		case h == nil:
			return opErr(CmdHelperRateNoSuchRequest, "no worker request H%d", id)
		case !h.ByHarness || h.Verdict != "":
			answer = fmt.Sprintf("kept H%d", id)
		default:
			h.Verdict, h.VerdictNote = v, strings.TrimSpace(note)
			answer = fmt.Sprintf("rated H%d", id)
		}
		return nil
	})
	if serr != nil {
		return "", serr
	}
	return answer, nil
}

// helper-rate: records the harness's rating of a worker request it made (see helperRate); prints "rated" or "kept".
func cmdHelperRate(args []string) {
	fs := newFlagSet("helper-rate")
	dir := fs.String("dir", defaultDir(), "state directory")
	id := fs.Int64("id", 0, "request number")
	verdict := fs.String("verdict", "", "used, corrected or discarded")
	note := fs.String("note", "", "why the harness rated it so")
	parseFlags(fs, args)
	out, err := helperRate(&Bus{dir: *dir}, *id, *verdict, *note)
	exitOn(err.asError())
	fmt.Println(out)
}

// helper-get: prints a worker request as JSON.
func cmdHelperGet(args []string) {
	fs := newFlagSet("helper-get")
	dir := fs.String("dir", defaultDir(), "state directory")
	id := fs.Int64("id", 0, "request number")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	exitOn(transact(b, CmdHelperGetStorage, func(st *State) *CmdHelperGetError {
		h := st.Helpers[helperKey(*id)]
		if h == nil {
			return opErr(CmdHelperGetNoSuchRequest, "no worker request H%d", *id)
		}
		return fromStorage(CmdHelperGetStorage, printJSON(h))
	}).asError())
}

// helper-list: list of worker requests (human-readable text, or JSON array with --json).
func cmdHelperList(args []string) {
	fs := newFlagSet("helper-list")
	dir := fs.String("dir", defaultDir(), "state directory")
	all := fs.Bool("all", false, "include finished")
	jsonOut := fs.Bool("json", false, "output JSON array")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	exitOn(transact(b, CmdHelperListStorage, func(st *State) *CmdHelperListError {
		var list []*Helper
		for _, h := range sortedHelpers(st) {
			if !*all && !h.Status.Open() {
				continue
			}
			list = append(list, h)
		}
		if *jsonOut {
			if list == nil {
				list = []*Helper{}
			}
			return fromStorage(CmdHelperListStorage, printJSON(list))
		}
		var out cliWriter
		for _, h := range list {
			w := ""
			if h.Worker != "" {
				w = " → " + h.Worker
			}
			out.printf("H%d [%s%s]%s from %s (%s): %s\n", h.ID, h.Status, w, rated(h), h.From, h.FromTask, trunc(h.Request, 100))
		}
		if len(list) == 0 {
			out.println("No worker requests.")
		}
		return fromStorage(CmdHelperListStorage, out.err)
	}).asError())
}

// board-dump: the team board as JSON (for `agent live`).
func cmdBoardDump(args []string) {
	fs := newFlagSet("board-dump")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	exitOn(transact(b, CmdBoardDumpStorage, func(st *State) *CmdBoardDumpError {
		t := st.Teams[*team]
		if t == nil {
			return opErr(CmdBoardDumpNoSuchTeam, "no team %s", *team)
		}
		return fromStorage(CmdBoardDumpStorage, printJSON(map[string]any{"board": t.Board, "quiz": t.Quiz}))
	}).asError())
}

// board-release-agent: items claimed by an agent go back to the board (e.g. a hung worker); prints their IDs.
func cmdBoardReleaseAgent(args []string) {
	fs := newFlagSet("board-release-agent")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team")
	agent := fs.String("agent", "", "agent")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	var out cliWriter
	exitOn(transact(b, CmdBoardReleaseAgentStorage, func(st *State) *CmdBoardReleaseAgentError {
		t := st.Teams[*team]
		if t == nil {
			return opErr(CmdBoardReleaseAgentNoSuchTeam, "no team %s", *team)
		}
		for _, id := range t.releaseItemsOf(*agent) {
			out.println(id)
		}
		return fromStorage(CmdBoardReleaseAgentStorage, out.err)
	}).asError())
}

// ---------------------------------------------------------------- checkpoints

// checkpointKey returns the shared "team-<id>" key for a team's coordinator (or before one is chosen), and the
// member's own "task-<id>" key otherwise. Every team run has a task ID, so no agent-name fallback is needed.
func (s *Server) checkpointKey(t *Team) string {
	if s.team != "" && (t == nil || t.Lead == "" || t.Lead == s.me) {
		return "team-" + s.team
	}
	return "task-" + s.info.Task
}

// checkpointPath returns the file of a checkpoint key.
func (b *Bus) checkpointPath(key string) string {
	return filepath.Join(b.dir, "checkpoints", key+".md")
}

// renderCheckpoint renders one checkpoint entry (with the team board when there is one).
func renderCheckpoint(at Timestamp, agent, branch, summary, next string, t *Team) string {
	var sb strings.Builder
	fmt.Fprintf(&sb, "\n## Checkpoint %s — %s (branch %s)\n\n%s\n", at, agent, branch, summary)
	if next != "" {
		fmt.Fprintf(&sb, "\n**Next steps:** %s\n", next)
	}
	if t != nil && len(t.Board) > 0 {
		sb.WriteString("\nBoard right now:\n")
		for _, id := range t.sortedBoardIDs() {
			it := t.Board[id]
			fmt.Fprintf(&sb, "- %s [%s, %s %s] %s\n", id, it.Level, it.Status, it.Assignee, it.Title)
		}
	}
	return sb.String()
}

// checkpoint saves a work state to resume from after an interruption (agent run --resume). The checkpoint
// file is the purpose of this tool, so failing to write it fails the call (CheckpointStorage).
func (s *Server) checkpoint(summary, next string) (string, *CheckpointError) {
	summary = strings.TrimSpace(summary)
	if summary == "" {
		return "", opErr(CheckpointMissingSummary, "%s", missing("summary"))
	}
	var memberOnly bool
	err := transact(s.bus, CheckpointStorage, func(st *State) *CheckpointError {
		s.touch(st)
		t := s.myTeam(st)
		memberOnly = t != nil && t.Lead != "" && t.Lead != s.me
		entry := renderCheckpoint(Now(), s.me, s.info.Branch, summary, strings.TrimSpace(next), t)
		if serr := appendFile(s.bus.checkpointPath(s.checkpointKey(t)), entry); serr != nil {
			return fromStorage(CheckpointStorage, serr)
		}
		if memberOnly {
			return nil
		}
		_, serr := s.bus.post(st, s.me, "all", EventCheckpoint{Summary: summary})
		return fromStorage(CheckpointStorage, serr)
	})
	if err != nil {
		return "", err
	}
	if memberOnly {
		return "Checkpoint saved to your own task record (task-<id>.md): agent archive packs it with your task, and it is not carried into a resume. Only the coordinator updates the team checkpoint; record your board item progress with board_progress. Make sure your commits are pushed (git push).", nil
	}
	return "Checkpoint saved. Make sure your commits are pushed (git push) — resuming starts from the pushed branches.", nil
}

// checkpoint-get: prints the checkpoint file (used to build the resume prompt); nothing when there is none.
func cmdCheckpointGet(args []string) {
	fs := newFlagSet("checkpoint-get")
	dir := fs.String("dir", defaultDir(), "state directory")
	key := fs.String("key", "", "team-<id> or task-<id>")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	data, err := os.ReadFile(b.checkpointPath(*key))
	if errors.Is(err, os.ErrNotExist) {
		return
	}
	if err != nil {
		exitOn(fromStorage(CmdCheckpointGetStorage, storageErr(err, "cannot read the checkpoint %s", *key)).asError())
	}
	var out cliWriter
	out.printf("%s", data)
	exitOn(fromStorage(CmdCheckpointGetStorage, out.err).asError())
}

// cmdBoardAdd (board-add) adds an item to a team's board as one of its members (--as), the way that member's board_add
// would: for a member (--for), whom it wakes, at a level (easy or normal). It prints the item's ID. The script splits a
// fix pass's work with it.
func cmdBoardAdd(args []string) {
	fs := newFlagSet("board-add")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team")
	as := fs.String("as", "", "the member the item is added as")
	title := fs.String("title", "", "the item's title")
	details := fs.String("details", "", "the item's details")
	level := fs.String("level", "normal", "easy or normal")
	forMember := fs.String("for", "", "the member the item is for")
	parseFlags(fs, args)
	s := &Server{bus: &Bus{dir: *dir}, me: *as, team: *team}
	id, err := s.boardAddFor(*title, *details, *level, *forMember)
	exitOn(err.asError())
	fmt.Println(id)
}

// delegatePoolWorkers parses configured workers for CLI admission.
func delegatePoolWorkers(raw string) []string {
	// workers contains only nonempty names, as in the MCP server's pool context.
	var workers []string
	for _, worker := range strings.Split(raw, ",") {
		if worker = strings.TrimSpace(worker); worker != "" {
			workers = append(workers, worker)
		}
	}
	return workers
}

// cmdDelegate (delegate) hands a request to a worker as an agent (--as) of a team, the way that agent's delegate would:
// the worker gets that agent's task, branch and worktree, and its result comes to that agent as a message. It prints
// what delegate answers. The script gives a fix pass's minor items to workers with it.
func cmdDelegate(args []string) {
	fs := newFlagSet("delegate")
	workers := fs.String("workers", "", "configured pool workers, comma-separated")
	tasksDir := fs.String("tasks-dir", "", "tasks directory (worker workspace records)")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team")
	as := fs.String("as", "", "the agent the request is made as")
	task := fs.String("task", "", "that agent's task")
	repo := fs.String("repo", "", "its repository")
	branch := fs.String("branch", "", "its branch")
	worktree := fs.String("worktree", "", "its worktree")
	agentCmd := fs.String("agent-cmd", "agent", "the agent command that dispatches the request to a worker")
	home := fs.String("home", "", "AGENTS_HOME of that agent command")
	request := fs.String("request", "", "what the worker is to do")
	context := fs.String("context", "", "what the worker needs to know")
	// fields carries the same structured request as the MCP tool.
	var fields DelegateFields
	plan := fs.String("plan", "", "the requester's plan")
	fs.StringVar(&fields.Step, "for", "", "the plan step")
	fs.StringVar(&fields.Files, "files", "", "the step's files")
	fs.StringVar(&fields.Check, "check", "", "the step's check")
	fs.StringVar(&fields.Doing, "do", "", "what to do")
	fs.StringVar(&fields.Goal, "goal", "", "what the work is for")
	fs.StringVar(&fields.Workdir, "workdir", "", "the worker's working directory")
	fs.StringVar(&fields.Steps, "steps", "", "the exact actions")
	fs.StringVar(&fields.Returns, "returns", "", "what to return")
	parseFlags(fs, args)
	named := false
	fs.Visit(func(f *flag.Flag) {
		if f.Name == "for" {
			named = true
		}
	})
	s := &Server{bus: &Bus{dir: *dir}, me: *as, team: *team, agentCmd: *agentCmd, home: *home, plan: *plan, workers: delegatePoolWorkers(*workers), tasksDir: *tasksDir, harness: true,
		info: Presence{Task: *task, Repo: *repo, Branch: *branch, Worktree: *worktree}}
	if s.tasksDir == "" {
		s.tasksDir = filepath.Join(filepath.Dir(*dir), "tasks")
	}
	// out is the same request ID line for both forms.
	var out string
	// err keeps the operation's cause and therefore its exit class.
	var err *DelegateError
	if named {
		out, err = s.delegateFields(fields)
	} else {
		out, err = s.delegate(*request, *context)
	}
	exitOn(err.asError())
	fmt.Println(out)
}

// cmdBoardClaim (board-claim) claims a board item as a member (--as), the way that member's board_claim would; it
// prints board_claim's answer. The script claims an easy item nobody owns for the coordinator, whose request a worker
// then does.
func cmdBoardClaim(args []string) {
	fs := newFlagSet("board-claim")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team")
	as := fs.String("as", "", "the member that claims it")
	id := fs.String("id", "", "the item's ID")
	parseFlags(fs, args)
	s := &Server{bus: &Bus{dir: *dir}, me: *as, team: *team}
	out, err := s.boardClaim(*id)
	exitOn(err.asError())
	fmt.Println(out)
}

// cmdClaimLead (claim-lead) claims a team's coordinator role as a member (--as), the way that member's claim_lead
// would; it prints claim_lead's answer. The script hands a failed coordinator's role to a member with it.
func cmdClaimLead(args []string) {
	fs := newFlagSet("claim-lead")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team")
	as := fs.String("as", "", "the member that claims the role")
	parseFlags(fs, args)
	s := &Server{bus: &Bus{dir: *dir}, me: *as, team: *team}
	out, err := s.claimLead()
	exitOn(err.asError())
	fmt.Println(out)
}

// teamHasWorkers reports whether team has any members in the worker tier.
func teamHasWorkers(team *Team) bool {
	if team == nil {
		return false
	}
	for _, m := range team.Members {
		if m.Tier == TierWorker {
			return true
		}
	}
	return false
}

// freeTeamWorkers counts the workers of team that could take one more request of the team now: the workers whose task
// waits (asleep on the bus) and serve no request of the team, less the team's requests still queued for them.
func freeTeamWorkers(team *Team, helpers []*Helper) int {
	tasks := map[string]bool{}
	for _, m := range team.Members {
		tasks[m.Task] = true
	}
	ours := func(h *Helper) bool {
		if h.FromTask == "" {
			return team.Members[h.From] != nil
		}
		return tasks[h.FromTask]
	}
	serving := map[string]bool{}
	waiting := 0
	for _, h := range helpers {
		switch h.Status {
		case HelperStarting, HelperRunning:
			if h.HelperTask == "" || tasks[h.HelperTask] {
				serving[h.Worker] = true
			}
		case HelperQueued:
			if ours(h) {
				waiting++
			}
		case HelperDone, HelperFailed, HelperUnclear:
		}
	}
	free := 0
	for name, m := range team.Members {
		if m.Tier == TierWorker && workerWaits(m.State) && !serving[name] {
			free++
		}
	}
	return free - waiting
}

// freePoolWorkers reports how many pool workers are free to take a request of a step of a plan;
// zero or below when a new request would wait.
func freePoolWorkers(helpers []*Helper, poolWorkers []string) int {
	st := &State{
		Helpers: make(map[string]*Helper, len(helpers)),
		Teams:   make(map[string]*Team),
	}
	for _, h := range helpers {
		st.Helpers[helperKey(h.ID)] = h
	}
	return freePoolWorkersState(st, poolWorkers)
}

// teamIsStopped reports whether a team is finished or all its members are in terminal states.
func teamIsStopped(t *Team) bool {
	if t.Done {
		return true
	}
	if len(t.Members) == 0 {
		return false
	}
	for _, m := range t.Members {
		if m.State != MemberDone && m.State != MemberStopped && m.State != MemberExcluded {
			return false
		}
	}
	return true
}

// legacyOwnsRequest reports whether a request belongs to a crew with its own workers.
// Old requests without task identity retain the original requester-name lookup.
func legacyOwnsRequest(st *State, h *Helper) bool {
	for _, team := range st.Teams {
		if !teamHasWorkers(team) {
			continue
		}
		for name, member := range team.Members {
			if (h.FromTask != "" && member.Task == h.FromTask) || (h.FromTask == "" && name == h.From) {
				return true
			}
		}
	}
	return false
}

// freePoolWorkersState observes full state (teams, active crews, running members, and unsettled helpers) to count free pool workers.
func freePoolWorkersState(st *State, poolWorkers []string, tasksDir ...string) int {
	if len(poolWorkers) == 0 {
		return 0
	}
	activeInCrew := map[string]bool{}
	runningInTeams := map[string]bool{}
	for _, team := range st.Teams {
		if !teamIsStopped(team) {
			for name, m := range team.Members {
				if m.Tier == TierWorker {
					activeInCrew[name] = true
				}
				if m.State == MemberActive || m.State == MemberWaking {
					runningInTeams[name] = true
				}
			}
		}
	}
	serving := map[string]bool{}
	unsettled := map[string]bool{}
	waiting := 0
	for _, h := range st.Helpers {
		switch h.Status {
		case HelperStarting, HelperRunning:
			if h.Worker != "" {
				serving[h.Worker] = true
			}
		case HelperQueued:
			if h.RemoteJob == nil && !legacyOwnsRequest(st, h) {
				waiting++
			}
		case HelperDone, HelperFailed, HelperUnclear:
		}
	}
	if len(tasksDir) > 0 && tasksDir[0] != "" {
		// Task enumeration must report I/O errors: Glob silently skips unreadable directories.
		entries, err := readTaskDirectory(tasksDir[0])
		if err != nil && !errors.Is(err, os.ErrNotExist) {
			warnSideEffect("list_workspace_tasks", fromStorage(DelegateStorage, err))
			return 0
		}
		// matches holds only request records in immediate task directories.
		var matches []string
		for _, entry := range entries {
			// Symlink entries must reach the contained open so unsafe task paths fail closed.
			if !entry.IsDir() && entry.Type()&os.ModeSymlink == 0 {
				continue
			}
			// taskPath is the internal task directory being examined.
			taskPath := filepath.Join(tasksDir[0], entry.Name())
			// records enumerates its entries without suppressing filesystem errors.
			records, err := readTaskDirectory(taskPath)
			if err != nil {
				warnSideEffect("list_workspace_records", fromStorage(DelegateStorage, err), "path", taskPath)
				return 0
			}
			for _, record := range records {
				if strings.HasPrefix(record.Name(), "request-workspace-") && strings.HasSuffix(record.Name(), ".json") {
					matches = append(matches, filepath.Join(taskPath, record.Name()))
				}
			}
		}
		for _, m := range matches {
			if strings.HasSuffix(m, ".damaged") {
				continue
			}
			data, err := readTaskFile(filepath.Dir(m), filepath.Base(m))
			if err != nil {
				warnSideEffect("read_workspace_record", fromStorage(DelegateStorage, err), "path", m)
				for _, w := range poolWorkers {
					unsettled[w] = true
				}
				break
			}
			var rec struct {
				Worker string `json:"worker"`
			}
			if err := json.Unmarshal(data, &rec); err != nil {
				logWarn(LogSideEffectFailed, "effect", "parse_workspace_record", "path", m, "error", err.Error())
				for _, w := range poolWorkers {
					unsettled[w] = true
				}
				break
			}
			if rec.Worker == "" {
				logWarn(LogSideEffectFailed, "effect", "identify_workspace_worker", "path", m, "reason", "missing worker")
				return 0
			}
			unsettled[rec.Worker] = true
		}
	}
	free := 0
	for _, name := range poolWorkers {
		if !activeInCrew[name] && !runningInTeams[name] && !serving[name] && !unsettled[name] {
			free++
		}
	}
	return free - waiting
}

// freeWorkers counts the workers of team or the pool that could take one more request of the team now: the workers whose task
// waits (asleep on the bus) and serve no request of the team, less the team's requests still queued for them. It is
// zero or below when a new request would wait. An agent may be in several teams: a request belongs to the team of its
// requester's task (a request recorded without one, to the team of its requester), and a worker serves in the task
// the request was given to (while that is not yet recorded, the worker counts as serving here).
func freeWorkers(team *Team, helpers []*Helper, poolWorkers ...string) int {
	if team != nil && teamHasWorkers(team) {
		return freeTeamWorkers(team, helpers)
	}
	return freePoolWorkers(helpers, poolWorkers)
}

// freeWorkersState counts free workers taking into account the entire state st and optional tasksDir.
func freeWorkersState(st *State, team *Team, poolWorkers []string, tasksDir ...string) int {
	if team != nil && teamHasWorkers(team) {
		return freeTeamWorkers(team, sortedHelpers(st))
	}
	return freePoolWorkersState(st, poolWorkers, tasksDir...)
}

// workerWaits reports whether a worker in state waits for work: only such a worker is given a request by the daemon.
// One in a run of its own or waking is busy; one that is done, excluded, hung, paused or stopped is not started.
func workerWaits(state MemberState) bool {
	switch state {
	case MemberSleeping:
		return true
	case MemberActive, MemberWaking, MemberDone, MemberExcluded, MemberHung, MemberPaused, MemberStopped:
		return false
	}
	return false
}

// helpersOfTask lists the worker requests that runs of task made, oldest first.
func helpersOfTask(st *State, task string) []*Helper {
	var out []*Helper
	for _, h := range sortedHelpers(st) {
		if h.FromTask == task {
			out = append(out, h)
		}
	}
	return out
}

// helperDumpTask checks the --task of helper-dump: a request recorded without a task has an empty one, so an empty
// --task would list those instead of a task's.
func helperDumpTask(task string) *CmdHelperDumpError {
	if strings.TrimSpace(task) == "" {
		return opErr(CmdHelperDumpMissingTask, "%s", missing("--task"))
	}
	return nil
}

// helper-dump: the worker requests of a task as a JSON array, oldest first (for agent status and the description of a
// pull request); an empty array for a task without requests.
func cmdHelperDump(args []string) {
	fs := newFlagSet("helper-dump")
	dir := fs.String("dir", defaultDir(), "state directory")
	task := fs.String("task", "", "the task whose requests are listed")
	parseFlags(fs, args)
	exitOn(helperDumpTask(*task).asError())
	b := &Bus{dir: *dir}
	exitOn(transact(b, CmdHelperDumpStorage, func(st *State) *CmdHelperDumpError {
		helpers := helpersOfTask(st, *task)
		if helpers == nil {
			helpers = []*Helper{}
		}
		return fromStorage(CmdHelperDumpStorage, printJSON(helpers))
	}).asError())
}
