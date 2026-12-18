// agentbus — a minimal MCP server (stdio) for agent communication, coordination and resource reservations.
//
// Go standard library only. Every agent (Claude Code, Codex CLI, ...) starts
// its own `agentbus serve` instance; all instances share state in the --dir directory:
//
//	state.json      — active agents, reservations, read cursors, investigations, teams, worker requests
//	messages.jsonl  — messages (append-only log)
//	bus.lock        — flock guarding both files
//
// An agent is "active" while the process of its agentbus instance is alive (checked via
// /proc/<pid>/cmdline). Reservations of an agent that disappeared are released automatically.
//
// Human-facing subcommands: send, log, status, release.
package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"net/url"
	"os"
	"os/signal"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const (
	// version is reported to MCP clients in the initialize response (serverInfo.version).
	version = "0.6.0"
	// defaultProto is the MCP protocol version we answer with when the client does not send one.
	defaultProto = "2025-06-18"
	// maxWaitSeconds caps every blocking tool call (reserve with wait_seconds, wait_for_message): one call
	// never blocks an agent for more than 10 minutes, which also keeps it well under the hang watchdog.
	maxWaitSeconds = 600
	// pollInterval is how often blocking calls re-check the shared state while they wait.
	pollInterval = 3 * time.Second
)

// ---------------------------------------------------------------- state

// Message is one entry in the append-only message log (messages.jsonl).
type Message struct {
	ID   int64     `json:"id"`   // monotonically increasing; read cursors compare against it
	TS   Timestamp `json:"ts"`   // local time, "2006-01-02 15:04:05"
	From string    `json:"from"` // sender: agent name, "agentbus" for system notices, or the human's user name
	// To is the recipient: an agent's name, the ID of a member's task (a direct message to that task, written from
	// outside teams), "all", or "team:<team id>".
	To    string          `json:"to"`
	Kind  MessageKind     `json:"kind,omitempty"`  // event type (see events.go); "" in messages of older versions = chat
	Data  json.RawMessage `json:"data,omitempty"`  // the event's fields as JSON (for log pipelines and tools)
	Text  string          `json:"text"`            // the rendered text agents and humans read
	Quiet bool            `json:"quiet,omitempty"` // wakes nobody (a chat sent with wake=false): read on the reader's next run
	// Team is the team a direct message is bound to: it is for the named agent in that team only. Empty in a broadcast,
	// a "team:<id>" message and the messages of older versions, which are read by the name as before.
	Team string `json:"team,omitempty"`
	// Task is the task a direct message is for: only the session of that task reads it and only that member is woken.
	// Empty in the messages of older versions and in those bound by name or team alone.
	Task string `json:"task,omitempty"`
}

// quietEvent is an event that may ask to wake nobody (a chat sent with wake=false).
type quietEvent interface{ quiet() bool }

// Presence describes a currently running agent. It exists only while the process of the
// agent's `agentbus serve` instance is alive (see alive and Bus.gc).
type Presence struct {
	Agent    string    `json:"agent"`     // agent name from agents.conf (e.g. "claude-1")
	Task     string    `json:"task"`      // task ID the agent is working on
	Repo     string    `json:"repo"`      // repository name (used e.g. as the notebook key)
	Branch   string    `json:"branch"`    // the agent's git branch
	Worktree string    `json:"worktree"`  // absolute path of the agent's git worktree
	Status   string    `json:"status"`    // free-form stage text set with set_status
	Started  Timestamp `json:"started"`   // when this presence entry was created
	LastSeen Timestamp `json:"last_seen"` // updated on every tool call
	PID      int       `json:"pid"`       // PID of the agent's agentbus process (liveness check)
}

// Waiter is a task that was refused a held reservation (TAKEN) and is woken when the reservation is freed.
type Waiter struct {
	Agent string `json:"agent"` // waiting agent name
	Task  string `json:"task"`  // waiting task ID
}

// Reservation marks a shared resource (debug probe, serial port, test host, ...) as taken.
// It is released explicitly, or automatically when the holding agent disappears.
type Reservation struct {
	Resource string    `json:"resource"` // free-form resource name agreed in the environment notes
	Agent    string    `json:"agent"`    // holder
	Task     string    `json:"task"`     // holder's task
	Note     string    `json:"note"`     // why it was reserved
	Since    Timestamp `json:"since"`    // when the reservation was made
	// PID is the agentbus process of the run that holds it: an agent in two teams has a run in each, and the bus
	// keeps one presence per agent name, so the holder's own process tells when it is gone. 0 in a reservation of
	// an older version: it is held while the agent has a presence.
	PID int `json:"pid,omitempty"`
	// Waiters are tasks that were refused this reservation while it was held; they are woken when it is freed.
	Waiters []Waiter `json:"waiters,omitempty"`
}

// Investigation is a request handled by an investigator (an advanced, expensive model):
// either an agent asking for help with a hard problem (request_investigation), or a PR
// review queued by the `agent` script for teams started with --verify.
//
// Status lifecycle: queued | waitroom → starting → running ⇄ waiting_human → done | failed;
// "rejected" when the queue was full and the agent chose not to wait.
type Investigation struct {
	ID            int64               `json:"id"`                      // sequential number shown as "#ID" to agents and humans
	FromAgent     string              `json:"from_agent"`              // requesting agent
	FromTask      string              `json:"from_task"`               // requesting task (the result is delivered to it)
	Repo          string              `json:"repo"`                    // repository name of the requesting task
	Branch        string              `json:"branch"`                  // requester's branch; the investigator starts from its tip
	Worktree      string              `json:"worktree"`                // requester's worktree (read-only for the investigator)
	Question      string              `json:"question"`                // what the requester wants investigated (one specific question)
	Context       string              `json:"context"`                 // what the requester already knows: checks done, hypotheses, relevant files
	Status        InvestigationStatus `json:"status"`                  // lifecycle state, see the type comment
	Created       Timestamp           `json:"created"`                 // when the request was made
	Started       Timestamp           `json:"started,omitempty"`       // when an investigator picked it up
	Finished      Timestamp           `json:"finished,omitempty"`      // when it ended (done, failed or cancelled)
	InvTask       string              `json:"inv_task,omitempty"`      // task ID of the investigator run
	File          string              `json:"file"`                    // markdown record: question → result → decision
	Summary       string              `json:"summary,omitempty"`       // one-line result summary
	Decision      string              `json:"decision,omitempty"`      // requester's decision after the result (record_decision)
	Justification string              `json:"justification,omitempty"` // why the requester decided so, including how it verified the result
	DecidedAt     Timestamp           `json:"decided_at,omitempty"`    // when the decision was recorded
	Kind          InvestigationKind   `json:"kind,omitempty"`          // question (""), PR review ("review"), split or conflict
	Item          string              `json:"item,omitempty"`          // task-list item for split and conflict requests
	PRURL         string              `json:"pr_url,omitempty"`        // review only
	PRNumber      int                 `json:"pr_number,omitempty"`     // review only
}

// State is the whole shared bus state, persisted in state.json and always accessed under
// the bus lock (Bus.with). Map keys are IDs/names as strings.
type State struct {
	OwnedReceiptOffset int64 `json:"owned_receipt_offset,omitempty"` // bytes already replayed from messages.jsonl; absent in older states

	NextID       int64                   `json:"next_id"`      // next message ID
	Agents       map[string]*Presence    `json:"agents"`       // running agents by name
	Reservations map[string]*Reservation `json:"reservations"` // taken resources by resource name
	// Cursors is the last read message ID per session: "<agent>/<team id>" for a session in a team, "<agent>" outside
	// teams. A session in a team that has no cursor of its own yet starts from "<agent>", the one cursor that states of
	// older versions kept per agent.
	Cursors        map[string]int64          `json:"cursors"`
	NextInvID      int64                     `json:"next_inv_id"`    // last investigation ID issued
	Investigations map[string]*Investigation `json:"investigations"` // by ID
	Teams          map[string]*Team          `json:"teams"`          // by team ID
	NextHelperID   int64                     `json:"next_helper_id"` // last worker request ID issued
	Helpers        map[string]*Helper        `json:"helpers"`        // worker requests (delegate) by ID
}

// Bus is a handle to the shared state directory (state.json, messages.jsonl, bus.lock,
// notebooks/, checkpoints/).
type Bus struct {
	dir      string        // absolute path of the state directory (default ~/agents/bus)
	programs servePrograms // optional trusted executables for this server process only
}

// path returns the absolute path of a file in the state directory.
func (b *Bus) path(n string) string { return filepath.Join(b.dir, n) }

// load reads a snapshot while holding the bus lock, including receipt repair and
// its cursor save. Callers already holding the lock must use loadLocked instead.
func (b *Bus) load() (*State, *StorageError) {
	var st *State // snapshot read under the same lock as receipt repair
	serr := b.withLock(func() *StorageError {
		var loadErr *StorageError // failure from loading or repairing the snapshot
		st, loadErr = b.loadLocked()
		return loadErr
	})
	return st, serr
}

