// Teams, sleeping/waking, wait_for_message and the repository notebook.
//
// Team: several agents with the same task (each in its own worktree/branch).
// They elect the coordinator themselves (claim_lead / handover_lead). A member with no
// work ends its run with STATUS: SLEEPING; the `agent` script marks it "sleeping",
// and every message addressed to it (or to "team") runs `agent _wake <task>`.
//
// Notebook: one per repository, persistent across tasks — an append-only log
// plus named sections that can be overwritten.
package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

// TeamMember is one agent of a team.
type TeamMember struct {
	Agent    string      `json:"agent"`              // agent name
	Task     string      `json:"task"`               // the member's task ID
	Branch   string      `json:"branch"`             // the member's git branch
	Worktree string      `json:"worktree"`           // the member's worktree (teammates may read it)
	State    MemberState `json:"state"`              // active | sleeping | waking | done | excluded | hung | paused
	Tier     Tier        `json:"tier"`               // normal | worker
	Provider string      `json:"provider,omitempty"` // anthropic | openai | google | openrouter | deepinfra | ... (load balancing)
	// BoardSeen is the board revision (Team.BoardRev) the member has seen: when it last listed the board or was
	// woken because of it. Going to sleep wakes the member again only for board changes newer than this.
	BoardSeen int `json:"board_seen,omitempty"`
}

// Team is a group of agents working on the same task, each on its own branch. The
// coordinator (Lead) is elected by the members via claim_lead (normal tier only).
type Team struct {
	ID      string                 `json:"id"`              // "<timestamp>-team"
	Repo    string                 `json:"repo"`            // repository name
	Lead    string                 `json:"lead"`            // coordinator's agent name ("" until elected)
	WakeCmd string                 `json:"wake_cmd"`        // `agent` script used to wake sleeping members
	Home    string                 `json:"home"`            // AGENTS_HOME for spawned wake processes
	Done    bool                   `json:"done"`            // set when the team's task is finished or stopped
	Created Timestamp              `json:"created"`         // when the team was created
	Members map[string]*TeamMember `json:"members"`         // by agent name
	Quiz    *Quiz                  `json:"quiz,omitempty"`  // the qualification quiz (nil until it is asked)
	Board   map[string]*BoardItem  `json:"board,omitempty"` // by item ID ("B1", "B2", ...)
	NextBID int                    `json:"next_board_id"`   // last board item number issued
	// BoardRev counts the changes that put claimable work on the board (an item added or returned); see
	// TeamMember.BoardSeen.
	BoardRev int                 `json:"board_rev,omitempty"`
	Consults map[string]*Consult `json:"consults,omitempty"`        // the team's consultations (consult_start) by ID ("C1", ...)
	NextCID  int                 `json:"next_consult_id,omitempty"` // last consultation number issued
	Resumed  string              `json:"resumed_from,omitempty"`    // previous team ID when created by agent run --resume
}

// bumpBoard records that claimable work changed: an item was added or returned to the board.
func (t *Team) bumpBoard() { t.BoardRev++ }

// hasWorkFor reports whether a "todo" item waits for the member: one designated to it, or an open item at the
// level of its tier.
func (t *Team) hasWorkFor(name string, m *TeamMember) bool {
	want := LevelNormal
	if m.Tier == TierWorker {
		want = LevelEasy
	}
	for _, it := range t.Board {
		if it.Status != BoardTodo {
			continue
		}
		if it.For == name || (it.For == "" && it.Level == want) {
			return true
		}
	}
	return false
}

// names returns the member names sorted alphabetically.
func (t *Team) names() []string {
	out := make([]string, 0, len(t.Members))
	for n := range t.Members {
		out = append(out, n)
	}
	sort.Strings(out)
	return out
}

// wakeFn wakes a sleeping member; a variable so that tests can observe wake-ups without spawning processes.
var wakeFn = spawnWake

// spawnWake runs `agent _wake <task>` in the background (detached from the current process). Failures are
// logged: the message that triggered the wake-up has been stored and stays unread for the member.
func spawnWake(t *Team, task string) {
	if t.WakeCmd == "" {
		warnSideEffect("wake member", processErr("agent", nil, "team %s has no wake command", t.ID), "task", task)
		return
	}
	logInfo(LogMemberWaking, "team", t.ID, "task", task)
	spawnDetached(t.Home, t.WakeCmd, "_wake", task)
}

// wakeFor wakes sleeping recipients after a message is appended (direct or "team:<id>").
func (b *Bus) wakeFor(st *State, m Message) {
	if m.Quiet { // sent with wake=false: read on the next run
		return
	}
	for _, t := range st.Teams {
		if t.Done {
			continue
		}
		for name, mem := range t.Members {
			if mem.State != MemberSleeping || name == m.From {
				continue
			}
			direct := (m.To == name || m.To == mem.Task) && (m.Team == "" || m.Team == t.ID) && (m.Task == "" || m.Task == mem.Task)
			if direct || m.To == teamRecipient(t.ID) {
				mem.State = MemberWaking
				logInfo(LogMemberWokenBy, "team", t.ID, "member", name, "cause", "message", "message_id", m.ID, "kind", m.Kind, "from", m.From)
				b.wakeMember(t, mem.Task)
			}
		}
	}
}

// taskOf is the task of the agent in the team ("" outside the team).
func taskOf(st *State, agent, team string) string {
	if t := st.Teams[team]; t != nil && t.Members[agent] != nil {
		return t.Members[agent].Task
	}
	return ""
}

// knowsOutside reports whether the bus knows name outside teams: the human, the agentbus, a running agent or a configured
// one, and the worker of an open request the agent sent. It is asked only for a name that is in no open team: a member
// of an open team is written to in its team, whatever else the bus knows of it.
func knowsOutside(st *State, peers []string, agent, name string) bool {
	if name == "human" || name == "agentbus" || st.Agents[name] != nil {
		return true
	}
	for _, p := range peers {
		if p == name {
			return true
		}
	}
	for _, h := range st.Helpers {
		if h.From == agent && h.Worker == name && h.Status.Open() {
			return true
		}
	}
	return false
}

// delivery finds where a direct message of this session to "to" goes: the recipient it is posted to — the agent's name,
// or the ID of a task for an outside sender — and the team it is bound to. A session of a team on the bus writes to a
// member of its team, by name or by task, and to a recipient the bus knows outside teams that is in no open team. A
// session outside teams (or of a team the bus does not hold, as a solo task's) writes to a task it names, to the task of
// an open request it serves, to the one open team of the agent, or to anyone in no open team. Anything else is refused
// with what to send.
func (s *Server) delivery(st *State, to string) (recipient, team string, refusal *SendMessageError) {
	if to == "all" || strings.HasPrefix(to, "team:") {
		return to, "", nil // a broadcast and a team are for every task of their readers
	}
	if t := s.myTeam(st); t != nil {
		return s.deliveryInTeam(st, t, to)
	}
	if to == s.me {
		return "", "", opErr(SendMessageToSelf, "do not send messages to yourself")
	}
	if team := memberOfTask(st, to); team != "" {
		return to, team, nil // a task of an agent, in the team it is in
	}
	// a helper run writes to the member whose request it serves: the request names that member's task, so its message is
	// for the member in that task's team, also when the member is in another open team too
	if team := requestedTeam(st, s.me, to); team != "" {
		return to, team, nil
	}
	tasks := tasksOf(st, to)
	switch len(tasks) {
	case 0:
		return to, "", nil
	case 1:
		return to, tasks[0].team, nil
	}
	pairs := make([]string, 0, len(tasks))
	for _, of := range tasks {
		pairs = append(pairs, "task "+of.task+" (team "+of.team+")")
	}
	return "", "", opErr(SendMessageAmbiguousAgent, "%s is in %d open teams: %s — put one of its task IDs in to", to, len(tasks), strings.Join(pairs, ", "))
}

