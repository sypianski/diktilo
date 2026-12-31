#!/usr/bin/env bash
# Stops the service and removes Diktilo installed by install.sh. Settings, the history of dictated texts, any
# voice recordings and the speech model stay, unless --purge is given (the model stays also then: it is in the cache
# shared with other programs).
set -euo pipefail
PURGE=0
for a in "$@"; do
    case "$a" in
        --purge) PURGE=1 ;;
        -h | --help) echo "Usage: uninstall.sh [--purge]   (--purge: also remove settings, history and voice recordings)"; exit 0 ;;
        *) echo "uninstall: unknown option: $a" >&2; exit 2 ;;
    esac
done
: "${HOME:?}"
LIB=$HOME/.local/lib/diktilo
MANIFEST=$LIB/MANIFEST
SERVICE=diktilo.service
[ -f "$MANIFEST" ] || { echo "uninstall: no $MANIFEST — Diktilo was not installed by this package" >&2; exit 1; }

# The service listens to the microphone button, so it is stopped and disabled always and first, also when some
# files were changed and stay. Nothing is removed while it still runs.
if command -v systemctl >/dev/null; then
    systemctl --user disable --now "$SERVICE" 2>/dev/null || true
    state=$(systemctl --user is-active "$SERVICE" 2>/dev/null || true)
    case "$state" in
        active | activating | reloading | deactivating)
            echo "uninstall: the service could not be stopped ($state); nothing was removed. Try: systemctl --user stop $SERVICE" >&2
            exit 1
            ;;
        '') echo "uninstall: systemd of the user does not answer; if Diktilo still runs, it ends with the session" >&2 ;;
    esac
    systemctl --user reset-failed "$SERVICE" 2>/dev/null || true
fi
# without a running systemd `disable` does nothing: do not leave a link that starts the service again
wants=$HOME/.config/systemd/user/graphical-session.target.wants/$SERVICE
if [ -L "$wants" ]; then rm -f -- "$wants"; fi

# files changed or replaced since the installation belong to someone else
kept=()
own=()
while read -r sum file; do
    case "$file" in "$HOME"/.local/bin/diktilo | "$LIB"/* | "$HOME"/.config/systemd/user/diktilo.service) ;; *) continue ;; esac
    [ -f "$file" ] || continue
    if [ "$(sha256sum -- "$file" | cut -d' ' -f1)" = "$sum" ]; then own+=("$file"); else kept+=("$file"); fi
done <"$MANIFEST"

for f in ${own[@]+"${own[@]}"}; do rm -f -- "$f"; done
rm -f -- "${HOME:?}/.local/lib/diktilo/MANIFEST"
rmdir -- "$LIB" 2>/dev/null || true
if command -v systemctl >/dev/null; then systemctl --user daemon-reload 2>/dev/null || true; fi
if [ "${#kept[@]}" = 0 ]; then
    echo "Diktilo was removed."
else
    echo "The Diktilo service was stopped and disabled. These files were changed since the installation, so they stay:"
    printf '  %s\n' "${kept[@]}"
    echo "The other files of the package were removed."
fi

data=${XDG_DATA_HOME:-$HOME/.local/share}/diktilo
dirs=("${XDG_CONFIG_HOME:-$HOME/.config}/diktilo" "$data" "${XDG_STATE_HOME:-$HOME/.local/state}/diktilo-gui")
if [ "$PURGE" = 1 ]; then
    for d in "${dirs[@]}"; do
        if [ -d "$d" ]; then rm -r -- "$d"; echo "removed: $d"; fi
    done
else
    left=()
    for d in "${dirs[@]}"; do if [ -d "$d" ]; then left+=("$d"); fi; done
    if [ "${#left[@]}" -gt 0 ]; then
        echo "Your data stay on the disk: settings, the history of dictated texts and any voice recordings:"
        printf '  %s\n' "${left[@]}"
        count=$(find "${left[@]}" -type f -name '*.wav' ! -path '*/dzwieki/*' | wc -l)
        echo "Voice recordings there: $count (failed ones, and the last ones if recordings_keep is on)."
        printf 'To remove all of it:'
        printf ' %q' rm -r -- "${left[@]}"
        printf '\n'
    fi
fi
model=${HF_HUB_CACHE:-${HF_HOME:-${XDG_CACHE_HOME:-$HOME/.cache}/huggingface}/hub}/models--ggerganov--whisper.cpp
if [ -d "$model" ]; then
    echo "The speech model ($(du -sh "$model" | cut -f1)) stays, other programs may use it: $model"
fi
