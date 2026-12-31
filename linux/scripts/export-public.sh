#!/usr/bin/env bash
# Exports the committed tree without private parts to an empty directory: the content of `linux/` in the public
# repository and the source package of a public release. Usage: scripts/export-public.sh DIRECTORY [REVISION]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
DEST=${1:?usage: export-public.sh DIRECTORY [REVISION]}
REV=${2:-HEAD}
if [ -e "$DEST" ] && [ -n "$(ls -A "$DEST")" ]; then echo "export-public: $DEST is not empty" >&2; exit 1; fi
mkdir -p "$DEST"

# Private: notes for the author's agents, delivery to the author's Deck, defaults of private builds, and
# working material (window screenshots and probe notes).
EXCLUDE=(
    CLAUDE.md
    deck
    scripts/private-env.sh
    scripts/publish-deck.sh
    scripts/deck-probe.sh
    docs/deck-probe.md
    docs/ui-porownanie.md
    docs/ui-zrzuty
)
git archive --format=tar "$REV" -- . "${EXCLUDE[@]/#/:(exclude)}" | tar -x -C "$DEST"

# the only site allowed for the ticket window in private builds
cap=$DEST/src-tauri/capabilities/tiketilo.json
sed -E 's#"https://[^"/]+/\*"#"https://tiketilo.invalid/*"#' "$cap" >"$cap.new"
mv -f "$cap.new" "$cap"

bash scripts/check-private.sh "$DEST"
