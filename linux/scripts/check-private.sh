#!/usr/bin/env bash
# Leak gate of the public package and the public source tree: fails when a file under the given paths (also a
# binary) contains a private host, a tailnet address, a home directory of the person who built it, or the layout of
# the author's directories. The private strings themselves are not written here whole, so that the gate does not find
# itself. Test: scripts/test-packaging.sh.
set -euo pipefail
[ $# -gt 0 ] || { echo "usage: check-private.sh PATH..." >&2; exit 2; }
for path in "$@"; do
    # a missing path must not pass as "nothing found"
    [ -r "$path" ] || { echo "check-private: cannot read $path" >&2; exit 2; }
done
patterns=(
    '100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9]{1,3}\.[0-9]{1,3}'
    '[a-z0-9-]+\.tail[0-9a-f]{4,}\.ts\.net'
    'masa''wayh'
    '(ya''qub|jaku''bs)'
    '/(Users|home)/(sypia''nski|ya''qub)'
    'sypia''nski@'
    'BEGIN [A-Z ]*PRIVATE KEY'
    '(sk-[A-Za-z0-9_-]{20,}|ghp_[A-Za-z0-9]{20,}|hf_[A-Za-z0-9]{30,})'
    # directories of the author, with ~, $HOME or alone
    '(uten''sili|apar''ati)/'
    '(~|HOME\}?"?)/(kon''fig|pro''jekti|dot''files|ser''vi|vul''ti|deck-''dist)\b'
    # ssh alias of the author's server
    '((ssh|--) ib''n\b|"ib''n["\\])'
)
bad=0
for p in "${patterns[@]}"; do
    # -a: binaries too. 100.64.0.x are the placeholder addresses of tests and examples.
    status=0
    found=$(LC_ALL=C grep -raoiE -- "$p" "$@") || status=$?
    [ "$status" -le 1 ] || { echo "check-private: grep failed ($status), the check is not complete" >&2; exit 2; }
    hits=$(printf '%s\n' "$found" | LC_ALL=C grep -vE '(^|100\.64\.0\.[0-9]+)$' | sort -u | head -20 || true)
    if [ -n "$hits" ]; then
        printf 'private data (%s):\n%s\n' "$p" "$hits" >&2
        bad=1
    fi
done
[ "$bad" = 0 ] && echo "check-private: clean"
exit "$bad"