// loadLocked reads state.json (missing file = empty state) and initialises nil maps.
// The caller must hold the bus lock: receipt recovery can save the whole state.
// An unknown enum value in the file is a decoding error (see types.go).
func (b *Bus) loadLocked() (*State, *StorageError) {
	if serr := b.recoverReplacement(); serr != nil {
		return nil, serr
	}
	st := &State{}
	data, err := os.ReadFile(b.path("state.json"))
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return nil, storageErr(err, "cannot read %s", b.path("state.json"))
	}
	if len(data) > 0 {
		if err := json.Unmarshal(data, st); err != nil {
			var verr *ValueError
			if errors.As(err, &verr) {
				return nil, storageErr(err, "cannot decode %s: it contains a value this version does not know "+
					"(written by a newer version or edited by hand; see README, Troubleshooting)", b.path("state.json"))
			}
			return nil, storageErr(err, "cannot decode %s", b.path("state.json"))
		}
	}
	if st.Agents == nil {
		st.Agents = map[string]*Presence{}
	}
	if st.Reservations == nil {
		st.Reservations = map[string]*Reservation{}
	}
	if st.Cursors == nil {
		st.Cursors = map[string]int64{}
	}
	if st.Investigations == nil {
		st.Investigations = map[string]*Investigation{}
	}
	if st.Teams == nil {
		st.Teams = map[string]*Team{}
	}
	if st.Helpers == nil {
		st.Helpers = map[string]*Helper{}
	}
	if st.NextID == 0 {
		st.NextID = 1
	}
	if serr := b.restoreOwnedSettlements(st); serr != nil {
		return nil, serr
	}
	return st, nil
}

// save writes state.json atomically (temp file + rename).
func (b *Bus) save(st *State) *StorageError {
	data, err := json.MarshalIndent(st, "", "  ")
	if err != nil {
		return storageErr(err, "cannot encode the bus state")
	}
	tmp := b.path("state.json.tmp")
	if err := os.WriteFile(tmp, data, 0o600); err != nil {
		return storageErr(err, "cannot write %s", tmp)
	}
	if err := os.Rename(tmp, b.path("state.json")); err != nil {
		return storageErr(err, "cannot replace %s", b.path("state.json"))
	}
	return nil
}

// withLock serializes independent bus files with the same cross-process flock.
func (b *Bus) withLock(fn func() *StorageError) *StorageError {
	if err := os.MkdirAll(b.dir, 0o700); err != nil {
		return storageErr(err, "cannot create the state directory %s", b.dir)
	}
	f, err := os.OpenFile(b.path("bus.lock"), os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return storageErr(err, "cannot open the lock file")
	}
	defer func() {
		if err := f.Close(); err != nil {
			warnSideEffect("close lock file", storageErr(err, "cannot close the lock file"))
		}
	}()
	if err := syscall.Flock(int(f.Fd()), syscall.LOCK_EX); err != nil {
		return storageErr(err, "cannot lock the bus state")
	}
	defer func() {
		if err := syscall.Flock(int(f.Fd()), syscall.LOCK_UN); err != nil {
			warnSideEffect("unlock", storageErr(err, "cannot unlock the bus state"))
		}
	}()
	return fn()
}

// locked runs fn on the shared state under an exclusive lock (after removing stale entries) and saves the
// state afterwards. Only storage can fail here; failures of the operation itself are fn's business.
func (b *Bus) locked(fn func(*State)) *StorageError {
	return b.withLock(func() *StorageError {
		st, serr := b.loadLocked()
		if serr != nil {
			return serr
		}
		b.gc(st)
		fn(st)
		return b.save(st)
	})
}

// transact runs one operation on the shared state. A storage failure (lock, load, save) becomes the
// operation's storage cause; otherwise the operation's own error (or nil) is returned.
// Passing replacementRollback also restores state and messages after any failure.
func transact[C opCause](b *Bus, storage C, fn func(*State) *OpError[C], rollback ...replacementRollback) *OpError[C] {
	if len(rollback) > 0 {
		return replacementTransact(b, storage, fn)
	}
	var opErr *OpError[C]
	if serr := b.locked(func(st *State) { opErr = fn(st) }); serr != nil {
		return fromStorage(storage, serr)
	}
	return opErr
}

// alive reports whether pid belongs to a running agentbus process (guards against PID reuse).
func alive(pid int) bool {
	if pid <= 0 {
		return false
	}
	cmd, err := os.ReadFile(fmt.Sprintf("/proc/%d/cmdline", pid))
	return err == nil && bytes.Contains(cmd, []byte("agentbus"))
}

// held reports whether the run that took the reservation is still there: its own process, or — for a reservation
// of an older version, which names no process — a presence of its agent.
func (r *Reservation) held(st *State) bool {
	if r.PID != 0 {
		return alive(r.PID)
	}
	_, ok := st.Agents[r.Agent]
	return ok
}

// maxReservationWaiters caps how many refused tasks a reservation records to wake when freed.
const maxReservationWaiters = 16

// addWaiter records a refused caller once (by task), up to maxReservationWaiters.
func (r *Reservation) addWaiter(agent, task string) {
	if len(r.Waiters) >= maxReservationWaiters {
		return
	}
	for _, w := range r.Waiters {
		if w.Task == task && (task != "" || w.Agent == agent) {
			return
		}
	}
	r.Waiters = append(r.Waiters, Waiter{Agent: agent, Task: task})
}

// freeReservation deletes res, announces its release to "all", and notifies each waiter with EventFreed bound to
// the waiter's task so sleeping waiters in any team wake up.
func (b *Bus) freeReservation(st *State, res string, r *Reservation, from string, announce busEvent) *StorageError {
	delete(st.Reservations, res)
	if _, err := b.post(st, from, "all", announce); err != nil {
		return err
	}
	ev := EventFreed{Resource: res}
	for _, w := range r.Waiters {
		if _, err := b.postTo(st, binding{task: w.Task}, "agentbus", w.Agent, ev); err != nil {
			return err
		}
	}
	return nil
}

// gc removes presences of dead agentbus processes and releases their reservations. Announcing an
// automatic release is a side effect of whatever operation triggered the cleanup, so a failure is logged.
func (b *Bus) gc(st *State) {
	for name, p := range st.Agents {
		if !alive(p.PID) {
			delete(st.Agents, name)
			logInfo(LogAgentGone, "agent", name, "agent_pid", p.PID)
		}
	}
	for res, r := range st.Reservations {
		if !r.held(st) {
			ev := EventAutoReleased{Resource: res, Holder: r.Agent, Reason: ReleaseAgentGone}
			if err := b.freeReservation(st, res, r, "agentbus", ev); err != nil {
				warnSideEffect("announce auto-release", err, "resource", res, "holder", r.Agent)
			}
		}
	}
}

// teamRecipient returns the message recipient that addresses every member of a team.
func teamRecipient(teamID string) string { return "team:" + teamID }

// messageTextMax is the longest message its readers get whole: a longer one is cut to messageTextShown characters,
// with how to read it whole (read_message), and kept whole in messages-full/<id>.txt.
const messageTextMax = 2000

// messageTextShown is how much of a cut message its readers get.
const messageTextShown = 1500

// keepWhole stores a long message's whole text for read_message.
func (b *Bus) keepWhole(id int64, text string) *StorageError {
	dir := b.path("messages-full")
	if err := os.MkdirAll(dir, 0o750); err != nil {
		return storageErr(err, "cannot make %s", dir)
	}
	f := filepath.Join(dir, fmt.Sprintf("%d.txt", id))
	if err := os.WriteFile(f, []byte(text), 0o600); err != nil {
		return storageErr(err, "cannot keep message #%d whole in %s", id, f)
	}
	return nil
}

// readMessage gives one message whole by its number: a cut one from messages-full/, any other as it was posted. A message
// of the agent's other team is not this session's to read (see otherSession): it is answered as no such message.
func (s *Server) readMessage(id int) (string, *ReadMessageError) {
	var found *Message
	err := transact(s.bus, ReadMessageStorage, func(st *State) *ReadMessageError {
		msgs, serr := s.bus.messages()
		if serr != nil {
			return fromStorage(ReadMessageStorage, serr)
		}
		for i := range msgs {
			if msgs[i].ID == int64(id) && !otherSession(st, msgs[i], s.me, s.team, s.info.Task) {
				found = &msgs[i]
			}
		}
		return nil
	})
	if err != nil {
		return "", err
	}
	if found == nil {
		return "", opErr(ReadMessageNoSuchMessage, "no message #%d", id)
	}
	f := filepath.Join(s.bus.path("messages-full"), fmt.Sprintf("%d.txt", id))
	b, rerr := os.ReadFile(f) // #nosec G304 -- the bus's own directory and a number; no request text reaches the path
	if rerr == nil {
		return string(b), nil
	}
	if !errors.Is(rerr, os.ErrNotExist) {
		return "", fromStorage(ReadMessageStorage, storageErr(rerr, "cannot read %s", f))
	}
	return fmtMsg(*found), nil
}

// post appends an event to messages.jsonl (caller holds the lock) and wakes sleeping recipients; its direct messages
// are bound to no team.
func (b *Bus) post(st *State, from, to string, ev busEvent) (Message, *StorageError) {
	return b.postTo(st, binding{}, from, to, ev)
}

// postIn appends an event whose direct messages are bound to the team team, and wakes its sleeping recipients.
func (b *Bus) postIn(st *State, team, from, to string, ev busEvent) (Message, *StorageError) {
	return b.postTo(st, binding{team: team}, from, to, ev)
}

// binding is what a direct message is bound to: a team, a task, both or neither (read by the agent's name).
type binding struct {
	team string // the team whose session of the agent reads it ("" = any)
	task string // the task whose session alone reads it ("" = any)
}

