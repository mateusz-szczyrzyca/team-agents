package main

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// TestDelegatePoolCLI compares CLI admission with MCP for configured pool workers.
func TestDelegatePoolCLI(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	bin := filepath.Join(t.TempDir(), "agentbus")
	build := exec.CommandContext(ctx, "go", "build", "-o", bin, ".") // #nosec G204 -- builds only this package into a test-owned directory.
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build: %v\n%s", err, out)
	}
	for _, tc := range []struct {
		name     string // admission scenario
		reserved bool   // a workspace record already reserves the pool worker
		explicit bool   // the CLI receives a custom task directory
	}{
		{name: "idle default tasks"},
		{name: "idle explicit tasks", explicit: true},
		{name: "reserved default tasks", reserved: true},
		{name: "reserved explicit tasks", reserved: true, explicit: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			for _, transport := range []string{"mcp", "cli"} {
				t.Run(transport, func(t *testing.T) {
					b := newBus(t)
					createTeam(t, b, "T", map[string][3]string{"m": {"normal", "a", "active"}})
					home := t.TempDir()
					tasks := filepath.Join(filepath.Dir(b.dir), "tasks")
					if tc.explicit {
						tasks = filepath.Join(home, "custom-tasks")
					}
					if tc.reserved {
						recordDir := filepath.Join(tasks, "another-task")
						if err := os.MkdirAll(recordDir, 0o700); err != nil {
							t.Fatal(err)
						}
						if err := os.WriteFile(filepath.Join(recordDir, "request-workspace-1.json"), []byte(`{"worker":"pool-worker"}`), 0o600); err != nil {
							t.Fatal(err)
						}
					}
					harness := filepath.Join(home, "harness")
					script := "#!/bin/sh\nif [ \"$1\" = _dispatch-helpers ]; then exit 0; fi\nprintf 'ACCEPTED\\nStep 1.1 Write it\\nRequest files: docs/guide.md\\nRequest check: exists docs/guide.md\\nDo: Write the guide.\\n'\n"
					if err := os.WriteFile(harness, []byte(script), 0o700); err != nil { // #nosec G306 -- isolated fake harness requires owner-only execute permission.
						t.Fatal(err)
					}
					plan := planPath(t)
					if transport == "mcp" {
						s := &Server{bus: b, me: "m", team: "T", home: home, plan: plan, agentCmd: harness, workers: []string{"pool-worker"}, tasksDir: tasks, info: Presence{Task: "a", Repo: "example", Branch: "main", Worktree: home}}
						_, err := s.delegateFields(DelegateFields{Step: "1.1", Files: "docs/guide.md", Check: "exists docs/guide.md", Doing: "Write the guide.", Goal: "Write a guide", Workdir: home, Steps: "Write docs/guide.md", Returns: "The guide commit"})
						if tc.reserved {
							failsWith(t, DelegateNoFreeWorker)("", err)
						} else if err != nil {
							t.Fatal(err)
						}
					} else {
						args := []string{"delegate", "--dir", b.dir, "--team", "T", "--as", "m", "--task", "a", "--repo", "example", "--branch", "main", "--worktree", home, "--agent-cmd", harness, "--home", home, "--workers", " , pool-worker, ", "--plan", plan, "--for", "1.1", "--files", "docs/guide.md", "--check", "exists docs/guide.md", "--do", "Write the guide.", "--goal", "Write a guide", "--workdir", home, "--steps", "Write docs/guide.md", "--returns", "The guide commit"}
						if tc.explicit {
							args = append(args, "--tasks-dir", tasks)
						}
						cmd := exec.CommandContext(ctx, bin, args...) // #nosec G204 -- executes only the test-owned binary with fixture arguments.
						out, err := cmd.Output()
						if tc.reserved {
							var exit *exec.ExitError
							if !errors.As(err, &exit) || exit.ExitCode() != DelegateNoFreeWorker.info().class.ExitCode() {
								t.Fatalf("exit = %v; want NoFreeWorker", err)
							}
						} else if err != nil || !strings.HasPrefix(string(out), "Request H1 accepted.") {
							t.Fatalf("delegate: %v; stdout %q", err, out)
						}
					}
					mustWith(t, b, func(st *State) {
						if tc.reserved {
							if len(st.Helpers) != 0 {
								t.Fatalf("reserved worker queued: %+v", st.Helpers)
							}
						} else {
							h := st.Helpers["1"]
							if h == nil || h.Status != HelperQueued || h.Step != "1.1" {
								t.Fatalf("queued request: %+v", h)
							}
						}
					})
				})
			}
		})
	}
}