// deliveryInTeam is the delivery of a direct message from a session of the team t (see delivery).
func (s *Server) deliveryInTeam(st *State, t *Team, to string) (recipient, team string, refusal *SendMessageError) {
	switch {
	case to == s.me || to == taskOf(st, s.me, t.ID):
		return "", "", opErr(SendMessageToSelf, "do not send messages to yourself")
	case t.Members[to] != nil:
		return to, t.ID, nil
	}
	for name, m := range t.Members {
		if m.Task == to {
			return name, t.ID, nil
		}
	}
	if len(tasksOf(st, to)) == 0 && knowsOutside(st, s.peers, s.me, to) {
		return to, "", nil
	}
	return "", "", opErr(SendMessageNotInYourTeam, "%s is not in your team (%s) — send to one of its members, by name or task, to team, to all, or to the human", to, strings.Join(t.names(), ", "))
}

// bindSend finds where `agentbus send` posts a message: the recipient and the team it is bound to, or why it is refused.
// The daemon is in no team; it names the team with a task of the member or with --team, and without them a member of one
// open team is written to in it.
func bindSend(st *State, from, to, task, team string) (string, string, *CmdSendError) {
	if to == "all" || strings.HasPrefix(to, "team:") {
		if task != "" || team != "" {
			return "", "", opErr(CmdSendBindingForMany, "--task and --team name the team of one agent, not of %s", to)
		}
		return to, "", nil
	}
	if to == from && (task != "" || team != "") {
		return "", "", opErr(CmdSendToSelf, "%s writes to itself", to)
	}
	if task != "" || team != "" {
		for _, of := range tasksOf(st, to) {
			if task != "" && of.task != task {
				continue
			}
			if team != "" && of.team != team {
				continue
			}
			return to, of.team, nil
		}
		return "", "", opErr(CmdSendNoSuchMember, "%s is in no open team with %s", to, named(task, team))
	}
	switch tasks := tasksOf(st, to); len(tasks) {
	case 0:
		return to, "", nil
	case 1:
		return to, tasks[0].team, nil
	default:
		pairs := make([]string, 0, len(tasks))
		for _, of := range tasks {
			pairs = append(pairs, "task "+of.task+" (team "+of.team+")")
		}
		return "", "", opErr(CmdSendAmbiguousAgent, "%s is in %d open teams: %s — name one with --task or --team", to, len(tasks), strings.Join(pairs, ", "))
	}
}

// named says which task or team a refusal was about.
func named(task, team string) string {
	switch {
	case task != "" && team != "":
		return "task " + task + " in team " + team
	case task != "":
		return "task " + task
	default:
		return "team " + team
	}
}

// requestedTeam is the team of the task from which helper wrote to member: the task of the member's open request the
// helper serves, when that member is the one written to ("" when it is no such request).
func requestedTeam(st *State, helper, member string) string {
	for _, h := range st.Helpers {
		if h.Worker == helper && h.From == member && h.Status.Open() {
			if team := teamOfTask(st, h.FromTask); team != "" {
				return team
			}
		}
	}
	return ""
}

// teamOfTask is the team whose member has the task ("" when none): the team a result for that task is bound to.
func teamOfTask(st *State, task string) string {
	if task == "" {
		return ""
	}
	return memberOfTask(st, task)
}

