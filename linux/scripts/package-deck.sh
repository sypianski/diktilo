#!/usr/bin/env bash
# Packs the public Steam Deck package from dist/public/ (filled by build-public.sh) and the committed tree:
#   dist/release/diktilo-deck-<version>-x86_64.tar.gz + .sha256   the package
#   dist/release/diktilo-linux-<version>-source.tar.gz + .sha256  its source code (GPL-3.0)
# Runs on Linux (GNU tar). It publishes nothing. The staging directory stays in $TMPDIR for inspection.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
version=$(tr -d '[:space:]' <VERSION)
grep -q "^version = \"$version\"" Cargo.toml || { echo "package-deck: VERSION and Cargo.toml differ" >&2; exit 1; }
[ -z "$(git status --porcelain -- .)" ] || { echo "package-deck: uncommitted changes; the source package would not match" >&2; exit 1; }
IN=dist/public
for f in diktilo whisper-server THIRD-PARTY-NOTICES.txt; do
    [ -s "$IN/$f" ] || { echo "package-deck: no $IN/$f (scripts/build-public.sh)" >&2; exit 1; }
done
[ "$(sed -n 's/^commit //p' "$IN/BUILD" 2>/dev/null)" = "$(git rev-parse HEAD)" ] ||
    { echo "package-deck: $IN was not built from HEAD (scripts/build-public.sh)" >&2; exit 1; }
(cd "$IN" && grep -v '^commit ' BUILD | sha256sum --quiet --strict -c -) || { echo "package-deck: $IN changed after the build" >&2; exit 1; }
LC_ALL=C grep -aqF "$version" "$IN/diktilo" || { echo "package-deck: $IN/diktilo is not version $version" >&2; exit 1; }

work=$(mktemp -d "${TMPDIR:-/tmp}/diktilo-package.XXXXXX")
date=$(git log -1 --format=%cI)
name=diktilo-deck-$version-x86_64
d=$work/$name
mkdir -p "$d/bin" "$d/lib" dist/release
install -m 755 "$IN/diktilo" "$d/bin/diktilo"
install -m 755 "$IN/whisper-server" "$d/lib/whisper-server"
install -m 755 packaging/deck/install.sh packaging/deck/uninstall.sh "$d/"
install -m 644 packaging/deck/diktilo.service LICENSE VERSION README.md README.pl.md docs/config.example.toml \
    "$IN/THIRD-PARTY-NOTICES.txt" "$d/"
(cd "$d" && find . -type f ! -name SHA256SUMS -printf '%P\n' | LC_ALL=C sort | xargs sha256sum >SHA256SUMS)
bash scripts/check-private.sh "$d"

source=diktilo-linux-$version-source
bash scripts/export-public.sh "$work/$source"

pack() {
    tar -C "$work" --sort=name --owner=0 --group=0 --numeric-owner --mtime="$date" -cf - "$1" |
        gzip -9n >"dist/release/$1.tar.gz"
    (cd dist/release && sha256sum "$1.tar.gz" | tee "$1.tar.gz.sha256")
}
pack "$name"
pack "$source"
echo "staging: $work"
