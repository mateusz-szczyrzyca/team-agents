package main

import (
	"bufio"
	"context"
	"encoding/json"
	"flag"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"sort"
	"strings"
	"syscall"
	"testing"
	"time"
)

// serveProgramScript creates a fake executable that reports its invocation through a fixture FIFO.
func serveProgramScript(t *testing.T, dir, program, label string) string {
	t.Helper()
	path := filepath.Join(dir, program)
	script := "#!/bin/sh\nprintf '%s\\n' '" + label + "' > \"$PROGRAM_EVENTS\"\n"
	switch program {
	case "setsid":
		script += "shift\nexec \"$@\"\n"
	case "git":
		script += "printf '%s\\n' aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
	}
	if err := os.WriteFile(path, []byte(script), 0700); err != nil { // #nosec G306 -- isolated fake executables are owner-only.
		t.Fatal(err)
	}
	return path
}

func TestServeProgramPathsBypassMaliciousPath(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	home := t.TempDir()
	bin := filepath.Join(home, "agentbus")
	build := exec.CommandContext(ctx, "go", "build", "-o", bin, ".") // #nosec G204 -- builds this package into a test-owned directory.
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build: %v\n%s", err, out)
	}
	trusted, evil := filepath.Join(home, "trusted"), filepath.Join(home, "writable-bin")
	for _, dir := range []string{trusted, evil} {
		if err := os.Mkdir(dir, 0700); err != nil {
			t.Fatal(err)
		}
	}
	paths := map[string]string{}
	for _, program := range []string{"agent", "git", "setsid"} {
		paths[program] = serveProgramScript(t, trusted, program, "trusted-"+program)
		serveProgramScript(t, evil, program, "evil-"+program)
	}
	bus := &Bus{dir: filepath.Join(home, "bus")}
	createTeam(t, bus, "T", map[string][3]string{
		"member":  {"normal", "codex", "active"},
		"sleeper": {"normal", "codex", "sleeping"},
	})
	mustWith(t, bus, func(st *State) { st.Teams["T"].WakeCmd = filepath.Join(evil, "agent"); st.Teams["T"].Home = home })
	fifo := filepath.Join(home, "events")
	if err := syscall.Mkfifo(fifo, 0600); err != nil {
		t.Fatal(err)
	}
	events, err := os.OpenFile(fifo, os.O_RDWR|syscall.O_NONBLOCK, 0600) // #nosec G304 -- fixture-owned FIFO synchronizes subprocesses without sleeps.
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := events.Close(); err != nil {
			t.Error(err)
		}
	}()
	deadline, ok := ctx.Deadline()
	if !ok {
		t.Fatal("missing fixture deadline")
	}
	if err := events.SetReadDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	args := []string{"serve", "--agent", "member", "--task", "task-member", "--task-dir", home, "--worktree", home,
		"--dir", filepath.Join(home, "bus"), "--home", home, "--agent-cmd", "agent", "--team", "T"}
	for _, program := range []string{"agent", "git", "setsid"} {
		args = append(args, "--"+program+"-program", paths[program])
	}
	cmd := exec.CommandContext(ctx, bin, args...) // #nosec G204 -- isolated package binary and fixture-controlled arguments.
	cmd.Env = []string{"PATH=" + evil + ":/usr/bin:/bin", "HOME=" + home, "AGENTS_HOME=" + home, "PROGRAM_EVENTS=" + fifo}
	request := map[string]any{"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": map[string]any{
		"name": "delegate", "arguments": map[string]any{"goal": "compile", "workdir": home, "steps": "compile it", "returns": "result", "requires": []string{"os:linux"}},
	}}
	encoded, err := json.Marshal(request)
	if err != nil {
		t.Fatal(err)
	}
	cmd.Stdin = strings.NewReader("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"board_done\",\"arguments\":{\"id\":\"B1\",\"result\":\"done\"}}}\n" + string(encoded) + "\n" + "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"send_message\",\"arguments\":{\"to\":\"sleeper\",\"text\":\"hello\"}}}\n")
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("serve: %v\n%s", err, out)
	}
	scan := bufio.NewScanner(events)
	var got []string
	for len(got) < 6 && scan.Scan() {
		got = append(got, scan.Text())
	}
	if err := scan.Err(); err != nil {
		t.Fatal(err)
	}
	sort.Strings(got)
	want := []string{"trusted-agent", "trusted-agent", "trusted-agent", "trusted-git", "trusted-setsid", "trusted-setsid"}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("PATH hijacked serve subprocesses: got %q; want %q", got, want)
	}
}

func TestServeProgramPathsRequireAbsoluteFlags(t *testing.T) {
	for _, program := range []string{"agent", "git", "setsid"} {
		t.Run(program, func(t *testing.T) {
			fs := flag.NewFlagSet("serve", flag.ContinueOnError)
			flags := defineServeProgramFlags(fs)
			if err := fs.Parse([]string{"--" + program + "-program", "relative-bin"}); err != nil {
				t.Fatal(err)
			}
			got := flags.validate()
			if got == nil || got.Cause != CmdServeInvalidProgram {
				t.Fatalf("relative %s executable was accepted: %v", program, got)
			}
		})
	}
}
