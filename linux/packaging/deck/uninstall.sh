#!/usr/bin/env bash
# Removes Diktilo installed by install.sh. Settings, history and the speech model stay, unless --purge is given
# (the model stays also then: it is in the cache shared with other programs).
set -euo pipefail
PURGE=0
for a in "$@"; do
    case "$a" in
        --purge) PURGE=1 ;;
        -h | --help) echo "Usage: uninstall.sh [--purge]   (--purge: also remove settings, history and recordings)"; exit 0 ;;
        *) echo "uninstall: unknown option: $a" >&2; exit 2 ;;
    esac
done
: "${HOME:?}"
LIB=$HOME/.local/lib/diktilo
MANIFEST=$LIB/MANIFEST
[ -f "$MANIFEST" ] || { echo "uninstall: no $MANIFEST — Diktilo was not installed by this package" >&2; exit 1; }

# files changed or replaced since the installation belong to someone else
kept=0
own=()
while read -r sum file; do
    case "$file" in "$HOME"/.local/bin/diktilo | "$LIB"/* | "$HOME"/.config/systemd/user/diktilo.service) ;; *) continue ;; esac
    [ -f "$file" ] || continue
    if [ "$(sha256sum -- "$file" | cut -d' ' -f1)" = "$sum" ]; then
        own+=("$file")
    else
        printf 'kept (changed since the installation): %s\n' "$file"
        kept=1
    fi
done <"$MANIFEST"

if [ "$kept" = 0 ] && command -v systemctl >/dev/null; then
    systemctl --user disable --now diktilo.service 2>/dev/null || true
fi
for f in ${own[@]+"${own[@]}"}; do rm -f -- "$f"; done
rm -f -- "${HOME:?}/.local/lib/diktilo/MANIFEST"
rmdir -- "$LIB" 2>/dev/null || true
if command -v systemctl >/dev/null; then systemctl --user daemon-reload 2>/dev/null || true; fi
echo "Diktilo was removed."

if [ "$PURGE" = 1 ]; then
    for d in "${HOME:?}/.config/diktilo" "${HOME:?}/.local/share/diktilo" "${HOME:?}/.local/state/diktilo-gui"; do
        if [ -d "$d" ]; then rm -r -- "$d"; echo "removed: $d"; fi
    done
else
    echo "Settings and history stay: ~/.config/diktilo, ~/.local/share/diktilo, ~/.local/state/diktilo-gui (remove: --purge)."
fi
model=${HF_HUB_CACHE:-${HF_HOME:-${XDG_CACHE_HOME:-$HOME/.cache}/huggingface}/hub}/models--ggerganov--whisper.cpp
if [ -d "$model" ]; then
    echo "The speech model ($(du -sh "$model" | cut -f1)) stays, other programs may use it: $model"
fi
