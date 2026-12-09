package main

import (
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
)

// taskFileWrite creates fixture files without hiding a failed setup operation.
func taskFileWrite(t *testing.T, path, text string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(text), 0600); err != nil {
		t.Fatal(err)
	}
}

func TestTaskFileOpenRejectsEscapingAndNonregularPaths(t *testing.T) {
	for _, kind := range []string{"file-link", "parent-link", "root-link", "traversal", "absolute", "directory", "fifo"} {
		t.Run(kind, func(t *testing.T) {
			base := t.TempDir()
			root := filepath.Join(base, "task")
			if err := os.Mkdir(root, 0700); err != nil {
				t.Fatal(err)
			}
			outside := t.TempDir()
			victim := filepath.Join(outside, "victim")
			taskFileWrite(t, victim, "secret")
			name := "entry"
			switch kind {
			case "file-link":
				taskFileLink(t, victim, filepath.Join(root, name))
			case "parent-link":
				taskFileLink(t, outside, filepath.Join(root, "nested"))
				name = "nested/victim"
			case "root-link":
				link := filepath.Join(root, "link")
				taskFileLink(t, outside, link)
				root, name = link, "victim"
			case "traversal":
				// Use a sibling whose location is certain, independent of TempDir naming.
				taskFileWrite(t, filepath.Join(filepath.Dir(root), "escape"), "secret")
				name = "../escape"
			case "absolute":
				name = victim
			case "directory":
				if err := os.Mkdir(filepath.Join(root, name), 0700); err != nil {
					t.Fatal(err)
				}
			case "fifo":
				if err := syscall.Mkfifo(filepath.Join(root, name), 0600); err != nil {
					t.Fatal(err)
				}
			}
			f, err := openTaskFile(root, name, os.O_RDONLY|syscall.O_NONBLOCK)
			if err == nil {
				if closeErr := f.Close(); closeErr != nil {
					t.Fatal(closeErr)
				}
				t.Fatalf("opened unsafe task file: %s", kind)
			}
			if !errors.Is(err, ErrStorage) {
				t.Fatalf("untyped task-file failure: %v", err)
			}
		})
	}
}

// taskFileLink installs an attacker-controlled symlink in a temporary task.
func taskFileLink(t *testing.T, target, path string) {
	t.Helper()
	if err := os.Symlink(target, path); err != nil {
		t.Fatal(err)
	}
}

func TestTaskFileInvestigationRejectsSymlinkComponents(t *testing.T) {
	for _, component := range []string{"file", "investigations", "task"} {
		t.Run(component, func(t *testing.T) {
			captureLogs(t)
			b := newBus(t)
			s := server(b, "requester")
			outside := t.TempDir()
			victim := filepath.Join(outside, "inv-1.md")
			taskFileWrite(t, victim, "untouched\n")
			task := filepath.Join(s.tasksDir, s.info.Task)
			if err := os.MkdirAll(filepath.Dir(task), 0700); err != nil {
				t.Fatal(err)
			}
			switch component {
			case "task":
				taskFileLink(t, outside, task)
				if err := os.Mkdir(filepath.Join(outside, "investigations"), 0700); err != nil {
					t.Fatal(err)
				}
				victim = filepath.Join(outside, "investigations", "inv-1.md")
				taskFileWrite(t, victim, "untouched\n")
			case "investigations":
				if err := os.Mkdir(task, 0700); err != nil {
					t.Fatal(err)
				}
				taskFileLink(t, outside, filepath.Join(task, "investigations"))
			case "file":
				if err := os.MkdirAll(filepath.Join(task, "investigations"), 0700); err != nil {
					t.Fatal(err)
				}
				taskFileLink(t, victim, filepath.Join(task, "investigations", "inv-1.md"))
			}
			if _, err := s.requestInvestigationKind("untrusted question", "context", false, "question", ""); err != nil {
				t.Fatal(err)
			}
			got, err := os.ReadFile(victim) // #nosec G304 -- the target is created inside a test-owned temporary directory.
			if err != nil {
				t.Fatal(err)
			}
			if string(got) != "untouched\n" {
				t.Fatalf("investigation appended outside task through %s: %q", component, got)
			}
		})
	}
}

func TestTaskFileLongRunDoesNotDiscloseSymlinkTarget(t *testing.T) {
	for _, component := range []string{"file", "task"} {
		t.Run(component, func(t *testing.T) {
			captureLogs(t)
			s := server(newBus(t), "reader")
			outside := t.TempDir()
			taskFileWrite(t, filepath.Join(outside, "long-run"), "private-host-data")
			s.taskDir = filepath.Join(t.TempDir(), "task")
			if component == "task" {
				taskFileLink(t, outside, s.taskDir)
			} else {
				if err := os.Mkdir(s.taskDir, 0700); err != nil {
					t.Fatal(err)
				}
				taskFileLink(t, filepath.Join(outside, "long-run"), filepath.Join(s.taskDir, "long-run"))
			}
			got, err := s.call("list_agents", nil)
			if err != nil {
				t.Fatal(err)
			}
			if strings.Contains(got, "private-host-data") {
				t.Fatalf("MCP response disclosed a host file: %q", got)
			}
		})
	}
}

func TestTaskFileNormalizerDoesNotOverwriteSymlinkTarget(t *testing.T) {
	captureLogs(t)
	victim := filepath.Join(t.TempDir(), "host-file")
	taskFileWrite(t, victim, "untouched")
	mark := filepath.Join(t.TempDir(), "long-run")
	taskFileLink(t, victim, mark)
	n := normalizer{enc: json.NewEncoder(io.Discard), longRunSteps: 1, longRunFlag: mark}
	n.countStep()
	got, err := os.ReadFile(victim) // #nosec G304 -- the target is created inside a test-owned temporary directory.
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != "untouched" {
		t.Fatalf("normalizer overwrote host file: %q", got)
	}
}
