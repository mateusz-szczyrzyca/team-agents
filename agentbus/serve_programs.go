package main

import (
	"flag"
	"path/filepath"
)

// servePrograms contains process-local trusted paths; it is never saved in bus state.
type servePrograms struct {
	agent  string // optional absolute agent executable, overriding saved wake commands
	git    string // optional absolute git executable for serve operations
	setsid string // optional absolute detached-process launcher
	home   string // home supplied by the launching daemon, used with its agent executable
}

// serveProgramFlags holds optional trusted executable paths supplied by the daemon.
type serveProgramFlags struct {
	agent  *string // absolute agent executable, overriding --agent-cmd
	git    *string // absolute git executable for serve operations
	setsid *string // absolute setsid executable for detached children
}

// defineServeProgramFlags declares optional executable paths without changing legacy launches.
func defineServeProgramFlags(fs *flag.FlagSet) serveProgramFlags {
	return serveProgramFlags{
		agent:  fs.String("agent-program", "", "absolute agent executable (overrides --agent-cmd)"),
		git:    fs.String("git-program", "", "absolute git executable for MCP operations"),
		setsid: fs.String("setsid-program", "", "absolute setsid executable for detached children"),
	}
}

// validate checks optional executable paths before serve can register or start children.
func (f serveProgramFlags) validate() *CmdServeError {
	for _, entry := range []struct {
		name string // flag whose value must be absolute
		path string // optional executable path
	}{{"agent-program", *f.agent}, {"git-program", *f.git}, {"setsid-program", *f.setsid}} {
		if entry.path != "" && !filepath.IsAbs(entry.path) {
			return opErr(CmdServeInvalidProgram, "--%s must be an absolute executable path, got %q", entry.name, entry.path)
		}
	}
	return nil
}

// wakeMember uses explicit process-local paths instead of a command from mutable team state.
func (b *Bus) wakeMember(t *Team, task string) {
	if b.programs.agent == "" && b.programs.setsid == "" {
		wakeFn(t, task)
		return
	}
	program, home := t.WakeCmd, t.Home
	if b.programs.agent != "" {
		program, home = b.programs.agent, b.programs.home
	}
	if program == "" {
		warnSideEffect("wake member", processErr("agent", nil, "team %s has no wake command", t.ID), "task", task)
		return
	}
	logInfo(LogMemberWaking, "team", t.ID, "task", task)
	spawnDetachedWith(home, b.programs.setsid, program, "_wake", task)
}