// postTo appends an event whose direct messages are bound as bind says, and wakes its sleeping recipients.
func (b *Bus) postTo(st *State, bind binding, from, to string, ev busEvent) (Message, *StorageError) {
	data, err := json.Marshal(ev)
	if err != nil {
		return Message{}, storageErr(err, "cannot encode a %s event", ev.Kind())
	}
	m := Message{ID: st.NextID, TS: Now(), From: from, To: to, Kind: ev.Kind(), Data: data, Text: ev.Text(), Team: bind.team, Task: bind.task}
	if q, ok := ev.(quietEvent); ok && q.quiet() {
		m.Quiet = true
	}
	if r := []rune(m.Text); len(r) > messageTextMax { // kept whole aside; its readers get its start and how to read it all
		if serr := b.keepWhole(m.ID, m.Text); serr != nil {
			return Message{}, serr
		}
		m.Text = fmt.Sprintf("%s\n… (%d more characters: read_message id=%d gives it whole)", string(r[:messageTextShown]), len(r)-messageTextShown, m.ID)
	}
	line, err := json.Marshal(m)
	if err != nil {
		return Message{}, storageErr(err, "cannot encode message #%d", m.ID)
	}
	if serr := appendFile(b.path("messages.jsonl"), string(line)+"\n"); serr != nil {
		return Message{}, serr
	}
	st.NextID++
	logInfo(LogMessagePosted, "message_id", m.ID, "kind", m.Kind, "from", from, "to", to)
	b.wakeFor(st, m)
	return m, nil
}

// messages reads the whole message log. A corrupt line is skipped (and reported once) so that it does not
// hide all other messages.
func (b *Bus) messages() ([]Message, *StorageError) {
	f, err := os.Open(b.path("messages.jsonl"))
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, storageErr(err, "cannot read the message log")
	}
	defer func() {
		if err := f.Close(); err != nil {
			warnSideEffect("close message log", storageErr(err, "cannot close the message log"))
		}
	}()
	var out []Message
	lineNo := 0
	r := bufio.NewReader(f)
	for {
		line, rerr := r.ReadBytes('\n')
		lineNo++
		if len(bytes.TrimSpace(line)) > 0 {
			var m Message
			if err := json.Unmarshal(line, &m); err != nil {
				warnOnce(fmt.Sprintf("messages.jsonl:%d", lineNo), LogCorruptMessageLine,
					storageErr(err, "cannot decode line %d of the message log", lineNo))
			} else {
				out = append(out, m)
			}
		}
		if errors.Is(rerr, io.EOF) {
			break
		}
		if rerr != nil {
			return nil, storageErr(rerr, "cannot read the message log")
		}
	}
	return out, nil
}

// fmtMsg renders a message as a single line.
func fmtMsg(m Message) string {
	return fmt.Sprintf("[#%d %s] %s → %s: %s", m.ID, m.TS, m.From, m.To, m.Text)
}

// ---------------------------------------------------------------- MCP server

// Server is one `agentbus serve` instance — the MCP server of a single agent run.
type Server struct {
	investigations    investigationTools // investigation access granted by the daemon for this task role
	taskDir           string             // the agent's task directory (--task-dir): a long-run mark there asks it to end its run
	bus               *Bus               // shared state
	me                string             // this agent's name
	info              Presence           // presence template (task, repo, branch, worktree)
	peers             []string           // configured agent names (shown as inactive when not running)
	out               *json.Encoder      // JSON-RPC output (stdout)
	role              Role               // regular agent or investigator
	queueMax          int                // investigation queue limit (waiting requests)
	tasksDir          string             // tasks directory (investigation records live under it)
	team              string             // team ID when running in team mode, else ""
	tier              Tier               // normal or worker (a cheap model: cannot coordinate or delegate)
	agentCmd          string             // path to the `agent` script (to spawn helper dispatch)
	home              string             // AGENTS_HOME (passed to spawned processes)
	remote            string             // the node a remote team member works on ("" = a local agent); its tools run here
	plan              string             // the path of the requester's plan file (--plan): only a run whose role keeps a plan has one
	workers           []string           // configured pool workers (--workers): used for free worker checks when a team has no workers or for a solo requester
	skipWorkspaceScan bool               // when true (--skip-workspace-scan), delegate skips scanning tasksDir for request-workspace-*.json (full Landlock sandbox)
	harness           bool               // the daemon's `agentbus delegate` subcommand speaks, not an agent's MCP session: its requests are marked ByHarness
}

// touch (re)registers this agent's presence and updates LastSeen.
func (s *Server) touch(st *State) {
	p := st.Agents[s.me]
	if p == nil || p.PID != os.Getpid() {
		cp := s.info
		cp.PID = os.Getpid()
		cp.Started = Now()
		if p != nil {
			cp.Status = p.Status
		}
		p = &cp
		st.Agents[s.me] = p
	}
	p.LastSeen = Now()
}

// register creates this agent's presence at startup.
func (s *Server) register() *StorageError {
	return s.bus.locked(func(st *State) { s.touch(st) })
}

// unregister removes this agent's presence on exit and releases its reservations — unless a newer instance
// of the same agent has taken over the presence. A failure is logged: the presence then stays until the next
// gc notices the dead process.
func (s *Server) unregister() {
	serr := s.bus.locked(func(st *State) {
		p := st.Agents[s.me]
		if p == nil || p.PID != os.Getpid() {
			return // a newer instance of this agent took over the presence entry
		}
		delete(st.Agents, s.me)
		for res, r := range st.Reservations {
			if r.Agent != s.me || r.Task != s.info.Task {
				continue // the agent's other task keeps its own
			}
			ev := EventAutoReleased{Resource: res, Holder: s.me, Reason: ReleaseAgentFinished}
			if serr := s.bus.freeReservation(st, res, r, "agentbus", ev); serr != nil {
				warnSideEffect("announce auto-release", serr, "resource", res)
			}
		}
	})
	if serr != nil {
		warnSideEffect("unregister", serr)
	}
}

// unreadCount counts unread messages addressed to this agent (direct, team or all).
func (s *Server) unreadCount() (int, *StorageError) {
	n := 0
	var readErr *StorageError
	serr := s.bus.locked(func(st *State) {
		msgs, err := s.bus.messages()
		if err != nil {
			readErr = err
			return
		}
		cur := cursor(st, s.me, s.team)
		for _, m := range msgs {
			if m.ID > cur && isForSession(st, m, s.me, s.team, s.info.Task, true) {
				n++
			}
		}
	})
	if serr != nil {
		return 0, serr
	}
	return n, readErr
}

// listAgents (MCP list_agents) shows running and configured-but-inactive agents.
func (s *Server) listAgents() (string, *ListAgentsError) {
	var sb strings.Builder
	err := transact(s.bus, ListAgentsStorage, func(st *State) *ListAgentsError {
		s.touch(st)
		names := make([]string, 0, len(st.Agents))
		for n := range st.Agents {
			names = append(names, n)
		}
		sort.Strings(names)
		fmt.Fprintf(&sb, "You: %s (task %s, repo %s, branch %s)\n\nActive agents:\n",
			s.me, s.info.Task, s.info.Repo, s.info.Branch)
		for _, n := range names {
			p := st.Agents[n]
			self := ""
			if n == s.me {
				self = " [you]"
			}
			status := p.Status
			if status == "" {
				status = "(no status)"
			}
			fmt.Fprintf(&sb, "- %s%s — task %s, repo %s, branch %s, worktree %s, since %s, status: %s\n",
				n, self, p.Task, p.Repo, p.Branch, p.Worktree, p.Started, status)
		}
		var idle []string
		for _, n := range s.peers {
			if _, ok := st.Agents[n]; !ok && n != "" {
				idle = append(idle, n)
			}
		}
		if len(idle) > 0 {
			fmt.Fprintf(&sb, "\nConfigured, currently inactive: %s (messages to them will wait)\n",
				strings.Join(idle, ", "))
		}
		return nil
	})
	return sb.String(), err
}

// send (MCP send_message) posts a message to an agent, "team" or "all".
func (s *Server) send(to, text string) (string, *SendMessageError) {
	return s.sendMessage(to, text, true)
}

// sendMessage sends a chat; with wake false it wakes nobody (progress, a note that needs no reaction).
func (s *Server) sendMessage(to, text string, wake bool) (string, *SendMessageError) {
	to, text = strings.TrimSpace(to), strings.TrimSpace(text)
	if to == "" || text == "" {
		return "", opErr(SendMessageMissingArgument, "%s", missing("to", "text"))
	}
	if to == s.me {
		return "", opErr(SendMessageToSelf, "do not send messages to yourself")
	}
	if to == "team" {
		if s.team == "" {
			return "", opErr(SendMessageNotInTeam, "you are not in a team — use an agent name or 'all'")
		}
		to = teamRecipient(s.team)
	}
	var out string
	err := transact(s.bus, SendMessageStorage, func(st *State) *SendMessageError {
		s.touch(st)
		recipient, team, refusal := s.delivery(st, to)
		if refusal != nil {
			return refusal
		}
		m, serr := s.bus.postIn(st, team, s.me, recipient, EventChat{Body: text, Quiet: !wake})
		if serr != nil {
			return fromStorage(SendMessageStorage, serr)
		}
		out = "Sent: " + fmtMsg(m)
		return nil
	})
	return out, err
}

