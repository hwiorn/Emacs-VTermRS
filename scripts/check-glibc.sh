#!/bin/bash
# check-glibc.sh VERSION FILE...
#
# Fail if one of the files needs a newer glibc than VERSION. What is built on
# a new system does not start on older ones.
set -euo pipefail

newest=$1
shift
status=0
for file in "$@"; do
    needed=$(LC_ALL=C grep -aoE 'GLIBC_2(\.[0-9]+)+' "$file" | sed 's/^GLIBC_//' | sort -V | tail -n 1 || true)
    if [ -z "$needed" ]; then
        echo "$file: no version of glibc found" >&2
        status=1
    elif [ "$(printf '%s\n' "$needed" "$newest" | sort -V | tail -n 1)" != "$newest" ]; then
        echo "$file needs glibc $needed, newer than $newest" >&2
        status=1
    else
        echo "$file needs glibc $needed"
    fi
done
exit $status
