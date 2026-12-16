#!/bin/sh
# Deterministic helper records scoped to the test home.
set -eu
if [ "$1" != helper-list ]; then
    echo 'unexpected bus operation' >&2
    exit 2
fi
printf 'call\n' >> "$AGENTS_HOME/bus-calls"
if [ -f "$AGENTS_HOME/fail-bus" ]; then
    echo 'fixture bus failed' >&2
    exit 1
fi
cat "$AGENTS_HOME/helpers.json"