// memberOfTask finds the open team the task is the task of a member in ("" when no member has it).
func memberOfTask(st *State, task string) string {
	ids := make([]string, 0, len(st.Teams))
	for id := range st.Teams {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	for _, id := range ids {
		t := st.Teams[id]
		if t.Done {
			continue
		}
		for _, m := range t.Members {
			if m.Task == task {
				return id
			}
		}
	}
	return ""
}

// taskRef is a task of an agent and the team it is in.
type taskRef struct {
	task string // the task ID
	team string // its team
}

// tasksOf lists the tasks of the agent in the open teams, oldest team first.
func tasksOf(st *State, agent string) []taskRef {
	ids := make([]string, 0, len(st.Teams))
	for id := range st.Teams {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	var out []taskRef
	for _, id := range ids {
		t := st.Teams[id]
		if t.Done {
			continue
		}
		if m := t.Members[agent]; m != nil {
			out = append(out, taskRef{task: m.Task, team: id})
		}
	}
	return out
}

// isForAgent reports whether a message is for the agent in the team team ("" outside teams): a direct message — the
// agent's name, or the ID of its task in that team —, a message to that team, or — optionally — to all. A direct message
// bound to a team is for the agent in that team only.
func isForAgent(st *State, m Message, agent, team string, broadcast bool) bool {
	if m.From == agent {
		return false
	}
	if m.To == agent || (team != "" && m.To == taskOf(st, agent, team)) {
		return m.Team == "" || m.Team == team
	}
	if strings.HasPrefix(m.To, "team:") {
		id := strings.TrimPrefix(m.To, "team:")
		if team != "" {
			return id == team
		}
		t := st.Teams[id]
		return t != nil && t.Members[agent] != nil
	}
	return broadcast && m.To == "all"
}

// ---------------------------------------------------------------- MCP tools: team

// otherSession reports whether a message belongs to another session of the agent than the one of task in team ("" outside
// teams): it is a direct message bound to another task of the agent, or it is bound to a team (a direct message of a team, or one to "team:<id>") that is not team and that the agent is a
// member of. The reads of a session — its history and read_message by number — do not show such a message; messages of
// teams the agent is not in, and messages bound to no team, stay visible as before.
func otherSession(st *State, m Message, agent, team, task string) bool {
	if m.Task != "" && m.Task != task && (m.To == agent || m.From == agent) {
		return true // a direct message for another task of the agent, or written by one
	}
	bound := m.Team
	if strings.HasPrefix(m.To, "team:") {
		bound = strings.TrimPrefix(m.To, "team:")
	}
	if bound == "" || bound == team {
		return false
	}
	t := st.Teams[bound]
	return t != nil && t.Members[agent] != nil
}

// isForSession reports whether a message is for the session of the agent with the task task in the team team: what
// isForAgent says, and for a direct message bound to a task, that this is its task.
func isForSession(st *State, m Message, agent, team, task string, broadcast bool) bool {
	return isForAgent(st, m, agent, team, broadcast) && (m.Task == "" || m.Task == task)
}

// bindForTask finds where `agentbus send --for-task` posts a message: to the session of the task alone, in the open team
// that holds it as a task of the recipient, or in no team when none holds it (a solo task). The task of another member,
// and --for-task with --task, --team or a recipient that is not one agent, are refused.
func bindForTask(st *State, req sendRequest) (binding, *CmdSendError) {
	if req.task != "" || req.team != "" || req.to == "all" || strings.HasPrefix(req.to, "team:") {
		return binding{}, opErr(CmdSendTwoBindings, "--for-task names the session of one task of one agent: give it alone, with --to <agent>")
	}
	team := memberOfTask(st, req.forTask)
	if team == "" {
		return binding{task: req.forTask}, nil
	}
	if taskOf(st, req.to, team) != req.forTask {
		return binding{}, opErr(CmdSendNoSuchMember, "%s is not a task of %s in team %s", req.forTask, req.to, team)
	}
	return binding{team: team, task: req.forTask}, nil
}

// messageCursor is the key of an agent's unread cursor in a team: the agent and the team, so that no two teams share
// one; "" outside teams for the agent's single cursor.
func messageCursor(agent, team string) string {
	if team == "" {
		return agent
	}
	return agent + "/" + team
}

// cursor is the last message ID the member agent of team team has read. A team that has no cursor of its own, as in a
// state written before teams kept one, reads by the agent's single cursor.
func cursor(st *State, agent, team string) int64 {
	if team != "" {
		if cur, read := st.Cursors[messageCursor(agent, team)]; read {
			return cur
		}
	}
	return st.Cursors[agent]
}

// advanceCursor marks the messages up to the last one read by the agent in the team, on the team's own cursor (the
// agent's single one outside teams). A read in a team leaves the single cursor alone: the agent's session in another
// team starts from it until it has read once, and must not lose its team's messages to this read.
func advanceCursor(st *State, agent, team string) {
	st.Cursors[messageCursor(agent, team)] = st.NextID - 1
}

// myTeam returns this agent's team (nil outside team mode).
func (s *Server) myTeam(st *State) *Team {
	if s.team == "" {
		return nil
	}
	return st.Teams[s.team]
}

// teamStatus (MCP team_status) shows members, their state, branches and the board summary.
func (s *Server) teamStatus() (string, *TeamStatusError) {
	var sb strings.Builder
	err := transact(s.bus, TeamStatusStorage, func(st *State) *TeamStatusError {
		s.touch(st)
		t := s.myTeam(st)
		if t == nil {
			return opErr(TeamStatusNotInTeam, "you are not in a team")
		}
		lead := t.Lead
		if lead == "" {
			lead = "(not chosen yet — claim_lead)"
		}
		fmt.Fprintf(&sb, "Team %s (repo %s), coordinator: %s%s\n", t.ID, t.Repo, lead, map[bool]string{true: ", FINISHED", false: ""}[t.Done])
		for _, n := range t.names() {
			m := t.Members[n]
			you := ""
			if n == s.me {
				you = " [you]"
			}
			stage := ""
			if p := st.Agents[n]; p != nil && p.Task == m.Task && p.Status != "" {
				stage = ", stage: " + p.Status
			}
			fmt.Fprintf(&sb, "- %s%s [%s]: %s, branch %s, worktree %s%s\n", n, you, m.Tier, m.State, m.Branch, m.Worktree, stage)
		}
		if len(t.Board) > 0 {
			todo, claimed, done := 0, 0, 0
			for _, it := range t.Board {
				switch it.Status {
				case BoardTodo:
					todo++
				case BoardClaimed:
					claimed++
				case BoardDone:
					done++
				}
			}
			fmt.Fprintf(&sb, "Board: todo %d, in progress %d, done %d (board_list)\n", todo, claimed, done)
		}
		return nil
	})
	if err != nil {
		return "", err
	}
	return sb.String(), nil
}

// memberIsOut reports whether a team member in this state is out of its team for good — hung, finished (a failed run
// ends as done), stopped or excluded. It serves the coordinator check of claim_lead, so that a normal member may take
// the role over, and the two waits, wait_for_message and reserve, which stop waiting for such a member. A paused or
// sleeping member is not out: it comes back.
func memberIsOut(st MemberState) bool {
	switch st {
	case MemberHung, MemberDone, MemberStopped, MemberExcluded:
		return true
	case MemberActive, MemberSleeping:
		return false
	}
	return false
}

// outMember reports the state of the member name of the caller's team when that member is out (memberIsOut). A name that
// is empty, the caller itself, not in the team (the human, an investigator) or a caller outside a team give false.
func (s *Server) outMember(st *State, name string) (MemberState, bool) {
	t := s.myTeam(st)
	if t == nil || name == "" || name == s.me {
		return "", false
	}
	m := t.Members[name]
	if m == nil || !memberIsOut(m.State) {
		return "", false
	}
	return m.State, true
}

// claimLead (MCP claim_lead): the first normal-tier member to call it becomes the coordinator;
// a hung coordinator can be replaced. A worker gets an explanation (a result, not an error).
func (s *Server) claimLead() (string, *ClaimLeadError) {
	var msg string
	err := transact(s.bus, ClaimLeadStorage, func(st *State) *ClaimLeadError {
		s.touch(st)
		t := s.myTeam(st)
		if t == nil {
			return opErr(ClaimLeadNotInTeam, "you are not in a team")
		}
		if m := t.Members[s.me]; m != nil && m.Tier == TierWorker {
			msg = "You are a worker — workers cannot coordinate. Only models from the normal list can be coordinators."
			if t.Lead != "" {
				msg += " Coordinator: " + t.Lead + "."
			}
			return nil
		}
		if t.Lead != "" && t.Lead != s.me && t.Members[t.Lead] != nil && memberIsOut(t.Members[t.Lead].State) {
			old, was := t.Lead, t.Members[t.Lead].State
			t.Lead = s.me
			msg = "You are the coordinator of team " + t.ID + " (taken over from " + string(was) + " " + old + ")."
			_, serr := s.bus.post(st, s.me, teamRecipient(t.ID), EventCoordinatorTakeover{Coordinator: s.me, Previous: old})
			return fromStorage(ClaimLeadStorage, serr)
		}
		switch t.Lead {
		case "":
			t.Lead = s.me
			msg = "You are the coordinator of team " + t.ID + "."
			_, serr := s.bus.post(st, s.me, teamRecipient(t.ID), EventCoordinatorClaimed{Coordinator: s.me})
			return fromStorage(ClaimLeadStorage, serr)
		case s.me:
			msg = "You are already the coordinator."
		default:
			msg = "The coordinator is " + t.Lead + ". Wait for your assignment (sleep if you have nothing to do)."
		}
		return nil
	})
	if err != nil {
		return "", err
	}
	return msg, nil
}

// handoverLead (MCP handover_lead): the coordinator hands the role to another normal member.
func (s *Server) handoverLead(to string) (string, *HandoverLeadError) {
	err := transact(s.bus, HandoverLeadStorage, func(st *State) *HandoverLeadError {
		s.touch(st)
		t, check := s.requireLead(st)
		switch check {
		case leadNotInTeam:
			return opErr(HandoverLeadNotInTeam, "you are not in a team")
		case leadNotCoordinator:
			return opErr(HandoverLeadNotCoordinator, "only the coordinator (%s) can hand over the role", t.Lead)
		}
		target := t.Members[to]
		switch {
		case target == nil:
			return opErr(HandoverLeadNotMember, "%s is not a member of your team", to)
		case target.Tier == TierWorker:
			return opErr(HandoverLeadTargetIsWorker, "%s is a worker — workers cannot coordinate", to)
		case target.State == MemberExcluded:
			return opErr(HandoverLeadTargetExcluded, "%s is excluded from the team", to)
		}
		t.Lead = to
		_, serr := s.bus.post(st, s.me, teamRecipient(t.ID), EventCoordinatorHandover{From: s.me, To: to})
		return fromStorage(HandoverLeadStorage, serr)
	})
	if err != nil {
		return "", err
	}
	return "Coordination handed over: " + to, nil
}

// waitForMessage waits (up to timeout s) for a message to me / my team (optionally from a specific
// sender). When one arrives, returns all unread messages and marks them read. When from names a member of my team that is
// out (memberIsOut) and has written nothing, the wait ends at once, at every poll, with a result that says so and the
// unread messages: waiting for it would last until the timeout.
func (s *Server) waitForMessage(from string, timeout int, broadcast bool) (string, *WaitForMessageError) {
	if timeout <= 0 {
		timeout = 300
	}
	if timeout > maxWaitSeconds {
		timeout = maxWaitSeconds
	}
	from = strings.TrimSpace(from)
	deadline := time.Now().Add(time.Duration(timeout) * time.Second)
	for {
		var sb strings.Builder
		found := false
		var outState MemberState
		out := false
		err := transact(s.bus, WaitForMessageStorage, func(st *State) *WaitForMessageError {
			s.touch(st)
			msgs, serr := s.bus.messages()
			if serr != nil {
				return fromStorage(WaitForMessageStorage, serr)
			}
			cur := cursor(st, s.me, s.team)
			for _, m := range msgs {
				if m.ID > cur && isForSession(st, m, s.me, s.team, s.info.Task, broadcast) && (from == "" || m.From == from) {
					found = true
					break
				}
			}
			if !found {
				outState, out = s.outMember(st, from)
			}
			if !found && !out {
				return nil
			}
			for _, m := range msgs {
				if m.ID > cur && isForSession(st, m, s.me, s.team, s.info.Task, true) {
					sb.WriteString(fmtMsg(m) + "\n")
				}
			}
			advanceCursor(st, s.me, s.team)
			return nil
		})
		if err != nil {
			return "", err
		}
		if found {
			return sb.String(), nil
		}
		if out {
			logInfo(LogWaitEndedMemberOut, "agent", s.me, "team", s.team, "from", from, "state", string(outState))
			return memberOutAnswer(from, outState, sb.String()), nil
		}
		if !time.Now().Before(deadline) {
			return fmt.Sprintf("No new messages after %d s. You can wait again or — if you have nothing to do — "+
				"end your turn with STATUS: SLEEPING (a message will wake you up).", timeout), nil
		}
		time.Sleep(2 * time.Second)
	}
}

// memberOutAnswer is the result of a wait_for_message that ended because the sender is out: the reason, what to do
// instead, and the unread messages (none: "none").
func memberOutAnswer(from string, state MemberState, unread string) string {
	if unread == "" {
		unread = "none\n"
	}
	return fmt.Sprintf("%s will not write: its task is %s (failed or finished, stopped, hung or excluded). "+
		"Stop waiting for it: go on without it, or tell your coordinator what you need. Messages that came: %s",
		from, state, unread)
}

// ---------------------------------------------------------------- repository notebook

// NoteSection is a named, overwritable section of a repository notebook.
type NoteSection struct {
	Text     string    `json:"text"`               // the section content (markdown)
	Author   string    `json:"author"`             // agent that wrote the current text
	Task     string    `json:"task"`               // task in which it was written
	Updated  Timestamp `json:"updated"`            // when it was written
	Previous string    `json:"previous,omitempty"` // previous text (one level of undo)
}

// NoteEntry is one entry of a repository notebook's append-only log.
type NoteEntry struct {
	TS     Timestamp `json:"ts"`            // when the entry was added
	Author string    `json:"author"`        // agent that added it
	Task   string    `json:"task"`          // task in which it was added
	Tag    string    `json:"tag,omitempty"` // optional topic, e.g. "hardware", "toolchain"
	Text   string    `json:"text"`          // the finding itself
}

// safeName maps a repository name to a safe directory name.
func safeName(s string) string {
	s = strings.TrimSpace(s)
	var b strings.Builder
	for _, r := range s {
		switch {
		case r >= 'a' && r <= 'z', r >= 'A' && r <= 'Z', r >= '0' && r <= '9', r == '-', r == '_', r == '.':
			b.WriteRune(r)
		default:
			b.WriteRune('_')
		}
	}
	if b.Len() == 0 {
		return "_"
	}
	return b.String()
}

// notebookDir returns the notebook directory of a repository.
func (b *Bus) notebookDir(repo string) string {
	return filepath.Join(b.dir, "notebooks", safeName(repo))
}

// loadSections reads the notebook's named sections (none yet = an empty map).
func (b *Bus) loadSections(repo string) (map[string]*NoteSection, *StorageError) {
	secs := map[string]*NoteSection{}
	path := filepath.Join(b.notebookDir(repo), "sections.json")
	data, err := os.ReadFile(path) //nolint:gosec // G304: fixed sections file under the configured bus notebook directory.
	if errors.Is(err, os.ErrNotExist) {
		return secs, nil
	}
	if err != nil {
		return nil, storageErr(err, "cannot read %s", path)
	}
	if err := json.Unmarshal(data, &secs); err != nil {
		return nil, storageErr(err, "cannot decode %s", path)
	}
	return secs, nil
}

// saveSections writes the notebook's sections atomically.
func (b *Bus) saveSections(repo string, secs map[string]*NoteSection) *StorageError {
	dir := b.notebookDir(repo)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return storageErr(err, "cannot create the notebook directory of %s", repo)
	}
	data, err := json.MarshalIndent(secs, "", "  ")
	if err != nil {
		return storageErr(err, "cannot encode the notebook sections of %s", repo)
	}
	tmp := filepath.Join(dir, "sections.json.tmp")
	if err := os.WriteFile(tmp, data, 0o600); err != nil {
		return storageErr(err, "cannot write the notebook sections of %s", repo)
	}
	if err := os.Rename(tmp, filepath.Join(dir, "sections.json")); err != nil {
		return storageErr(err, "cannot replace the notebook sections of %s", repo)
	}
	return nil
}

// appendNote appends an entry to the notebook log.
func (b *Bus) appendNote(repo string, e NoteEntry) *StorageError {
	line, err := json.Marshal(e)
	if err != nil {
		return storageErr(err, "cannot encode a notebook entry of %s", repo)
	}
	return appendFile(filepath.Join(b.notebookDir(repo), "log.jsonl"), string(line)+"\n")
}

// readNotes reads the whole notebook log (none yet = no entries). Corrupt lines are skipped and reported once.
func (b *Bus) readNotes(repo string) ([]NoteEntry, *StorageError) {
	path := filepath.Join(b.notebookDir(repo), "log.jsonl")
	f, err := os.Open(path) //nolint:gosec // G304: fixed log file under the configured bus notebook directory.
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, storageErr(err, "cannot read %s", path)
	}
	defer func() {
		if err := f.Close(); err != nil {
			warnSideEffect("close notebook log", storageErr(err, "cannot close %s", path))
		}
	}()
	var out []NoteEntry
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 1<<20), 1<<24)
	for lineNo := 1; sc.Scan(); lineNo++ {
		var e NoteEntry
		if err := json.Unmarshal(sc.Bytes(), &e); err != nil {
			warnOnce(fmt.Sprintf("%s:%d", path, lineNo), LogCorruptNoteLine,
				storageErr(err, "cannot decode line %d of %s", lineNo, path))
			continue
		}
		out = append(out, e)
	}
	if err := sc.Err(); err != nil {
		return nil, storageErr(err, "cannot read %s", path)
	}
	return out, nil
}

