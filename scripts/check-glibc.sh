#!/bin/bash
# check-glibc.sh VERSION FILE...
#
# Fail if one of the files needs a newer glibc than VERSION. What is built on
# a new system does not start on older ones.
set -euo pipefail

if [ $# -lt 2 ]; then
    echo "usage: $0 VERSION FILE..." >&2
    exit 2
fi
newest=$1
shift
status=0
for file in "$@"; do
    # Packed relocations, which have a name and no number, came with 2.36.
    needed=$(LC_ALL=C grep -aoE 'GLIBC_([0-9]+(\.[0-9]+)+|ABI_DT_RELR)' "$file" |
        sed -e 's/^GLIBC_//' -e 's/^ABI_DT_RELR$/2.36/' | sort -V | tail -n 1 || true)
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
