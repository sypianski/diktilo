#!/usr/bin/env bash
# Source package to carry over to the Steam Deck (TASK-44):
# dist/diktilo-linux-<version>.tar.gz from `git archive` (only TRACKED files) + SHA256.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
command -v git >/dev/null || { echo "Brak git." >&2; exit 1; }
git rev-parse --is-inside-work-tree >/dev/null 2>&1 || { echo "To nie jest repozytorium git." >&2; exit 1; }

VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -n1)
[ -n "$VERSION" ] || { echo "Nie znaleziono wersji w Cargo.toml." >&2; exit 1; }

if [ -n "$(git status --porcelain -- . )" ]; then
    echo "UWAGA: są niezacommitowane/nieśledzone zmiany w linux/ — paczka zawiera tylko stan z HEAD:" >&2
    git status --short -- . >&2
fi

NAME="diktilo-linux-$VERSION"
mkdir -p dist
git archive --format=tar.gz --prefix="$NAME/" -o "dist/$NAME.tar.gz" HEAD -- .
( cd dist && sha256sum "$NAME.tar.gz" | tee "$NAME.tar.gz.sha256" )
echo "Gotowe: $(pwd)/dist/$NAME.tar.gz"