// read (MCP read_messages) returns unread messages and advances the cursor; with history it
// returns the last N messages of everyone, and advances the cursor only when every unread message of the session is
// among them: a message the agent was shown is read, so the daemon does not wake it again for it (#986), and one
// left outside the window stays unread.
func (s *Server) read(history int) (string, *ReadMessagesError) {
	var sb strings.Builder
	err := transact(s.bus, ReadMessagesStorage, func(st *State) *ReadMessagesError {
		s.touch(st)
		msgs, serr := s.bus.messages()
		if serr != nil {
			return fromStorage(ReadMessagesStorage, serr)
		}
		if history > 0 {
			if history > 200 {
				history = 200
			}
			start := len(msgs) - history
			if start < 0 {
				start = 0
			}
			var shown []Message
			for _, m := range msgs[start:] {
				if !otherSession(st, m, s.me, s.team, s.info.Task) {
					shown = append(shown, m)
				}
			}
			fmt.Fprintf(&sb, "Last %d messages (all directions):\n", len(shown))
			for _, m := range shown {
				sb.WriteString(fmtMsg(m) + "\n")
			}
			if !s.unreadBefore(st, msgs[:start]) {
				advanceCursor(st, s.me, s.team)
			}
			return nil
		}
		cur := cursor(st, s.me, s.team)
		n := 0
		for _, m := range msgs {
			if m.ID > cur && isForSession(st, m, s.me, s.team, s.info.Task, true) {
				sb.WriteString(fmtMsg(m) + "\n")
				n++
			}
		}
		if n == 0 {
			sb.WriteString("No new messages.\n")
		}
		advanceCursor(st, s.me, s.team)
		return nil
	})
	return sb.String(), err
}

// unreadBefore reports whether any of msgs, the messages before a history's window, is an unread message of this
// session: such a message was not shown, so the history must not mark it read.
func (s *Server) unreadBefore(st *State, msgs []Message) bool {
	cur := cursor(st, s.me, s.team)
	for _, m := range msgs {
		if m.ID > cur && isForSession(st, m, s.me, s.team, s.info.Task, true) {
			return true
		}
	}
	return false
}

// setStatus (MCP set_status) sets the free-form stage text shown to others.
func (s *Server) setStatus(status string) (string, *SetStatusError) {
	status = strings.TrimSpace(status)
	err := transact(s.bus, SetStatusStorage, func(st *State) *SetStatusError {
		s.touch(st)
		st.Agents[s.me].Status = status
		return nil
	})
	if err != nil {
		return "", err
	}
	return "Status set.", nil
}

// reserve (MCP reserve) takes a shared resource; with wait it polls until the resource is free, or until its holder,
// a member of the caller's team, is out (memberIsOut): that holder will not release it, and it is never taken from
// it. "TAKEN" is a result, not an error: the agent decides what to do.
func (s *Server) reserve(res, note string, wait int) (string, *ReserveError) {
	res = strings.TrimSpace(res)
	if res == "" {
		return "", opErr(ReserveMissingResource, "%s", missing("resource"))
	}
	if wait < 0 {
		wait = 0
	}
	if wait > maxWaitSeconds {
		wait = maxWaitSeconds
	}
	deadline := time.Now().Add(time.Duration(wait) * time.Second)
	for {
		var msg string
		granted := false
		var holder string
		var holderState MemberState
		holderOut := false
		final := false
		err := transact(s.bus, ReserveStorage, func(st *State) *ReserveError {
			s.touch(st)
			r, held := st.Reservations[res]
			switch {
			case !held:
				st.Reservations[res] = &Reservation{Resource: res, Agent: s.me, Task: s.info.Task, Note: note, Since: Now(), PID: os.Getpid()}
				if _, serr := s.bus.post(st, s.me, "all", EventReserved{Resource: res, Note: note}); serr != nil {
					return fromStorage(ReserveStorage, serr)
				}
				granted, msg = true, "OK: reserved "+res+". Release it right after you are done."
			case r.Agent == s.me && r.Task == s.info.Task:
				r.Note = note
				granted, msg = true, "OK: "+res+" is already yours."
			default:
				msg = fmt.Sprintf("TAKEN: %s holds %s since %s (task %s)", r.Agent, res, r.Since, r.Task)
				if r.Note != "" {
					msg += ", purpose: " + r.Note
				}
				holder = r.Agent
				if holderState, holderOut = s.outMember(st, holder); holderOut && wait > 0 {
					msg += fmt.Sprintf(". Its task is %s, so it will not release it: do not wait for it, "+
						"or tell your coordinator that you need it.", holderState)
					final = true
					r.addWaiter(s.me, s.info.Task)
					return nil
				}
				holderOut = false
				msg += ". You can message that agent or retry with wait_seconds."
				if !time.Now().Before(deadline) {
					final = true
					r.addWaiter(s.me, s.info.Task)
				}
			}
			return nil
		})
		if err != nil {
			return "", err
		}
		if holderOut {
			logInfo(LogWaitEndedMemberOut, "agent", s.me, "team", s.team, "from", holder, "state", string(holderState))
		}
		if granted || final {
			return msg, nil
		}
		time.Sleep(pollInterval)
	}
}

// release (MCP release) frees a resource held by the caller.
func (s *Server) release(res string) (string, *ReleaseError) {
	res = strings.TrimSpace(res)
	var msg string
	err := transact(s.bus, ReleaseStorage, func(st *State) *ReleaseError {
		s.touch(st)
		r, held := st.Reservations[res]
		switch {
		case !held:
			msg = res + " was not reserved."
		case r.Agent != s.me || r.Task != s.info.Task:
			return opErr(ReleaseNotHolder, "%s belongs to %s — you cannot release it", res, r.Agent)
		default:
			if serr := s.bus.freeReservation(st, res, r, s.me, EventReleased{Resource: res}); serr != nil {
				return fromStorage(ReleaseStorage, serr)
			}
			msg = "OK: released " + res + "."
		}
		return nil
	})
	if err != nil {
		return "", err
	}
	return msg, nil
}

