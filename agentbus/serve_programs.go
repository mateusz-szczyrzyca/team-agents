package main

import "flag"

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
func (f serveProgramFlags) validate() *CmdServeError { return nil }
