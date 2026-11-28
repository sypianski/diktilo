#!/usr/bin/env bash
# butiko.sh — przepis Butiko dla Diktilo (Rust) na Steam Decku (TASK-76).
# Uruchamia go Butiko po `git pull` klonu ~/src/diktilo-linux (`install = "@deck/butiko.sh"`), w katalogu klonu.
# Binarki nie leżą w gicie (dist/ jest ignorowany, Deck nie zbuduje okna Tauri — brak WebKitGTK), więc
# przepis pobiera je z VPS-a przez ssh (host `myvps`, klucz Decka) z ~/deck-dist/diktilo/, które wypełnia
# `scripts/publish-deck.sh`. Wersja z klonu (plik VERSION) musi zgadzać się z wersją na serwerze.
# Nie restartuje Steama (zabiłby Butiko w trybie gry) ani usługi w trakcie nagrywania.
#
# Zmienne do testów: DIKTILO_BIN_DIR (domyślnie ~/.local/bin), DIKTILO_NO_RESTART=1, DIKTILO_DIST_HOST (myvps),
# DIKTILO_DIST_DIR (deck-dist/diktilo).
set -euo pipefail
. "${BUTIKO_RECIPES:-$HOME/.config/butiko/recipes}/_lib.sh" 2>/dev/null || krok() { echo "== $* =="; }

HERE=${BUTIKO_APP_DIR:-$PWD}
BIN=${DIKTILO_BIN_DIR:-$HOME/.local/bin}
HOST=${DIKTILO_DIST_HOST:-myvps}
DIST=${DIKTILO_DIST_DIR:-deck-dist/diktilo}
STATO=${DIKTILO_STATO:-$HOME/.local/state/diktilo/stato.json}
mkdir -p "$BIN"

want=$(tr -d '[:space:]' < "$HERE/VERSION")
[ -n "$want" ] || { echo "!! pusty plik VERSION w repo"; exit 1; }
tmp=$(mktemp -d "${TMPDIR:-/tmp}/diktilo-butiko.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

krok "1/3 Pobieranie wersji $want"
SSH="ssh -o BatchMode=yes -o ConnectTimeout=20 -o StrictHostKeyChecking=accept-new"
have=$($SSH "$HOST" "cat $DIST/VERSION" 2>/dev/null | tr -d '[:space:]') \
    || { echo "!! serwer ($HOST) nie odpowiada albo brak $DIST/VERSION — sprawdź Tailscale/sieć"; exit 1; }
if [ "$have" != "$want" ]; then
    echo "!! na serwerze są binarki $have, a kod w repo to $want — wydanie niedokończone (scripts/publish-deck.sh)"
    exit 1
fi
for f in diktilo diktilo-okno SHA256SUMS; do
    scp -q -o BatchMode=yes -o ConnectTimeout=20 "$HOST:$DIST/$f" "$tmp/$f"
done
(cd "$tmp" && sha256sum -c SHA256SUMS >/dev/null) || { echo "!! suma kontrolna się nie zgadza — pobieranie uszkodzone"; exit 1; }
chmod 755 "$tmp/diktilo" "$tmp/diktilo-okno"
echo "Pobrano i sprawdzono sumy ($(du -h "$tmp/diktilo" | cut -f1) + $(du -h "$tmp/diktilo-okno" | cut -f1))."

krok "2/3 Podmiana programów"
changed=0
for f in diktilo diktilo-okno; do
    if [ -f "$BIN/$f" ] && cmp -s "$tmp/$f" "$BIN/$f"; then
        echo "$f — bez zmian"
        continue
    fi
    if [ -f "$BIN/$f" ]; then
        old=$("$BIN/$f" --version 2>/dev/null | awk '{print $2}' || true)
        cp -f "$BIN/$f" "$BIN/$f.${old:-poprzednia}.bak"
    fi
    # rename na tej samej partycji: działający proces zostaje na starym i-węźle
    cp -f "$tmp/$f" "$BIN/$f.new" && mv -f "$BIN/$f.new" "$BIN/$f"
    echo "$f — podmieniony"
    changed=1
done
# stare kopie zapasowe: zostaw 5 najnowszych na program
for f in diktilo diktilo-okno; do
    ls -1t "$BIN/$f".*.bak 2>/dev/null | tail -n +6 | xargs -r rm -f --
done

krok "3/3 Usługa Diktilo"
if [ "$changed" = 0 ]; then
    echo "Wersja $want już jest zainstalowana."
elif [ "${DIKTILO_NO_RESTART:-0}" = 1 ] || ! command -v systemctl >/dev/null; then
    echo "Pominięto restart usługi (tryb testowy)."
else
    stan=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1])).get("stan",""))' "$STATO" 2>/dev/null || true)
    case "$stan" in
        ""|bezczynny|gotowe|blad)
            systemctl --user restart diktilo.service && echo "Usługa zrestartowana (nowa wersja: $("$BIN/diktilo" --version))." \
                || echo "!! restart usługi się nie udał — uruchom ręcznie: systemctl --user restart diktilo" ;;
        *)
            echo "Trwa nagrywanie (stan: $stan) — usługa przejdzie na nową wersję po restarcie (np. po restarcie Decka)." ;;
    esac
fi
echo "Diktilo $want gotowe. Okno (fidbek) użyje nowej wersji przy następnym otwarciu."
