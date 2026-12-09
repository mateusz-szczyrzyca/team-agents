package main

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestTaskFileWorkspaceScanRefusesSymlinkRecord(t *testing.T) {
	captureLogs(t)
	tasks := t.TempDir()
	task := filepath.Join(tasks, "task-requester")
	if err := os.Mkdir(task, 0700); err != nil {
		t.Fatal(err)
	}
	outside := filepath.Join(t.TempDir(), "record")
	taskFileWrite(t, outside, `{"worker":"other-worker"}`)
	taskFileLink(t, outside, filepath.Join(task, "request-workspace-1.json"))
	mustWith(t, newBus(t), func(st *State) {
		if got := freePoolWorkersState(st, []string{"w1"}, tasks); got != 0 {
			t.Fatalf("symlink workspace record admitted a worker: got %d; want 0", got)
		}
	})
}

func TestTaskFileNormalizerFullCopyRefusesSymlink(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	home := t.TempDir()
	victim := filepath.Join(t.TempDir(), "host-file")
	taskFileWrite(t, victim, "untouched")
	full := filepath.Join(home, "activity-full.jsonl")
	taskFileLink(t, victim, full)
	cmd := exec.CommandContext(ctx, "go", "run", ".", "normalize", "--type", "codex", "--full", full) // #nosec G204 -- builds this package and writes only the test-owned full-copy fixture.
	cmd.Env = append(os.Environ(), "AGENTS_HOME="+home)
	cmd.Stdin = strings.NewReader("{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"hello\"}}\n")
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("normalize: %v\n%s", err, out)
	}
	got, err := os.ReadFile(victim) // #nosec G304 -- the target is a test-owned temporary fixture.
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != "untouched" {
		t.Fatalf("normalizer full copy overwrote host file: %q", got)
	}
}
