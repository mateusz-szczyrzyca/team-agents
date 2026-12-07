#!/usr/bin/env bash
# A stand-in for any of the CLIs, run by the tests of the results of calls: it replays the recorded stream that the file
# `.fake-scenario` in its working directory names, a path below `tests/fixtures/cli`. A committed script, never written
# by a test.
set -euo pipefail

printf '%s\n' "$@" > .fake-args
cat "$(dirname -- "$0")/../cli/$(cat .fake-scenario)"
