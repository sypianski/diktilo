#!/usr/bin/env bash
# Installs Diktilo on SteamOS (Steam Deck) in the home directory: no sudo, no pacman, no change to the system.
# Usage: ./install.sh [--yes] [--take-over] [--no-setup] [--no-service] [options of `diktilo setup`]
#
# Exit codes: 0 done, 1 error, 2 wrong usage, 3 another installation of Diktilo is in the way (nothing was
# changed), 4 installed but not set up (run `diktilo setup`, then enable the service).
set -euo pipefail

usage() {
    cat <<'U'
Usage: ./install.sh [options]
  --yes          no questions; speech is recognised on this device unless --server is given
  --take-over    replace a Diktilo that was not installed by this script (its settings stay)
  --no-setup     only copy the files; do not choose the engine or download the model, do not start the service
  --no-service   do not enable the user service
  -h, --help     this help
Other options go to `diktilo setup`, e.g. --engine local, --server http://nas:8000, --model small, --language en,
--ui-language pl.
Remove: ~/.local/lib/diktilo/uninstall.sh
U
}

SETUP=1 SERVICE=1 TAKE_OVER=0
ARGS=()
for a in "$@"; do
    case "$a" in
        --take-over) TAKE_OVER=1 ;;
        --no-setup) SETUP=0 ;;
        --no-service) SERVICE=0 ;;
        -h | --help) usage; exit 0 ;;
        *) ARGS+=("$a") ;;
    esac
done

fail() { printf 'install: %s\n' "$1" >&2; exit "${2:-1}"; }

[ -n "${HOME:-}" ] && [ -d "$HOME" ] || fail "HOME is not set"
[ "$(id -u)" != 0 ] || fail "run it as a normal user, without sudo"
[ "$(uname -s)-$(uname -m)" = Linux-x86_64 ] || fail "this package is for x86_64 Linux"

SRC=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
(cd "$SRC" && sha256sum --quiet --strict -c SHA256SUMS) || fail "the package is damaged (checksums differ), download it again"

BIN=$HOME/.local/bin/diktilo
LIB=$HOME/.local/lib/diktilo
UNIT=$HOME/.config/systemd/user/diktilo.service
MANIFEST=$LIB/MANIFEST

# Only files written by this script may be replaced: another installation (a build from source, a private
# package) keeps working until its owner decides otherwise.
if [ ! -f "$MANIFEST" ] && [ "$TAKE_OVER" = 0 ]; then
    for f in "$BIN" "$UNIT"; do
        if [ -e "$f" ] || [ -L "$f" ]; then
            fail "$f already exists and does not come from this package; nothing was changed. Use --take-over to replace it (your settings stay)." 3
        fi
    done
fi

put() { # source, target, mode: a new file next to the target, then rename (a running program is not disturbed)
    mkdir -p -- "$(dirname "$2")"
    install -m "$3" -- "$1" "$2.new"
    mv -f -- "$2.new" "$2"
}
put "$SRC/bin/diktilo" "$BIN" 755
put "$SRC/lib/whisper-server" "$LIB/whisper-server" 755
put "$SRC/uninstall.sh" "$LIB/uninstall.sh" 755
put "$SRC/diktilo.service" "$UNIT" 644
for f in VERSION LICENSE THIRD-PARTY-NOTICES.txt README.md README.pl.md config.example.toml; do
    put "$SRC/$f" "$LIB/$f" 644
done
sha256sum -- "$BIN" "$UNIT" "$LIB"/{whisper-server,uninstall.sh,VERSION,LICENSE,THIRD-PARTY-NOTICES.txt,README.md,README.pl.md,config.example.toml} >"$MANIFEST.new"
mv -f -- "$MANIFEST.new" "$MANIFEST"
printf 'Diktilo %s: %s\n' "$(cat "$SRC/VERSION")" "$BIN"

if command -v systemctl >/dev/null; then systemctl --user daemon-reload || true; fi

if [ "$SETUP" = 0 ]; then
    printf 'Next: %s setup, then: systemctl --user enable --now diktilo.service\n' "$BIN"
    exit 0
fi
if ! "$BIN" setup ${ARGS[@]+"${ARGS[@]}"}; then
    printf 'install: the files are in place, but the setup did not finish. Run: %s setup\n' "$BIN" >&2
    exit 4
fi

stays_up() { # `restart` succeeds as soon as the process exists; an early failure shows a moment later
    local i
    for i in 1 2 3 4 5; do
        sleep 1
        systemctl --user is-active --quiet diktilo.service || return 1
    done
}
if [ "$SERVICE" = 1 ]; then
    # earlier failed starts must not count against this one (StartLimitBurst)
    if command -v systemctl >/dev/null; then systemctl --user reset-failed diktilo.service 2>/dev/null || true; fi
    if command -v systemctl >/dev/null && systemctl --user enable diktilo.service && systemctl --user restart diktilo.service; then
        if ! stays_up; then
            printf 'install: the files are in place, but the service stops right after the start. Its last messages:\n' >&2
            journalctl --user-unit diktilo.service -n 12 --no-pager -o cat >&2 2>/dev/null || true
            printf 'install: after fixing the cause run: systemctl --user restart diktilo.service\n' >&2
            exit 1
        fi
        printf 'The service is running and will start with every session. Log: journalctl --user -u diktilo -f\n'
    else
        printf 'install: the service was not started; try: systemctl --user enable --now diktilo.service\n' >&2
        exit 1
    fi
fi
case ":$PATH:" in
    *":$HOME/.local/bin:"*) ;;
    *) printf 'Note: ~/.local/bin is not in PATH, use the full path: %s\n' "$BIN" ;;
esac
