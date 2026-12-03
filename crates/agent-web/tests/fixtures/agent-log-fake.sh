#!/bin/sh
# Stands in for `agent` in the log tests. It writes its arguments, its AGENTS_HOME and its pid into the home it is
# given, prints three lines, waits until the file `release` of that home exists, then prints one more line and exits 0.
set -eu
home="$AGENTS_HOME"
printf '%s\n' "$@" > "$home/argv"
printf '%s' "$AGENTS_HOME" > "$home/env"
printf '%s\n' "$$" > "$home/pid"
echo "line 1"
echo "line 2"
echo "line 3"
while [ ! -e "$home/release" ]; do
    sleep 0.05
done
echo "line 4"
exit 0