// fmtNote renders a log entry as a single line.
func fmtNote(e NoteEntry) string {
	tag := ""
	if e.Tag != "" {
		tag = " [" + e.Tag + "]"
	}
	return fmt.Sprintf("(%s %s%s) %s", e.TS, e.Author, tag, e.Text)
}

// renderNotebook renders the notebook (for agents and humans).
func (b *Bus) renderNotebook(repo, section string, last int, search string) (string, *StorageError) {
	var sb strings.Builder
	secs, err := b.loadSections(repo)
	if err != nil {
		return "", err
	}
	if section != "" {
		sec := secs[section]
		if sec == nil {
			return fmt.Sprintf("No section %q. Existing: %s\n", section, strings.Join(sortedKeys(secs), ", ")), nil
		}
		return fmt.Sprintf("## %s  (last change: %s, %s)\n\n%s\n", section, sec.Author, sec.Updated, sec.Text), nil
	}
	notes, err := b.readNotes(repo)
	if err != nil {
		return "", err
	}
	if search != "" {
		q := strings.ToLower(search)
		fmt.Fprintf(&sb, "Search results for %q in the repository notebook %s:\n", search, repo)
		for _, name := range sortedKeys(secs) {
			for _, line := range strings.Split(secs[name].Text, "\n") {
				if strings.Contains(strings.ToLower(line), q) {
					fmt.Fprintf(&sb, "- section %s: %s\n", name, strings.TrimSpace(line))
				}
			}
		}
		for _, e := range notes {
			if strings.Contains(strings.ToLower(e.Text+" "+e.Tag), q) {
				sb.WriteString("- " + fmtNote(e) + "\n")
			}
		}
		return sb.String(), nil
	}
	if last <= 0 {
		last = 15
	}
	if last > 200 {
		last = 200
	}
	fmt.Fprintf(&sb, "Repository notebook %s\n\nSections (full text: notebook_read with section):\n", repo)
	if len(secs) == 0 {
		sb.WriteString("  (none)\n")
	}
	for _, name := range sortedKeys(secs) {
		s := secs[name]
		fmt.Fprintf(&sb, "- %s — %s (%s, %s)\n", name, trunc(firstNonEmpty(s.Text), 100), s.Author, s.Updated)
	}
	start := len(notes) - last
	if start < 0 {
		start = 0
	}
	fmt.Fprintf(&sb, "\nLog (last %d of %d entries):\n", len(notes)-start, len(notes))
	for _, e := range notes[start:] {
		sb.WriteString("- " + fmtNote(e) + "\n")
	}
	return sb.String(), nil
}

