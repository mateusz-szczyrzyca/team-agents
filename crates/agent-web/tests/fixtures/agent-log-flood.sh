#!/bin/sh
# Stands in for `agent` in the log tests that need a child which never stops writing. It writes its pid into the home
# it is given, then becomes `yes`, so that the pid stays the same and stdout is full at all times.
set -eu
printf '%s\n' "$$" > "$AGENTS_HOME/pid"
exec yes flood