// fmtReservations renders the reservation table.
func fmtReservations(st *State) string {
	if len(st.Reservations) == 0 {
		return "No reservations.\n"
	}
	keys := make([]string, 0, len(st.Reservations))
	for k := range st.Reservations {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	var sb strings.Builder
	for _, k := range keys {
		r := st.Reservations[k]
		fmt.Fprintf(&sb, "- %s: %s (task %s) since %s", k, r.Agent, r.Task, r.Since)
		if r.Note != "" {
			sb.WriteString(", purpose: " + r.Note)
		}
		sb.WriteString("\n")
	}
	return sb.String()
}

// listReservations (MCP list_reservations).
func (s *Server) listReservations() (string, *ListReservationsError) {
	var out string
	err := transact(s.bus, ListReservationsStorage, func(st *State) *ListReservationsError {
		s.touch(st)
		out = fmtReservations(st)
		return nil
	})
	return out, err
}

// toolArgs gives typed access to the arguments of one tools/call request. The arguments are validated
// against the tool's JSON schema first (validateArgs), so the accessors cannot meet a wrong type.
type toolArgs map[string]any

// str returns a string argument ("" when absent).
func (a toolArgs) str(k string) string {
	v, _ := a[k].(string) // validated: absent or a string
	return v
}

// strings returns an optional validated array of capability strings.
func (a toolArgs) strings(k string) []string {
	switch values := a[k].(type) {
	case []string:
		return append([]string(nil), values...)
	case []any:
		out := make([]string, len(values))
		for i, value := range values {
			out[i], _ = value.(string)
		} // validateArgs checked every element.
		return out
	}
	return nil
}

// num returns a numeric argument (0 when absent). Numbers may arrive as JSON numbers or numeric strings.
func (a toolArgs) num(k string) int {
	switch v := a[k].(type) {
	case float64:
		return int(v)
	case string:
		n, _ := strconv.Atoi(v) // validated: a numeric string
		return n
	}
	return 0
}

// flag returns a boolean argument (false when absent). Booleans may arrive as JSON booleans or "true"/"false".
func (a toolArgs) flag(k string) bool {
	switch v := a[k].(type) {
	case bool:
		return v
	case string:
		return v == "true"
	}
	return false
}

// toolSchemas maps every tool name to its declared argument types (from the MCP tool definitions).
func toolSchemas() map[string]map[string]string {
	defs := append(append(append(toolDefs(), invToolDefs(RoleAgent)...), teamToolDefs(true)...), collabToolDefs(true, TierNormal)...)
	defs = append(defs, consultToolDefs(true)...)
	out := map[string]map[string]string{}
	for _, d := range defs {
		props := map[string]string{}
		if schema, ok := d["inputSchema"].(map[string]any); ok {
			if ps, ok := schema["properties"].(map[string]any); ok {
				for name, p := range ps {
					if pm, ok := p.(map[string]any); ok {
						if t, ok := pm["type"].(string); ok {
							props[name] = t
						}
					}
				}
			}
		}
		out[d["name"].(string)] = props
	}
	return out
}

// validateArgs checks the arguments of tool name against its declared types.
func validateArgs(name string, a map[string]any) *ToolCallError {
	props, known := toolSchemas()[name]
	if !known {
		return opErr(ToolCallUnknownTool, "unknown tool %q", name)
	}
	for k, v := range a {
		want, declared := props[k]
		if !declared {
			continue // tolerate extra arguments some clients add
		}
		switch want {
		case "string":
			if _, ok := v.(string); !ok {
				return opErr(ToolCallInvalidArgument, "%s: argument %q must be a string, got %T", name, k, v)
			}
		case "number", "integer":
			switch n := v.(type) {
			case float64:
				if n != float64(int(n)) {
					return opErr(ToolCallInvalidArgument, "%s: argument %q must be a whole number, got %v", name, k, n)
				}
			case string:
				if _, err := strconv.Atoi(n); err != nil {
					return opErr(ToolCallInvalidArgument, "%s: argument %q must be a number, got %q", name, k, n)
				}
			default:
				return opErr(ToolCallInvalidArgument, "%s: argument %q must be a number, got %T", name, k, v)
			}
		case "array":
			switch values := v.(type) {
			case []string:
			case []any:
				for _, value := range values {
					if _, ok := value.(string); !ok {
						return opErr(ToolCallInvalidArgument, "%s: argument %q must contain strings", name, k)
					}
				}
			default:
				return opErr(ToolCallInvalidArgument, "%s: argument %q must be an array of strings", name, k)
			}
		case "boolean":
			switch b := v.(type) {
			case bool:
			case string:
				if b != "true" && b != "false" {
					return opErr(ToolCallInvalidArgument, "%s: argument %q must be true or false, got %q", name, k, b)
				}
			default:
				return opErr(ToolCallInvalidArgument, "%s: argument %q must be a boolean, got %T", name, k, v)
			}
		}
	}
	return nil
}

// call dispatches an MCP tools/call request to its handler and logs the outcome. The error is the tool's own
// typed error (e.g. *QuizStartError) or a *ToolCallError for an unknown tool or a mistyped argument.
func (s *Server) call(name string, raw map[string]any) (string, error) {
	if why, blocked := remoteUnavailable[name]; blocked && s.remote != "" {
		return "", fmt.Errorf("%s is not available to a remote member: %s", name, why)
	}
	start := time.Now()
	out, err := s.callTool(name, raw)
	if err == nil {
		out += s.longRunNote()
	}
	attrs := []any{"tool", name, "duration_ms", time.Since(start).Milliseconds()}
	if err != nil {
		class, cause := classOf(err)
		logWarn(LogToolCallFailed, append(attrs, "error", err.Error(), "class", class, "cause", cause)...)
	} else {
		logInfo(LogToolCall, attrs...)
	}
	return out, err
}

// longRunNote asks the agent to end a run its normalizer marked long ("" otherwise).
func (s *Server) longRunNote() string {
	if s.taskDir == "" {
		return ""
	}
	b, err := readTaskFile(s.taskDir, "long-run")
	if err != nil {
		if !errors.Is(err, os.ErrNotExist) {
			// A missing advisory mark is normal; an unsafe or unreadable one is reported without exposing it.
			warnSideEffect("read long-run mark", fromStorage(LongRunNoteStorage, err))
		}
		return ""
	}
	return fmt.Sprintf("\n\n[This run is long — %s steps. Finish the step you are on, note where you are (board_progress, "+
		"set_status), and end this run: as a team member, with STATUS: SLEEPING. Your next run starts a fresh session "+
		"with your report, and every step of it costs far fewer tokens.]", strings.TrimSpace(string(b)))
}

// callTool runs the handler of one MCP tool.
func (s *Server) callTool(name string, raw map[string]any) (string, error) {
	if s.investigations == investigationsOff {
		switch name {
		case "request_investigation", "investigation_status", "record_decision":
			return toolResult("", opErr(RequestInvestigationNotAllowed, "%s", investigationNotAllowedMessage))
		}
	}
	if err := validateArgs(name, raw); err != nil {
		return toolResult("", err)
	}
	a := toolArgs(raw)
	switch name {
	case "list_agents":
		return toolResult(s.listAgents())
	case "send_message":
		_, given := a["wake"] // absent: the message wakes its sleeping readers
		return toolResult(s.sendMessage(a.str("to"), a.str("text"), !given || a.flag("wake")))
	case "read_messages":
		return toolResult(s.read(a.num("history")))
	case "read_message":
		return toolResult(s.readMessage(a.num("id")))
	case "set_status":
		return toolResult(s.setStatus(a.str("status")))
	case "reserve":
		return toolResult(s.reserve(a.str("resource"), a.str("note"), a.num("wait_seconds")))
	case "release":
		return toolResult(s.release(a.str("resource")))
	case "list_reservations":
		return toolResult(s.listReservations())
	case "request_investigation":
		return toolResult(s.requestInvestigationKind(a.str("question"), a.str("context"), a.flag("wait_if_full"), a.str("kind"), a.str("item")))
	case "record_decision":
		return toolResult(s.recordDecision(a.num("investigation_id"), a.str("decision"), a.str("justification")))
	case "investigation_status":
		return toolResult(s.investigationStatus())
	case "wait_for_message":
		return toolResult(s.waitForMessage(a.str("from"), a.num("timeout_seconds"), a.flag("include_broadcast")))
	case "finding_add":
		return toolResult(s.findingAdd(a.str("kind"), a.strings("paths"), a.str("text")))
	case "finding_resolve":
		return toolResult(s.findingResolve(a.str("id"), a.str("reason")))
	case "notebook_read":
		return toolResult(s.notebookRead(a.str("section"), a.num("last"), a.str("search")))
	case "notebook_append":
		return toolResult(s.notebookAppend(a.str("text"), a.str("tag")))
	case "notebook_write_section":
		return toolResult(s.notebookWriteSection(a.str("name"), a.str("text")))
	case "team_status":
		return toolResult(s.teamStatus())
	case "checkpoint":
		return toolResult(s.checkpoint(a.str("summary"), a.str("next_steps")))
	case "claim_lead":
		return toolResult(s.claimLead())
	case "handover_lead":
		return toolResult(s.handoverLead(a.str("to")))
	case "quiz_start":
		return toolResult(s.quizStart(a.str("question")))
	case "quiz_answer":
		return toolResult(s.quizAnswer(a.str("answer")))
	case "quiz_results":
		return toolResult(s.quizResults(a.flag("wait")))
	case "team_exclude":
		return toolResult(s.teamExclude(a.str("agent"), a.str("reason")))
	case "board_add":
		return toolResult(s.boardAddFor(a.str("title"), a.str("details"), a.str("level"), a.str("for")))
	case "consult_start":
		return toolResult(s.consultStart(a.str("text"), a.num("minutes")))
	case "consult_reply":
		return toolResult(s.consultReply(a.str("id"), a.str("text")))
	case "consult_results":
		return toolResult(s.consultResults(a.str("id"), a.flag("wait")))
	case "board_list":
		return toolResult(s.boardList())
	case "board_claim":
		return toolResult(s.boardClaim(a.str("id")))
	case "board_done":
		return toolResult(s.boardDoneWith(a.str("id"), a.str("result"), a.str("gate_exception")))
	case "board_release":
		return toolResult(s.boardRelease(a.str("id"), a.str("note")))
	case "board_progress":
		return toolResult(s.boardProgress(a.str("id"), a.str("note")))
	case "delegate":
		return toolResult(s.delegateFields(DelegateFields{Goal: a.str("goal"), Workdir: a.str("workdir"), Steps: a.str("steps"),
			Returns: a.str("returns"), Terms: a.str("terms"), Requires: a.strings("requires"),
			AnswersTo: a.str("answers_to"), Answers: a.str("answers"), Step: a.str("for"), Files: a.str("files"),
			Check: a.str("check"), Doing: a.str("do")}))
	case "delegation_feedback":
		return toolResult(s.delegationFeedback(a.str("id"), a.str("verdict"), a.str("note")))
	case "delegation_status":
		return toolResult(s.delegationStatus())
	}
	return toolResult("", opErr(ToolCallUnknownTool, "unknown tool %q", name)) // unreachable: validateArgs knows every tool
}

// toolDefs returns the base MCP tools available to every agent.
func toolDefs() []map[string]any {
	obj := func(props map[string]any, req ...string) map[string]any {
		m := map[string]any{"type": "object", "properties": props}
		if len(req) > 0 {
			m["required"] = req
		}
		return m
	}
	str := func(d string) map[string]any { return map[string]any{"type": "string", "description": d} }
	num := func(d string) map[string]any { return map[string]any{"type": "integer", "description": d} }
	tool := func(name, desc string, schema map[string]any) map[string]any {
		return map[string]any{"name": name, "description": desc, "inputSchema": schema}
	}
	return []map[string]any{
		tool("list_agents", "Show active teammates (task, repo, branch, worktree, status) and configured but inactive agents.",
			obj(map[string]any{})),
		tool("send_message", "Send a message to another agent (by name) or to everyone ('all'). Use it to share findings and coordinate work.",
			obj(map[string]any{"to": str("Agent name or 'all'"), "text": str("Message text — concise and specific"),
				"wake": map[string]any{"type": "boolean", "description": "Whether it wakes a sleeping recipient (default: yes). " +
					"false for progress and notes that need no reaction: they are read on the recipient's next run, and a wake costs a whole run"}},
				"to", "text")),
		tool("read_messages", "Read new messages addressed to you and to 'all' (marks them read). With history=N returns the last N messages of all agents; they are marked read when every unread message of yours is among them.",
			obj(map[string]any{"history": num("Optional: how many latest messages to show (history)")})),
		tool("read_message", "Read one message whole by its number: a long message reaches its readers cut, and says its number.",
			obj(map[string]any{"id": num("The message's number (\"read_message id=N\" in the cut message)")}, "id")),
		tool("set_status", "Set a short description of what you are doing now (visible to others in list_agents).",
			obj(map[string]any{"status": str("E.g. 'building firmware, flashing the board next'")}, "status")),
		tool("reserve", "Reserve a shared resource (e.g. a debug probe, a serial port, a test host) before using it. The reservation is announced to everyone. With wait_seconds it waits for release (max 600 s).",
			obj(map[string]any{"resource": str("Resource name"), "note": str("Why you are reserving it"), "wait_seconds": num("Seconds to wait if taken (0 = do not wait)")}, "resource")),
		tool("release", "Release a resource you reserved (announced to everyone). Release it right after use.",
			obj(map[string]any{"resource": str("Resource name")}, "resource")),
		tool("list_reservations", "Show current resource reservations.", obj(map[string]any{})),
	}
}

// rpcReq is an incoming JSON-RPC 2.0 message from the MCP client (one line on stdin).
type rpcReq struct {
	ID     json.RawMessage `json:"id"`     // request ID echoed in the response; absent for notifications
	Method string          `json:"method"` // initialize | ping | tools/list | tools/call | notifications/...
	Params json.RawMessage `json:"params"` // method parameters, decoded per method
}

// rpcResult is a successful JSON-RPC 2.0 response.
type rpcResult struct {
	JSONRPC string          `json:"jsonrpc"` // always "2.0"
	ID      json.RawMessage `json:"id"`      // the ID of the request being answered
	Result  any             `json:"result"`  // method-specific result object
}

// rpcError is a JSON-RPC 2.0 error response. Only protocol-level problems use it; failed tool calls are
// returned as normal tools/call results with isError=true, so that the agent can read the message.
type rpcError struct {
	JSONRPC string          `json:"jsonrpc"` // always "2.0"
	ID      json.RawMessage `json:"id"`      // the ID of the request being answered
	Error   map[string]any  `json:"error"`   // {"code": <JSON-RPC error code>, "message": <text>}
}

// JSON-RPC 2.0 error codes used by the server.
const (
	rpcParseError     = -32700 // the line is not valid JSON
	rpcMethodNotFound = -32601 // unknown method
	rpcInvalidParams  = -32602 // the params do not match the method
)

// reply writes a JSON-RPC result. A write failure means the MCP client is gone; it is logged and serve exits
// when stdin closes.
func (s *Server) reply(id json.RawMessage, result any) {
	if err := s.out.Encode(rpcResult{JSONRPC: "2.0", ID: id, Result: result}); err != nil {
		logError(LogJSONRPCWriteFailed, "error", err.Error())
	}
}

// fail writes a JSON-RPC error.
func (s *Server) fail(id json.RawMessage, code int, msg string) {
	if len(id) == 0 {
		id = json.RawMessage("null")
	}
	logWarn(LogJSONRPCError, "code", code, "message", msg)
	if err := s.out.Encode(rpcError{JSONRPC: "2.0", ID: id, Error: map[string]any{"code": code, "message": msg}}); err != nil {
		logError(LogJSONRPCWriteFailed, "error", err.Error())
	}
}

// handle processes one JSON-RPC line (initialize, ping, tools/list, tools/call). Notifications are ignored.
// Every tool result gets an unread-messages footer so agents notice new messages.
// tools are the tool definitions this run gets: by its role, team, tier and whether it is a remote member.
func (s *Server) tools() []map[string]any {
	tools := toolDefs()
	if s.investigations != investigationsOff {
		role := s.role // absent flags preserve the legacy tier-based restriction
		if s.investigations == investigationsOn {
			role = RoleAgent
		}
		tools = append(tools, invToolDefs(role)...)
	}
	tools = append(tools, teamToolDefs(s.team != "")...)
	// An investigator sees nothing of the board or the quiz, but it may hand a mechanical step to a worker.
	if s.role != RoleInvestigator {
		tools = append(tools, collabToolDefs(s.team != "", s.tier)...)
		tools = append(tools, consultToolDefs(s.team != "")...)
	} else {
		tools = append(tools, delegationToolDefs()...)
	}
	if s.remote != "" {
		tools = withoutRemoteUnavailable(tools)
	}
	return tools
}

// instructions is the initialize text: who the run is and how to start; it names only the tools the run has (a
// run with investigations off has no request_investigation, a remote member no reserve or release).
func (s *Server) instructions() string {
	has := map[string]bool{}
	for _, t := range s.tools() {
		if name, ok := t["name"].(string); ok {
			has[name] = true
		}
	}
	text := "Agent communication bus on this host. You are " + s.me + ". At start call list_agents and read_messages."
	if has["reserve"] && has["release"] {
		text += " Reserve shared resources before use and release them right after."
	}
	if has["request_investigation"] {
		text += " A hard problem can be handed to an investigator: request_investigation."
	}
	if has["delegate"] {
		text += " A step with one result, named files and a check a machine runs can go to a worker: delegate it " +
			"(for, files, check, do) — never a decision, a design or a step whose check is reviewer; do a refused " +
			"or failed step yourself."
	}
	if has["notebook_read"] {
		text += " Persistent repository knowledge: notebook_read."
	}
	return text
}

func (s *Server) handle(line []byte) {
	var req rpcReq
	if err := json.Unmarshal(line, &req); err != nil {
		s.fail(nil, rpcParseError, "parse error: "+err.Error())
		return
	}
	if len(req.ID) == 0 || string(req.ID) == "null" {
		return // notification (e.g. notifications/initialized) — no response
	}
	switch req.Method {
	case "initialize":
		var p struct {
			ProtocolVersion string `json:"protocolVersion"` // the version the client speaks
		}
		if len(req.Params) > 0 {
			if err := json.Unmarshal(req.Params, &p); err != nil {
				s.fail(req.ID, rpcInvalidParams, "invalid initialize params: "+err.Error())
				return
			}
		}
		pv := p.ProtocolVersion
		if pv == "" {
			pv = defaultProto
		}
		s.reply(req.ID, map[string]any{
			"protocolVersion": pv,
			"capabilities":    map[string]any{"tools": map[string]any{"listChanged": false}},
			"serverInfo":      map[string]any{"name": "agentbus", "version": version},
			"instructions":    s.instructions(),
		})
	case "ping":
		s.reply(req.ID, map[string]any{})
	case "tools/list":
		s.reply(req.ID, map[string]any{"tools": s.tools()})
	case "tools/call":
		var p struct {
			Name      string         `json:"name"`      // tool name
			Arguments map[string]any `json:"arguments"` // tool arguments (validated against the tool's schema)
		}
		if err := json.Unmarshal(req.Params, &p); err != nil {
			s.fail(req.ID, rpcInvalidParams, "invalid tools/call params: "+err.Error())
			return
		}
		text, err := s.call(p.Name, p.Arguments)
		if err != nil {
			text = "ERROR: " + err.Error()
		}
		if p.Name != "read_messages" {
			n, serr := s.unreadCount()
			switch {
			case serr != nil:
				warnSideEffect("count unread messages", serr)
			case n > 0:
				text += fmt.Sprintf("\n\n📬 You have %d unread messages — call read_messages.", n)
			}
		}
		s.reply(req.ID, map[string]any{
			"content": []map[string]any{{"type": "text", "text": text}},
			"isError": err != nil,
		})
	default:
		s.fail(req.ID, rpcMethodNotFound, "method not found: "+req.Method)
	}
}

// serve: runs the MCP server on stdio for one agent run until stdin closes or a signal arrives.
// serveFlags are the flags of serve, as defineServeFlags defined them on a flag set.
type serveFlags struct {
	programs                                                       serveProgramFlags   // optional absolute executable paths supplied by the daemon
	dir, agent, task, taskDir, repo, branch, worktree, peers, role *string             // where the bus is, and who the run is
	tasksDir, team, tier, agentCmd, plan, home                     *string             // its team, its tier and its harness
	relay, member, source, workers                                 *string             // a remote member's relay to its lead, or configured workers
	investigations                                                 *investigationTools // access to investigation MCP tools
	queueMax, slots                                                *int                // the limits of the investigations
	skipWorkspaceScan                                              *bool               // opt-in flag to skip scanning tasksDir in freePoolWorkersState (full sandbox)
}

// defineServeFlags defines the flags of serve on fs.
func defineServeFlags(fs *flag.FlagSet) serveFlags {
	access := investigationsLegacy // old daemons retain investigation tools
	fs.Var(&access, "investigations", "investigation tools: off | on (default on)")
	return serveFlags{
		programs:       defineServeProgramFlags(fs),
		investigations: &access,
		dir:            fs.String("dir", defaultDir(), "state directory"),
		agent:          fs.String("agent", "", "this agent's name (required)"),
		task:           fs.String("task", "", "task ID"),
		taskDir:        fs.String("task-dir", "", "the task's directory: a long-run mark there asks the agent to end its run"),
		repo:           fs.String("repo", "", "repository name"),
		branch:         fs.String("branch", "", "agent's branch"),
		worktree:       fs.String("worktree", "", "path to the agent's worktree"),
		peers:          fs.String("peers", "", "configured agents, comma-separated"),
		role:           fs.String("role", "worker", "worker | investigator"),
		queueMax:       fs.Int("queue-max", 3, "investigation queue limit"),
		slots:          fs.Int("inv-slots", 1, "number of investigators"),
		tasksDir:       fs.String("tasks-dir", "", "tasks directory (for investigation files)"),
		team:           fs.String("team", "", "team ID (team mode)"),
		tier:           fs.String("tier", "normal", "normal | worker"),
		agentCmd:       fs.String("agent-cmd", "", "path to the agent script (worker requests)"),
		plan: fs.String("plan", "", "path to the requester's plan file: a run whose role keeps a plan, whose "+
			"delegate requests must name a step"),
		home:              fs.String("home", agentsHome(), "AGENTS_HOME"),
		relay:             fs.String("relay", "", "a remote team member: the lead's URL — every MCP message goes to the lead"),
		member:            fs.String("member", "", "with --relay: the member's name in its team, <agent>@<node>"),
		source:            fs.String("source", "", "with --relay: an optional local source IP (isolated installations, as node-request)"),
		workers:           fs.String("workers", "", "configured pool workers, comma-separated"),
		skipWorkspaceScan: fs.Bool("skip-workspace-scan", false, "skip scanning tasksDir for request-workspace-*.json during delegate (full Landlock sandbox)"),
	}
}

// server is the MCP server of the run the flags describe, with its role and tier already parsed, writing to out.
func (f serveFlags) server(r Role, tr Tier, out *json.Encoder) *Server {
	s := &Server{
		investigations: *f.investigations,
		taskDir:        *f.taskDir,
		bus:            &Bus{dir: *f.dir, programs: servePrograms{agent: *f.programs.agent, git: *f.programs.git, setsid: *f.programs.setsid, home: *f.home}}, me: *f.agent, out: out,
		info:  Presence{Agent: *f.agent, Task: *f.task, Repo: *f.repo, Branch: *f.branch, Worktree: *f.worktree},
		peers: strings.Split(*f.peers, ","),
		role:  r, queueMax: *f.queueMax, tasksDir: *f.tasksDir, team: *f.team,
		tier: tr, agentCmd: *f.agentCmd, home: *f.home, plan: *f.plan,
		skipWorkspaceScan: *f.skipWorkspaceScan,
	}
	if s.bus.programs.agent != "" {
		s.agentCmd = s.bus.programs.agent
	}
	if s.tasksDir == "" {
		s.tasksDir = filepath.Join(filepath.Dir(*f.dir), "tasks")
	}
	if *f.workers != "" {
		for _, w := range strings.Split(*f.workers, ",") {
			if w = strings.TrimSpace(w); w != "" {
				s.workers = append(s.workers, w)
			}
		}
	}
	return s
}

func cmdServe(args []string) {
	fs := newFlagSet("serve")
	f := defineServeFlags(fs)
	parseFlags(fs, args)
	exitOn(f.programs.validate().asError())
	if *f.relay != "" { // a remote member's MCP server: a relay to the lead, nothing local
		setupLogging(*f.home, "serve-relay", "member", *f.member)
		u, perr := url.Parse(*f.relay)
		if *f.member == "" || perr != nil || u.Scheme != "http" || u.Hostname() == "" || u.User != nil || (u.Path != "" && u.Path != "/") {
			exitOn(opErr(NodeClientInvalidArgument, "--relay needs a plain HTTP lead URL and --member <agent>@<node>").asError())
		}
		if *f.source != "" && net.ParseIP(*f.source) == nil {
			exitOn(opErr(NodeClientInvalidArgument, "--source must be a local IP literal").asError())
		}
		exitOn(relayMCP(nodeRequestConfig{url: strings.TrimSuffix(*f.relay, "/"), source: *f.source}, *f.member, os.Stdin, os.Stdout).asError())
		return
	}
	if *f.agent == "" {
		exitOn(opErr(CmdServeMissingAgent, "--agent is required").asError())
	}
	r, verr := parseEnum[Role](*f.role, "role")
	exitOn(fromValue(CmdServeInvalidRole, verr).asError())
	tr, verr := parseEnum[Tier](*f.tier, "tier")
	exitOn(fromValue(CmdServeInvalidTier, verr).asError())
	setupLogging(*f.home, "serve", "agent", *f.agent, "task", *f.task, "team", *f.team)
	out := json.NewEncoder(os.Stdout)
	out.SetEscapeHTML(false)
	s := f.server(r, tr, out)
	invSlots = *f.slots
	exitOn(fromStorage(CmdServeStorage, s.register()).asError())
	logInfo(LogServerStarted, "role", r, "tier", tr, "version", version)
	sig := make(chan os.Signal, 1)
	signal.Notify(sig, syscall.SIGTERM, syscall.SIGINT, syscall.SIGHUP)
	go func() {
		got := <-sig
		logInfo(LogServerStopping, "signal", got.String())
		s.unregister()
		os.Exit(0)
	}()

	in := bufio.NewReader(os.Stdin)
	for {
		line, err := in.ReadBytes('\n')
		if len(bytes.TrimSpace(line)) > 0 {
			s.handle(line)
		}
		if errors.Is(err, io.EOF) {
			logInfo(LogServerStopping, "reason", "stdin closed")
			break
		}
		if err != nil {
			e := &CmdServeError{Cause: CmdServeClientRead, Message: "cannot read from the MCP client: " + err.Error(),
				Err: errors.Join(ErrStorage, err)}
			logError(LogClientReadFailed, "error", e.Error(), "cause", e.CauseName())
			break
		}
	}
	s.unregister()
}

// ---------------------------------------------------------------- human-facing CLI

// agentsHome is $AGENTS_HOME or ~/agents. Without either there is no sensible default, so the process exits.
func agentsHome() string {
	if d := os.Getenv("AGENTS_HOME"); d != "" {
		return d
	}
	h, err := os.UserHomeDir()
	if err != nil {
		exitOn(&CliError{Cause: CliNoHome, Message: "neither AGENTS_HOME nor a home directory is set: " + err.Error(),
			Err: errors.Join(ErrInvalidArgument, err)})
	}
	return filepath.Join(h, "agents")
}

// defaultDir is $AGENTBUS_DIR or <AGENTS_HOME>/bus.
func defaultDir() string {
	if d := os.Getenv("AGENTBUS_DIR"); d != "" {
		return d
	}
	return filepath.Join(agentsHome(), "bus")
}

// newFlagSet creates the flag set of a subcommand; parse errors are reported by parseFlags.
func newFlagSet(name string) *flag.FlagSet { return flag.NewFlagSet(name, flag.ContinueOnError) }

// parseFlags parses subcommand flags and exits on a parse error (status 2) or after -h (status 0).
func parseFlags(fs *flag.FlagSet, args []string) {
	err := fs.Parse(args)
	if errors.Is(err, flag.ErrHelp) {
		os.Exit(0)
	}
	if err != nil {
		exitOn(&CliError{Cause: CliInvalidFlags, Message: fs.Name() + ": " + err.Error(), Err: errors.Join(ErrInvalidArgument, err)})
	}
}

// fieldFlags collects repeated --field key=value flags.
type fieldFlags map[string]string

// String implements flag.Value.
func (f fieldFlags) String() string { return fmt.Sprint(map[string]string(f)) }

// Set implements flag.Value (which requires the plain error type); it returns a *ValueError.
func (f fieldFlags) Set(v string) error {
	k, val, ok := strings.Cut(v, "=")
	if !ok || k == "" {
		return valueErr("--field must be key=value, got %q", v).asError()
	}
	f[k] = val
	return nil
}

// send: posts a message as a human (chat) or, with --notice, an event of the `agent` script. --task or --team names the
// open team of the agent it is for, since the daemon is in no team.
func cmdSend(args []string) {
	fs := newFlagSet("send")
	dir := fs.String("dir", defaultDir(), "state directory")
	from := fs.String("from", os.Getenv("USER"), "sender")
	to := fs.String("to", "all", "recipient (agent, task, all or team:<id>)")
	task := fs.String("task", "", "a task of the recipient: the open team it is in is the one written to")
	team := fs.String("team", "", "the open team of the recipient the message is written to")
	forTask := fs.String("for-task", "", "the task whose session alone reads the message (a solo task too)")
	notice := fs.String("notice", "", "script event kind (see ScriptNotice); empty = chat message")
	fields := fieldFlags{}
	fs.Var(fields, "field", "key=value detail of a script event (repeatable)")
	parseFlags(fs, args)
	text := strings.TrimSpace(strings.Join(fs.Args(), " "))
	if text == "" {
		exitOn(opErr(CmdSendMissingText, "%s", missing("message text")).asError())
	}
	var ev busEvent = EventChat{Body: text}
	if *notice != "" {
		n, verr := parseEnum[ScriptNotice](*notice, "script notice")
		exitOn(fromValue(CmdSendInvalidNotice, verr).asError())
		ev = EventScript{Notice: n, Fields: fields, Body: text}
	}
	b := &Bus{dir: *dir}
	var out cliWriter
	exitOn(transact(b, CmdSendStorage, func(st *State) *CmdSendError {
		m, refusal := postSend(b, st, sendRequest{from: *from, to: *to, task: strings.TrimSpace(*task),
			team: strings.TrimSpace(*team), forTask: strings.TrimSpace(*forTask)}, ev)
		if refusal != nil {
			return refusal
		}
		out.println(fmtMsg(m))
		return fromStorage(CmdSendStorage, out.err)
	}).asError())
}

// sendRequest is what `agentbus send` is asked to write to: the sender, the recipient and what names its session.
type sendRequest struct {
	from    string // the sender
	to      string // the recipient: an agent, all or team:<id>
	task    string // --task: a task of the recipient in an open team ("" = none)
	team    string // --team: an open team of the recipient ("" = none)
	forTask string // --for-task: the task whose session alone reads the message ("" = none)
}

// postSend posts what `agentbus send` writes, bound as its request says, or says why it is refused.
func postSend(b *Bus, st *State, req sendRequest, ev busEvent) (Message, *CmdSendError) {
	var bind binding
	recipient := req.to
	if req.forTask != "" {
		bound, refusal := bindForTask(st, req)
		if refusal != nil {
			return Message{}, refusal
		}
		bind = bound
	} else {
		to, team, refusal := bindSend(st, req.from, req.to, req.task, req.team)
		if refusal != nil {
			return Message{}, refusal
		}
		recipient, bind = to, binding{team: team}
	}
	m, serr := b.postTo(st, bind, req.from, recipient, ev)
	if serr != nil {
		return Message{}, fromStorage(CmdSendStorage, serr)
	}
	return m, nil
}

// log: prints the last N messages.
func cmdLog(args []string) {
	fs := newFlagSet("log")
	dir := fs.String("dir", defaultDir(), "state directory")
	n := fs.Int("n", 30, "how many latest messages")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	msgs, serr := b.messages()
	exitOn(fromStorage(CmdLogStorage, serr).asError())
	start := len(msgs) - *n
	if start < 0 {
		start = 0
	}
	var out cliWriter
	for _, m := range msgs[start:] {
		out.println(fmtMsg(m))
	}
	exitOn(fromStorage(CmdLogStorage, out.err).asError())
}

// status: prints active agents and reservations.
func cmdStatus(args []string) {
	fs := newFlagSet("status")
	dir := fs.String("dir", defaultDir(), "state directory")
	parseFlags(fs, args)
	b := &Bus{dir: *dir}
	var out cliWriter
	exitOn(transact(b, CmdStatusStorage, func(st *State) *CmdStatusError {
		out.println("Active agents:")
		if len(st.Agents) == 0 {
			out.println("  (none)")
		}
		names := make([]string, 0, len(st.Agents))
		for n := range st.Agents {
			names = append(names, n)
		}
		sort.Strings(names)
		for _, n := range names {
			p := st.Agents[n]
			out.printf("  %s — %s (%s) pid %d, status: %s\n", n, p.Task, p.Branch, p.PID, p.Status)
		}
		out.println("Reservations:")
		out.printf("%s", fmtReservations(st))
		return fromStorage(CmdStatusStorage, out.err)
	}).asError())
}

// release: forcibly releases a resource (human override).
func cmdRelease(args []string) {
	fs := newFlagSet("release")
	dir := fs.String("dir", defaultDir(), "state directory")
	parseFlags(fs, args)
	if fs.NArg() != 1 {
		exitOn(opErr(CmdReleaseUsage, "usage: agentbus release [--dir D] <resource>").asError())
	}
	res := fs.Arg(0)
	b := &Bus{dir: *dir}
	var out cliWriter
	exitOn(transact(b, CmdReleaseStorage, func(st *State) *CmdReleaseError {
		r, ok := st.Reservations[res]
		if !ok {
			out.println(res + " is not reserved")
			return fromStorage(CmdReleaseStorage, out.err)
		}
		if serr := b.freeReservation(st, res, r, os.Getenv("USER"), EventForcedRelease{Resource: res, Holder: r.Agent}); serr != nil {
			return fromStorage(CmdReleaseStorage, serr)
		}
		out.println("released " + res)
		return fromStorage(CmdReleaseStorage, out.err)
	}).asError())
}

// cliWriter writes the output of a CLI subcommand to stdout and remembers the first write error, which the
// subcommand turns into its storage cause (the `agent` script parses this output).
type cliWriter struct {
	err *StorageError // the first failed write (nil = all writes succeeded)
}

// printf writes formatted output (nothing after a failed write).
func (w *cliWriter) printf(format string, args ...any) {
	if w.err != nil {
		return
	}
	if _, err := fmt.Fprintf(os.Stdout, format, args...); err != nil {
		w.err = storageErr(err, "cannot write to stdout")
	}
}

// println writes a line.
func (w *cliWriter) println(line string) { w.printf("%s\n", line) }

// exitOn logs the error, prints it for the human and exits with the exit code of its class (see
// ErrorClass.ExitCode). Callers pass typed errors through asError, so a nil pointer never arrives here as a
// non-nil error.
func exitOn(err error) {
	if err == nil {
		return
	}
	class, cause := classOf(err)
	logError(LogCommandFailed, "error", err.Error(), "class", class, "cause", cause)
	fmt.Fprintln(os.Stderr, "agentbus:", err)
	code := 1
	var c classified
	if errors.As(err, &c) {
		code = c.Class().ExitCode()
	}
	os.Exit(code)
}

// main dispatches the subcommand.
func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, `agentbus `+version+`
  agentbus serve   --agent NAME [--dir D --task --repo --branch --worktree --peers a,b]   (MCP server, stdio)
  agentbus send    [--dir D] [--from me] [--to all|agent|task] [--task T] [--team ID] TEXT
  agentbus log     [--dir D] [-n 30]
  agentbus status  [--dir D]
  agentbus release [--dir D] RESOURCE    (forced release)
  agentbus inv-list [--dir D] [--all]
  agentbus inv-next|inv-set|inv-get|inv-pending|inv-add   (used by the agent script)
  agentbus normalize --type claude|codex|gemini|opencode   (stdin: CLI stream, stdout: activity JSONL)
  agentbus team-list [--all] | notes --repo R [--section S] [-n 30] [--search Q]
  agentbus team-create|team-set|team-add|team-replace|team-trade|team-done|team-get|team-waiting   (used by the agent script)
  agentbus round-size --repo DIR --base REF [--exclude PATTERNS] [--json]   size of a round's change
  agentbus node-request --url URL [--path PATH] [--get|--validate]   node HTTP transport
  agentbus node-checkout --repo NAME --base REF [--sha SHA] --repo-path NAME=PATH   resolve a node job base
  agentbus lead    --listen TAILSCALE:PORT --node NAME [--dir D] [--allow DEVICE]... [--ttl 90s]   the lead's HTTP listener (agent lead)
  agentbus lead-answer [--dir D] --node N --task T --file F   queue an answer from stdin
  agentbus lead-kick   [--dir D] --node N --task T            queue a kick request
  agentbus helper-list [--all] | helper-next|helper-set|helper-rate|helper-get|helper-dump|board-dump   (used by the agent script)
  agentbus checkpoint-get|cancel-pending|board-release-agent   (used by the agent script)`)
		os.Exit(2)
	}
	if os.Args[1] != "serve" { // serve configures logging after parsing its flags (agent, task, team)
		setupLogging(agentsHome(), os.Args[1])
	}
	switch os.Args[1] {
	case "serve":
		cmdServe(os.Args[2:])
	case "send":
		cmdSend(os.Args[2:])
	case "log":
		cmdLog(os.Args[2:])
	case "status":
		cmdStatus(os.Args[2:])
	case "release":
		cmdRelease(os.Args[2:])
	case "inv-next":
		cmdInvNext(os.Args[2:])
	case "inv-set":
		cmdInvSet(os.Args[2:])
	case "inv-get":
		cmdInvGet(os.Args[2:])
	case "inv-pending":
		cmdInvPending(os.Args[2:])
	case "inv-list":
		cmdInvList(os.Args[2:])
	case "inv-add":
		cmdInvAdd(os.Args[2:])
	case "cancel-pending":
		cmdCancelPending(os.Args[2:])
	case "checkpoint-get":
		cmdCheckpointGet(os.Args[2:])
	case "board-release-agent":
		cmdBoardReleaseAgent(os.Args[2:])
	case "normalize":
		cmdNormalize(os.Args[2:])
	case "team-create":
		cmdTeamCreate(os.Args[2:])
	case "team-set":
		cmdTeamSet(os.Args[2:])
	case "team-add":
		cmdTeamAdd(os.Args[2:])
	case "team-trade":
		cmdTeamTrade(os.Args[2:])
	case "team-replace":
		cmdTeamReplace(os.Args[2:])
	case "team-done":
		cmdTeamDone(os.Args[2:])
	case "team-get":
		cmdTeamGet(os.Args[2:])
	case "round-size":
		cmdRoundSize(os.Args[2:])
	case "lead":
		cmdLead(os.Args[2:])
	case "lead-cancel":
		cmdLeadCancel(os.Args[2:])
	case "lead-answer":
		cmdLeadAnswer(os.Args[2:])
	case "lead-kick":
		cmdLeadKick(os.Args[2:])
	case "node-checkout":
		cmdNodeCheckout(os.Args[2:])
	case "node-request":
		cmdNodeRequest(os.Args[2:])
	case "team-waiting":
		cmdTeamWaiting(os.Args[2:])
	case "lead-member":
		cmdLeadMember(os.Args[2:])
	case "node-doorbell":
		cmdNodeDoorbell(os.Args[2:])
	case "team-list":
		cmdTeamList(os.Args[2:])
	case "findings":
		cmdFindings(os.Args[2:])
	case "notes":
		cmdNotes(os.Args[2:])
	case "helper-remote-list":
		cmdHelperRemoteList(os.Args[2:])
	case "helper-remote-prepare":
		cmdHelperRemotePrepare(os.Args[2:])
	case "helper-remote-finish":
		cmdHelperRemoteFinish(os.Args[2:])
	case "helper-next":
		cmdHelperNext(os.Args[2:])
	case "helper-owned":
		cmdHelperOwned(os.Args[2:])
	case "helper-set":
		cmdHelperSet(os.Args[2:])
	case "helper-rate":
		cmdHelperRate(os.Args[2:])
	case "helper-get":
		cmdHelperGet(os.Args[2:])
	case "helper-dump":
		cmdHelperDump(os.Args[2:])
	case "helper-list":
		cmdHelperList(os.Args[2:])
	case "board-dump":
		cmdBoardDump(os.Args[2:])
	case "board-add":
		cmdBoardAdd(os.Args[2:])
	case "board-claim":
		cmdBoardClaim(os.Args[2:])
	case "claim-lead":
		cmdClaimLead(os.Args[2:])
	case "delegate":
		cmdDelegate(os.Args[2:])
	default:
		exitOn(opErr(CliUnknownSubcommand, "unknown subcommand %q — inside an agent run, team_status, read_messages, claim_lead, board_list, send_message, etc. are MCP tools (mcp__agentbus__<name>), not shell commands; for CLI subcommands run agentbus without arguments", os.Args[1]).asError())
	}
}