// firstNonEmpty returns the first non-blank line.
func firstNonEmpty(s string) string {
	for _, l := range strings.Split(s, "\n") {
		if strings.TrimSpace(l) != "" {
			return l
		}
	}
	return ""
}

// sortedKeys returns section names sorted alphabetically.
func sortedKeys(m map[string]*NoteSection) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

// notebookRead (MCP notebook_read).
func (s *Server) notebookRead(section string, last int, search string) (string, *NotebookReadError) {
	var out string
	err := transact(s.bus, NotebookReadStorage, func(st *State) *NotebookReadError {
		s.touch(st)
		var serr *StorageError
		out, serr = s.bus.renderNotebook(s.info.Repo, strings.TrimSpace(section), last, strings.TrimSpace(search))
		return fromStorage(NotebookReadStorage, serr)
	})
	if err != nil {
		return "", err
	}
	return out, nil
}

// notebookAppend (MCP notebook_append).
func (s *Server) notebookAppend(text, tag string) (string, *NotebookAppendError) {
	text = strings.TrimSpace(text)
	if text == "" {
		return "", opErr(NotebookAppendMissingText, "%s", missing("text"))
	}
	err := transact(s.bus, NotebookAppendStorage, func(st *State) *NotebookAppendError {
		s.touch(st)
		entry := NoteEntry{TS: Now(), Author: s.me, Task: s.info.Task, Tag: strings.TrimSpace(tag), Text: text}
		return fromStorage(NotebookAppendStorage, s.bus.appendNote(s.info.Repo, entry))
	})
	if err != nil {
		return "", err
	}
	return "Appended to the repository notebook " + s.info.Repo + ".", nil
}

// notebookWriteSection (MCP notebook_write_section): overwrite, create or (empty text) delete a section;
// the previous text is kept and the change is logged.
func (s *Server) notebookWriteSection(name, text string) (string, *NotebookWriteSectionError) {
	name = strings.TrimSpace(name)
	if name == "" {
		return "", opErr(NotebookWriteSectionMissingName, "%s", missing("name"))
	}
	var msg string
	err := transact(s.bus, NotebookWriteSectionStorage, func(st *State) *NotebookWriteSectionError {
		s.touch(st)
		secs, serr := s.bus.loadSections(s.info.Repo)
		if serr != nil {
			return fromStorage(NotebookWriteSectionStorage, serr)
		}
		old := secs[name]
		note := NoteEntry{TS: Now(), Author: s.me, Task: s.info.Task, Tag: "section"}
		if strings.TrimSpace(text) == "" {
			if old == nil {
				msg = "The section did not exist."
				return nil
			}
			delete(secs, name)
			note.Text = fmt.Sprintf("deleted section %q (had %d chars)", name, len(old.Text))
			msg = "Deleted section " + name + "."
		} else {
			sec := &NoteSection{Text: strings.TrimSpace(text), Author: s.me, Task: s.info.Task, Updated: Now()}
			if old != nil {
				sec.Previous = old.Text
				note.Text = fmt.Sprintf("overwrote section %q (was %d chars, now %d)", name, len(old.Text), len(sec.Text))
			} else {
				note.Text = fmt.Sprintf("created section %q", name)
			}
			secs[name] = sec
			msg = "Saved section " + name + "."
		}
		if serr := s.bus.saveSections(s.info.Repo, secs); serr != nil {
			return fromStorage(NotebookWriteSectionStorage, serr)
		}
		// the section itself is saved; the log entry about the change is auxiliary
		if serr := s.bus.appendNote(s.info.Repo, note); serr != nil {
			warnSideEffect("log section change", serr, "section", name)
		}
		return nil
	})
	if err != nil {
		return "", err
	}
	return msg, nil
}

