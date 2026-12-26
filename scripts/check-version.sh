#!/bin/bash
# Usage: check-version.sh [GIT_REF]
# Fail unless Cargo.toml, vtermrs.el and vtermrs-compat.el have the same version,
# which is also that of GIT_REF if this is a tag.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
status=0
check() {
	echo "$1: $2"
	if [ "$2" != "$cargo" ]; then
		echo "error: $1 has version '$2', but Cargo.toml has '$cargo'" >&2
		status=1
	fi
}

echo "Cargo.toml: $cargo"
[ -n "$cargo" ] || { echo "error: no version in Cargo.toml" >&2; exit 1; }
for file in vtermrs.el vtermrs-compat.el vtermrs-evil.el vtermrs-detached.el; do
	check "$file" "$(sed -n 's/^;; Version: *//p' "$file" | head -1)"
done
# Emacs downloads the module of this version.
check "vtermrs-version" "$(sed -n 's/^(defcustom vtermrs-version "\(.*\)"$/\1/p' vtermrs.el)"
case ${1:-} in
refs/tags/*) check "tag" "$(echo "${1#refs/tags/}" | sed 's/^v//')" ;;
esac
exit $status
