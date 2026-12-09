package main

import (
	"path/filepath"
	"testing"
)

func TestTaskFileWorkspaceScanRefusesSymlinkTaskDirectory(t *testing.T) {
	captureLogs(t)
	tasks := t.TempDir()
	outside := t.TempDir()
	taskFileWrite(t, filepath.Join(outside, "request-workspace-1.json"), `{"worker":"w1"}`)
	taskFileLink(t, outside, filepath.Join(tasks, "task-requester"))

	mustWith(t, newBus(t), func(st *State) {
		if got := freePoolWorkersState(st, []string{"w1"}, tasks); got != 0 {
			t.Fatalf("symlink task directory admitted a worker: got %d; want 0", got)
		}
	})
}