// teamToolDefs returns wait_for_message and notebook tools (everyone) plus team tools (team mode).
func teamToolDefs(inTeam bool) []map[string]any {
	str := func(d string) map[string]any { return map[string]any{"type": "string", "description": d} }
	num := func(d string) map[string]any { return map[string]any{"type": "integer", "description": d} }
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
	defs := []map[string]any{
		tool("wait_for_message", "Wait (blocking, max 600 s) for a message to you or your team — e.g. a teammate's reply. "+
			"When one arrives, returns all unread messages. With 'from' it waits only for that sender.",
			obj(map[string]any{
				"from":              str("Optional: wait only for a message from this agent"),
				"timeout_seconds":   num("Maximum wait in seconds (default 300, max 600)"),
				"include_broadcast": map[string]any{"type": "boolean", "description": "Whether messages to 'all' also end the wait (default: no)"},
			})),
		tool("finding_add", "Record a finding about repository files: a flaky test, misleading code or documentation, or tool behaviour.",
			obj(map[string]any{"kind": str("flaky_test, trap or environment"), "paths": map[string]any{"type": "array", "items": map[string]any{"type": "string"}, "description": "Repository-relative file or directory paths (at most ten)"}, "text": str("Finding text (1–600 characters)")}, "kind", "paths", "text")),
		tool("finding_resolve", "Resolve a finding when its cause is fixed or the note is wrong.",
			obj(map[string]any{"id": str("Finding ID, e.g. F-1"), "reason": str("Resolution reason (1–300 characters)")}, "id", "reason")),
		tool("notebook_read", "Read the persistent repository notebook (shared by all agents and tasks): section list + latest log entries, "+
			"a full section (section) or a search (search).",
			obj(map[string]any{"section": str("Name of the section to read in full"), "last": num("How many latest log entries (default 15)"), "search": str("Search for a phrase in sections and in the log")})),
		tool("notebook_append", "Append a note for later sessions of your work (what is done, decisions and why, what is left). A finding about files — a flaky test, a trap in the code, a tool's behaviour — goes to finding_add, which shows it to the next agents on those files.",
			obj(map[string]any{"text": str("Entry text — concise and specific"), "tag": str("Optional tag, e.g. hardware, toolchain, conventions")}, "text")),
		tool("notebook_write_section", "Overwrite (or create) a named section of the repository notebook, e.g. 'hypotheses', 'verified', 'work split <team>'. Empty text deletes the section.",
			obj(map[string]any{"name": str("Section name"), "text": str("Full new section text (markdown)")}, "name", "text")),
	}
	if inTeam {
		defs = append(defs,
			tool("team_status", "Show the team: members, their state (active/sleeping/done), branches, worktrees, stage and the coordinator.", obj(map[string]any{})),
			tool("claim_lead", "Volunteer as team coordinator. The first one wins; the others learn who coordinates.", obj(map[string]any{})),
			tool("handover_lead", "The coordinator hands the role over to another team member.", obj(map[string]any{"to": str("Member name")}, "to")),
		)
	}
	return defs
}

// ---------------------------------------------------------------- CLI used by the `agent` script

// team-create: team JSON on stdin.
func cmdTeamCreate(args []string) {
	fs := newFlagSet("team-create")
	dir := fs.String("dir", defaultDir(), "state directory")
	parseFlags(fs, args)
	var t Team
	if err := json.NewDecoder(os.Stdin).Decode(&t); err != nil {
		exitOn(&CmdTeamCreateError{Cause: CmdTeamCreateInvalidJSON, Message: "cannot decode the team JSON on stdin: " + err.Error(),
			Err: errors.Join(ErrInvalidArgument, err)})
	}
	if t.ID == "" || len(t.Members) == 0 {
		exitOn(opErr(CmdTeamCreateMissingFields, "the team JSON needs an id and members").asError())
	}
	t.Created = Now()
	b := &Bus{dir: *dir}
	exitOn(transact(b, CmdTeamCreateStorage, func(st *State) *CmdTeamCreateError {
		st.Teams[t.ID] = &t
		var announcement busEvent = EventTeamCreated{Team: t.ID, Members: t.names()}
		if t.Resumed != "" {
			announcement = EventTeamResumed{Team: t.ID, Previous: t.Resumed, Members: t.names(), Lead: t.Lead}
		}
		_, serr := b.post(st, "agentbus", teamRecipient(t.ID), announcement)
		return fromStorage(CmdTeamCreateStorage, serr)
	}).asError())
}

// team-set changes a member's state; for "sleeping" it wakes the member right away if messages or board items wait for it.
func cmdTeamSet(args []string) {
	fs := newFlagSet("team-set")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team ID")
	agent := fs.String("agent", "", "member")
	state := fs.String("state", "", "the member's new state (active | sleeping | done | stopped | excluded | hung)")
	parseFlags(fs, args)
	newState, verr := parseEnum[MemberState](*state, "member state")
	exitOn(fromValue(CmdTeamSetInvalidState, verr).asError())
	b := &Bus{dir: *dir}
	var out cliWriter
	exitOn(transact(b, CmdTeamSetStorage, func(st *State) *CmdTeamSetError {
		woke, err := setMemberState(b, st, *team, *agent, newState)
		if err != nil {
			return err
		}
		if woke != "" {
			out.println(woke)
		}
		return fromStorage(CmdTeamSetStorage, out.err)
	}).asError())
}

// setMemberState sets a member's state inside a bus transaction. A member going to sleep while a message waits for
// it, or new board work does, is woken at once (wakeFn) — the same logic for a local member (agentbus team-set) and
// a remote one (its node's heartbeat on the lead). It returns "waking", "waking (board)" or "".
func setMemberState(b *Bus, st *State, team, agent string, newState MemberState) (string, *CmdTeamSetError) {
	t := st.Teams[team]
	if t == nil || t.Members[agent] == nil {
		return "", opErr(CmdTeamSetNoSuchMember, "no member %s in team %s", agent, team)
	}
	m := t.Members[agent]
	if m.State == MemberExcluded && newState != MemberDone {
		return "", nil // exclusion is final
	}
	m.State = newState
	if newState != MemberSleeping || t.Done {
		return "", nil
	}
	msgs, serr := b.messages()
	if serr != nil {
		return "", fromStorage(CmdTeamSetStorage, serr)
	}
	cur := cursor(st, agent, team)
	for _, msg := range msgs {
		if msg.ID > cur && !msg.Quiet && isForSession(st, msg, agent, team, m.Task, false) {
			m.State = MemberWaking
			logInfo(LogMemberWokenBy, "team", t.ID, "member", agent, "cause", "unread", "message_id", msg.ID, "kind", msg.Kind, "from", msg.From)
			b.wakeMember(t, m.Task)
			return "waking", nil
		}
	}
	// Work for this member appeared on the board since it last looked (it may have been added while the member
	// was finishing). Items it has already seen do not wake it again: a member that leaves an item alone (e.g.
	// one the coordinator keeps for later) would otherwise be woken in an endless loop.
	if t.BoardRev > m.BoardSeen && t.hasWorkFor(agent, m) {
		m.State = MemberWaking
		m.BoardSeen = t.BoardRev
		logInfo(LogMemberWokenBy, "team", t.ID, "member", agent, "cause", "board", "board_rev", t.BoardRev)
		b.wakeMember(t, m.Task)
		return "waking (board)", nil
	}
	return "", nil
}

