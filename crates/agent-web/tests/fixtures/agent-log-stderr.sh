#!/bin/sh
# Stands in for `agent` in the log tests of the end of a stream. It prints one line holding a carriage return, writes
# 25 lines to stderr (the last one holds a carriage return too) and exits with 3.
set -eu
printf 'left\rright\n'
i=1
while [ "$i" -le 24 ]; do
    echo "err $i" >&2
    i=$((i + 1))
done
printf 'e\rf\n' >&2
exit 3
