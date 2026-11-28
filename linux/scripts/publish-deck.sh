#!/usr/bin/env bash
# publish-deck.sh — udostępnia zbudowane binarki Deckowi przez Butiko (TASK-76).
# Uruchom na VPS PO budowie (build-release-x86_64.sh + build-tauri-x86_64.sh), bez budowania:
# kopiuje binarki do ~/deck-dist/diktilo/ (skąd bierze je deck/butiko.sh), zapisuje SHA256SUMS i VERSION
# (VERSION na końcu — dopiero on „otwiera" wydanie) oraz aktualizuje plik VERSION w repo.
# Potem: git add VERSION && git commit -m "Diktilo X.Y.Z" && git push — Butiko zobaczy nową wersję po pushu.
# Kolejność jest celowa: najpierw binarki, na końcu push, więc Deck nigdy nie dostanie kodu bez binarek.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

OUT=${DIKTILO_DIST_OUT:-$HOME/deck-dist/diktilo}
SVC=dist/diktilo-x86_64-linux-musl
WIN=src-tauri/target/x86_64-unknown-linux-gnu/release/diktilo-okno
ver=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
[ -n "$ver" ] || { echo "nie znaleziono version w Cargo.toml" >&2; exit 1; }

for f in "$SVC" "$WIN"; do [ -x "$f" ] || { echo "brak $f — najpierw zbuduj (scripts/build-*.sh)" >&2; exit 1; }; done
# usługa zna swoją wersję w tekście; okno nie, więc pilnujemy tylko świeżości względem Cargo.toml
grep -aq "$ver" "$SVC" || { echo "$SVC nie zawiera wersji $ver — zbudowany ze starych źródeł?" >&2; exit 1; }
[ "$WIN" -nt Cargo.toml ] || echo "uwaga: $WIN jest starszy niż Cargo.toml — pewny, że zbudowany po podbiciu wersji?" >&2

mkdir -p "$OUT"
cp -f "$SVC" "$OUT/diktilo.new"; cp -f "$WIN" "$OUT/diktilo-okno.new"
mv -f "$OUT/diktilo.new" "$OUT/diktilo"; mv -f "$OUT/diktilo-okno.new" "$OUT/diktilo-okno"
(cd "$OUT" && sha256sum diktilo diktilo-okno > SHA256SUMS)
printf '%s\n' "$ver" > "$OUT/VERSION"
printf '%s\n' "$ver" > VERSION
echo "Opublikowano $ver w $OUT. Teraz: git add VERSION && git commit -m \"Diktilo $ver\" && git push"