// team-done: marks a team finished (nothing to do for an unknown or already finished team).
func cmdTeamDone(args []string) {
	fs := newFlagSet("team-done")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team ID")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	exitOn(transact(b, CmdTeamDoneStorage, func(st *State) *CmdTeamDoneError {
		t := st.Teams[*team]
		if t == nil || t.Done {
			return nil
		}
		t.Done = true
		_, serr := b.post(st, "agentbus", teamRecipient(t.ID), EventTeamFinished{Team: t.ID})
		return fromStorage(CmdTeamDoneStorage, serr)
	}).asError())
}

// team-get: prints a team as JSON (exit status 3 = no such team, see ErrorClass.ExitCode).
func cmdTeamGet(args []string) {
	fs := newFlagSet("team-get")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team ID")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	exitOn(transact(b, CmdTeamGetStorage, func(st *State) *CmdTeamGetError {
		t := st.Teams[*team]
		if t == nil {
			return opErr(CmdTeamGetNoSuchTeam, "no team %s (pass --team <id>; inside an agent run, use the MCP tool team_status instead of the agentbus CLI)", *team)
		}
		return fromStorage(CmdTeamGetStorage, printJSON(t))
	}).asError())
}

// team-list: human-readable list of teams.
func cmdTeamList(args []string) {
	fs := newFlagSet("team-list")
	dir := fs.String("dir", defaultDir(), "state directory")
	all := fs.Bool("all", false, "include finished")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	var out cliWriter
	exitOn(transact(b, CmdTeamListStorage, func(st *State) *CmdTeamListError {
		ids := make([]string, 0, len(st.Teams))
		for id := range st.Teams {
			ids = append(ids, id)
		}
		sort.Strings(ids)
		for _, id := range ids {
			t := st.Teams[id]
			if t.Done && !*all {
				continue
			}
			state := "active"
			if t.Done {
				state = "finished"
			}
			lead := t.Lead
			if lead == "" {
				lead = "—"
			}
			out.printf("%s [%s] repo %s, coordinator %s\n", t.ID, state, t.Repo, lead)
			for _, n := range t.names() {
				m := t.Members[n]
				out.printf("  %-12s %-9s %s\n", n, m.State, m.Task)
			}
		}
		return fromStorage(CmdTeamListStorage, out.err)
	}).asError())
}

// notes: prints a repository notebook (or lists notebooks).
func cmdNotes(args []string) {
	fs := newFlagSet("notes")
	dir := fs.String("dir", defaultDir(), "state directory")
	repo := fs.String("repo", "", "repository name")
	section := fs.String("section", "", "section to show")
	last := fs.Int("n", 30, "how many latest log entries")
	search := fs.String("search", "", "phrase to search for")
	list := fs.Bool("list", false, "list repositories that have notebooks")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	if *list || *repo == "" {
		entries, err := os.ReadDir(filepath.Join(*dir, "notebooks"))
		if err != nil && !errors.Is(err, os.ErrNotExist) {
			exitOn(fromStorage(CmdNotesStorage, storageErr(err, "cannot list the notebooks")).asError())
		}
		var out cliWriter
		for _, e := range entries {
			if e.IsDir() {
				out.println(e.Name())
			}
		}
		exitOn(fromStorage(CmdNotesStorage, out.err).asError())
		return
	}
	text, serr := b.renderNotebook(*repo, *section, *last, *search)
	exitOn(fromStorage(CmdNotesStorage, serr).asError())
	var out cliWriter
	out.printf("%s", text)
	exitOn(fromStorage(CmdNotesStorage, out.err).asError())
}

// cmdTeamReplace moves a team member to a replacement agent name.
func cmdTeamReplace(args []string) {
	fs := newFlagSet("team-replace")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team ID")
	from := fs.String("from", "", "outgoing member")
	to := fs.String("to", "", "replacement agent")
	parseFlags(fs, args)
	out, err := teamReplace(&Bus{dir: *dir}, *team, *from, *to)
	exitOn(err.asError())
	var writer cliWriter // command output errors use the operation's storage cause
	writer.println(out)
	exitOn(fromStorage(CmdTeamReplaceStorage, writer.err).asError())
}

// teamReplace atomically transfers a member and its pending work to another agent.
func teamReplace(b *Bus, team, from, to string) (string, *CmdTeamReplaceError) {
	if from == "" || to == "" {
		return "", opErr(CmdTeamReplaceMissingArgument, "--from and --to must be nonempty agent names")
	}
	err := transact(b, CmdTeamReplaceStorage, func(st *State) *CmdTeamReplaceError {
		t := st.Teams[team]
		if t == nil || t.Done {
			return opErr(CmdTeamReplaceNoSuchTeam, "no open team %s", team)
		}
		if from == to {
			return opErr(CmdTeamReplaceSameAgent, "replacement agent %s is the outgoing member", to)
		}
		member := t.Members[from]
		if member == nil {
			return opErr(CmdTeamReplaceNoSuchMember, "no member %s in team %s", from, team)
		}
		if _, present := t.Members[to]; present {
			return opErr(CmdTeamReplaceAlreadyMember, "%s is already a member of team %s", to, team)
		}
		if serr := retargetTeamMessages(b, st, team, from, to); serr != nil {
			return fromStorage(CmdTeamReplaceStorage, serr)
		}
		// Post under the outgoing name before moving it: the replacement can read
		// the notice, while the existing sleeping member is not woken.
		if _, serr := b.post(st, from, teamRecipient(team), memberReplacedEvent{From: from, To: to}); serr != nil {
			return fromStorage(CmdTeamReplaceStorage, serr)
		}
		st.Cursors[messageCursor(to, team)] = cursor(st, from, team)
		delete(t.Members, from)
		member.Agent = to
		t.Members[to] = member
		if t.Lead == from {
			t.Lead = to
		}
		for _, item := range t.Board {
			if item.Status == BoardClaimed && item.Assignee == from {
				item.Assignee = to
			}
		}
		return nil
	}, replacementRollback{})
	if err != nil {
		return "", err
	}
	logInfo(LogMemberReplaced, "team", team, "from", from, "to", to)
	return fmt.Sprintf("REPLACED %s %s", from, to), nil
}

// retargetTeamMessages rewrites only unread recipients under the caller's transaction
// lock, retaining unknown fields and the receipt replay cursor's message boundary.
func retargetTeamMessages(b *Bus, st *State, team, from, to string) *StorageError {
	path := b.path("messages.jsonl")
	var input io.Reader = strings.NewReader("")
	file, err := os.Open(path) //nolint:gosec // G304: fixed message log in the configured bus directory.
	if err == nil {
		input = file
		defer func() { warnReplacementCleanup("close replacement message source", file.Close()) }()
	} else if !errors.Is(err, os.ErrNotExist) {
		return storageErr(err, "cannot open %s", path)
	}
	out, err := os.CreateTemp(b.dir, "replacement-messages-*")
	if err != nil {
		return storageErr(err, "cannot create replacement message log")
	}
	defer func() {
		// A failed operation may leave a partial temporary file; it is never published.
		if err := os.Remove(out.Name()); err != nil && !errors.Is(err, os.ErrNotExist) {
			warnReplacementCleanup("remove replacement message temporary file", err)
		}
	}()
	if serr := streamTeamMessages(input, out, st, team, from, to); serr != nil {
		warnReplacementCleanup("close failed replacement message log", out.Close())
		return serr
	}
	if err := out.Sync(); err != nil {
		warnReplacementCleanup("close failed replacement message log", out.Close())
		return storageErr(err, "cannot flush replacement message log")
	}
	if err := out.Close(); err != nil {
		return storageErr(err, "cannot close replacement message log")
	}
	if err := os.Rename(out.Name(), path); err != nil {
		return storageErr(err, "cannot replace %s", path)
	}
	return nil
}

