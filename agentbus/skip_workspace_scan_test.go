package main

import (
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestServeParsesSkipWorkspaceScanFlag(t *testing.T) {
	fsDefault := newFlagSet("serve")
	flagsDefault := defineServeFlags(fsDefault)
	if err := fsDefault.Parse([]string{"--agent", "m", "--dir", "/h/bus"}); err != nil {
		t.Fatal(err)
	}
	sDefault := flagsDefault.server(RoleAgent, TierNormal, json.NewEncoder(io.Discard))
	if sDefault.skipWorkspaceScan {
		t.Fatal("skipWorkspaceScan must default to false")
	}

	fsOptIn := newFlagSet("serve")
	flagsOptIn := defineServeFlags(fsOptIn)
	if err := fsOptIn.Parse([]string{"--agent", "m", "--dir", "/h/bus", "--skip-workspace-scan"}); err != nil {
		t.Fatal(err)
	}
	sOptIn := flagsOptIn.server(RoleAgent, TierNormal, json.NewEncoder(io.Discard))
	if !sOptIn.skipWorkspaceScan {
		t.Fatal("skipWorkspaceScan must be true when --skip-workspace-scan is passed")
	}
	if sOptIn.tasksDir != "/h/tasks" {
		t.Fatalf("tasksDir must stay /h/tasks for investigations, got %q", sOptIn.tasksDir)
	}
}

func TestDelegateWithSkipWorkspaceScanIgnoresUnreadableTasksDir(t *testing.T) {
	b := newBus(t)
	createTeam(t, b, "T", map[string][3]string{"lead": {"normal", "a", "active"}, "member": {"normal", "b", "active"}})

	unreadableTasks := filepath.Join(t.TempDir(), "tasks")
	if err := os.MkdirAll(unreadableTasks, 0o750); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(unreadableTasks, 0o000); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.Chmod(unreadableTasks, 0o750); err != nil {
			t.Error(err)
		}
	})

	step := DelegateFields{
		Step:  "1.1",
		Files: "work.txt",
		Check: "exists work.txt",
		Doing: "Verify work.txt",
	}

	// Default (skipWorkspaceScan=false): unreadable tasksDir still refuses admission.
	sDefault := server(b, "member", func(s *Server) {
		s.team = "T"
		s.workers = []string{"w1"}
		s.tasksDir = unreadableTasks
		s.skipWorkspaceScan = false
	})
	failsWith(t, DelegateNoFreeWorker)(sDefault.delegateWith("Goal: check\n\nSteps:\nls\n\nReturn:\nok", "Working directory: /tmp", 0, step))

	// Opt-in (skipWorkspaceScan=true): skips tasksDir scan, succeeds when bus state has a free pool worker.
	sSkip := server(b, "member", func(s *Server) {
		s.team = "T"
		s.workers = []string{"w1"}
		s.tasksDir = unreadableTasks
		s.skipWorkspaceScan = true
	})
	out, err := sSkip.delegateWith("Goal: check\n\nSteps:\nls\n\nReturn:\nok", "Working directory: /tmp", 0, step)
	if err != nil {
		t.Fatalf("expected delegateWith to succeed with skipWorkspaceScan=true, got %v", err)
	}
	if !strings.Contains(out, "H1") {
		t.Fatalf("expected helper ID H1 in output, got %q", out)
	}

	// Bus-state admission still holds: once w1 is occupied by the queued request, a second step request is refused.
	step2 := DelegateFields{
		Step:  "1.2",
		Files: "other.txt",
		Check: "exists other.txt",
		Doing: "Verify other.txt",
	}
	failsWith(t, DelegateNoFreeWorker)(sSkip.delegateWith("Goal: second\n\nSteps:\nls\n\nReturn:\nok", "Working directory: /tmp", 0, step2))
}