// streamTeamMessages retains only one message line at a time, preserving unknown JSON fields.
func streamTeamMessages(input io.Reader, output io.Writer, st *State, team, from, to string) *StorageError {
	reader := bufio.NewReader(input)
	var oldEnd int64 // byte boundary in the original log
	offset := st.OwnedReceiptOffset
	cur := cursor(st, from, team)
	for {
		line, err := reader.ReadBytes('\n')
		if err != nil && !errors.Is(err, io.EOF) {
			return storageErr(err, "cannot read replacement messages")
		}
		if len(line) == 0 {
			break
		}
		oldEnd += int64(len(line))
		next := line
		if len(bytes.TrimSpace(line)) > 0 {
			var message Message // envelope used to identify unread messages of this team
			if err := json.Unmarshal(line, &message); err != nil {
				return storageErr(err, "cannot decode replacement message")
			}
			if message.Team == team && message.To == from && message.ID > cur {
				var fields map[string]json.RawMessage // retain fields unknown to this bus version
				if err := json.Unmarshal(line, &fields); err != nil {
					return storageErr(err, "cannot decode replacement message fields")
				}
				recipient, err := json.Marshal(to)
				if err != nil {
					return storageErr(err, "cannot encode replacement recipient")
				}
				fields["to"] = recipient
				encoded, err := json.Marshal(fields)
				if err != nil {
					return storageErr(err, "cannot encode replacement message")
				}
				next = append(encoded, '\n')
			}
		}
		if oldEnd <= st.OwnedReceiptOffset {
			offset += int64(len(next)) - int64(len(line))
		}
		if n, err := output.Write(next); err != nil {
			return storageErr(err, "cannot write replacement message log")
		} else if n != len(next) {
			return storageErr(io.ErrShortWrite, "cannot write complete replacement message")
		}
	}
	st.OwnedReceiptOffset = offset
	return nil
}

// cmdTeamAdd adds an agent with its own task to an open team; --member is one entry of team-create's members map.
func cmdTeamAdd(args []string) {
	fs := newFlagSet("team-add")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team ID")
	agent := fs.String("agent", "", "agent to add")
	member := fs.String("member", "", "member record JSON: task, branch, worktree, tier, state, provider")
	parseFlags(fs, args)
	out, err := teamAdd(&Bus{dir: *dir}, *team, *agent, *member)
	exitOn(err.asError())
	var writer cliWriter // command output errors use the operation's storage cause
	writer.println(out)
	exitOn(fromStorage(CmdTeamAddStorage, writer.err).asError())
}

// teamAdd adds agent to an open team with the member record memberJSON and tells the team with a member_added notice.
// The new member reads from that notice on: the messages before its join are not its to read.
func teamAdd(b *Bus, team, agent, memberJSON string) (string, *CmdTeamAddError) {
	if team == "" || agent == "" || memberJSON == "" {
		return "", opErr(CmdTeamAddMissingArgument, "--team, --agent and --member must be nonempty")
	}
	var member TeamMember
	if err := json.Unmarshal([]byte(memberJSON), &member); err != nil {
		return "", &CmdTeamAddError{Cause: CmdTeamAddInvalidMember, Message: "cannot decode the member JSON: " + err.Error(),
			Err: errors.Join(ErrInvalidArgument, err)}
	}
	member.Agent = agent
	member.BoardSeen = 0
	err := transact(b, CmdTeamAddStorage, func(st *State) *CmdTeamAddError {
		t := st.Teams[team]
		if t == nil || t.Done {
			return opErr(CmdTeamAddNoSuchTeam, "no open team %s", team)
		}
		if _, present := t.Members[agent]; present {
			return opErr(CmdTeamAddAlreadyMember, "%s is already a member of team %s", agent, team)
		}
		for name, other := range t.Members {
			if other.Task == member.Task {
				return opErr(CmdTeamAddAlreadyMember, "task %s is already the task of %s in team %s", member.Task, name, team)
			}
		}
		// The notice is posted before the member is listed, so the member is not woken by its own join.
		notice, serr := b.post(st, "agentbus", teamRecipient(team), memberAddedEvent{Agent: agent, Task: member.Task, Tier: member.Tier})
		if serr != nil {
			return fromStorage(CmdTeamAddStorage, serr)
		}
		st.Cursors[messageCursor(agent, team)] = notice.ID
		t.Members[agent] = &member
		return nil
	})
	if err != nil {
		return "", err
	}
	return "ADDED " + agent, nil
}

// cmdTeamTrade swaps two members' task bindings and prints the committed trade.
func cmdTeamTrade(args []string) {
	fs := newFlagSet("team-trade")
	dir := fs.String("dir", defaultDir(), "state directory")
	team := fs.String("team", "", "team ID")
	a := fs.String("a", "", "first member")
	bName := fs.String("b", "", "second member")
	parseFlags(fs, args)
	out, err := teamTrade(&Bus{dir: *dir}, *team, *a, *bName)
	exitOn(err.asError())
	var writer cliWriter // command output failures use the operation's storage cause
	writer.println(out)
	exitOn(fromStorage(CmdTeamTradeStorage, writer.err).asError())
}

// teamTrade exchanges two members' task bindings in one transaction.
func teamTrade(b *Bus, team, a, bName string) (string, *CmdTeamTradeError) {
	if a == "" || bName == "" {
		return "", opErr(CmdTeamTradeMissingArgument, "--a and --b must be nonempty agent names")
	}
	if a == bName {
		return "", opErr(CmdTeamTradeSameAgent, "cannot trade member %s with itself", a)
	}
	var aTask, bTask string // committed task bindings for the log record
	err := transact(b, CmdTeamTradeStorage, func(st *State) *CmdTeamTradeError {
		t := st.Teams[team]
		if t == nil || t.Done {
			return opErr(CmdTeamTradeNoSuchTeam, "no open team %s", team)
		}
		first, second := t.Members[a], t.Members[bName]
		if first == nil {
			return opErr(CmdTeamTradeNoSuchMember, "no member %s in team %s", a, team)
		}
		if second == nil {
			return opErr(CmdTeamTradeNoSuchMember, "no member %s in team %s", bName, team)
		}
		first.Task, second.Task = second.Task, first.Task
		first.Branch, second.Branch = second.Branch, first.Branch
		first.Worktree, second.Worktree = second.Worktree, first.Worktree
		aTask, bTask = first.Task, second.Task
		return nil
	})
	if err != nil {
		return "", err
	}
	logInfo(LogMembersTraded, "team", team, "a", a, "b", bName, "a_task", aTask, "b_task", bTask)
	return fmt.Sprintf("TRADED %s %s", a, bName), nil
}
