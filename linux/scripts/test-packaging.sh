#!/usr/bin/env bash
# Tests of the package scripts (leak gate, install.sh, uninstall.sh) in temporary home directories, with stand-ins for
# systemctl, journalctl and uname. Changes nothing outside $TMPDIR. Needs Linux tools (sha256sum, GNU find).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT=$PWD
T=$(mktemp -d "${TMPDIR:-/tmp}/diktilo-test-packaging.XXXXXX")
trap 'rm -r -- "$T"' EXIT
failed=0
check() { # description, command...
    local what=$1
    shift
    if "$@" >/dev/null 2>&1; then echo "ok   $what"; else echo "FAIL $what"; failed=1; fi
}
code() { # expected exit code, command... (output in $T/out)
    local want=$1 got=0
    shift
    "$@" >"$T/out" 2>&1 </dev/null || got=$?
    [ "$got" = "$want" ] || { echo "exit code $got, expected $want"; cat "$T/out"; return 1; } >&2
}
absent() { [ ! -e "$1" ] && [ ! -L "$1" ]; }
said() { grep -qF -- "$1" "$T/out"; }
silent() { ! said "$1"; }

# --- the leak gate
mkdir "$T/gate"
gate() { printf '%s\n' "$1" >"$T/gate/f"; bash scripts/check-private.sh "$T/gate"; }
for leak in 'see ~/uten''sili/x' '"$HOME/apar''ati/y"' 'cp $HOME/kon''fig/z' '${HOME}/pro''jekti/a' '~/deck-''dist' \
    'ssh ib''n ls' 'ssh -o X=1 -- ib''n bash' 'host = "ib''n"' 'np. \"ib''n\"' 'http://100.''84.1.2:8000' 'x.tail''12ab.ts.net'; do
    check "gate finds: $leak" code 1 gate "$leak"
done
for fine in 'http://100.64.0.10:8000' 'my-server' 'ib''n chaldun' '~/.config/diktilo' 'configuration/' 'nas.example.ts.net'; do
    check "gate passes: $fine" code 0 gate "$fine"
done
check 'gate: a missing path is an error' code 2 bash scripts/check-private.sh "$T/none"

# --- a package with a stand-in program, and a systemctl that keeps its state in files
P=$T/package
mkdir -p "$P/bin" "$P/lib" "$T/stub"
printf '#!/bin/sh\nexit 0\n' >"$P/bin/diktilo"
echo server >"$P/lib/whisper-server"
chmod +x "$P/bin/diktilo"
cp packaging/deck/install.sh packaging/deck/uninstall.sh packaging/deck/diktilo.service LICENSE VERSION README.md README.pl.md \
    docs/config.example.toml "$P/"
echo notices >"$P/THIRD-PARTY-NOTICES.txt"
(cd "$P" && find . -type f ! -name SHA256SUMS -printf '%P\n' | sort | xargs sha256sum >SHA256SUMS)
cat >"$T/stub/systemctl" <<'S'
#!/bin/bash
echo "$*" >>"$STATE/calls"
[ -e "$STATE/no-bus" ] && exit 1
case "$*" in
    '--user enable diktilo.service') touch "$STATE/enabled" ;;
    '--user restart diktilo.service') if [ -e "$STATE/crashes" ]; then rm -f "$STATE/active"; else touch "$STATE/active"; fi ;;
    '--user disable --now diktilo.service') rm -f "$STATE/enabled"; [ -e "$STATE/stuck" ] || rm -f "$STATE/active" ;;
    *is-active*) if [ -e "$STATE/active" ]; then echo active; else echo inactive; exit 3; fi ;;
esac
S
printf '#!/bin/sh\necho "last message of the service"\n' >"$T/stub/journalctl"
printf '#!/bin/sh\ncase "$1" in -m) echo x86_64;; *) echo Linux;; esac\n' >"$T/stub/uname"
printf '#!/bin/sh\n' >"$T/stub/sleep"
chmod +x "$T/stub"/*

n=0
fresh() { # a new home directory
    n=$((n + 1))
    H=$T/home$n
    export STATE=$T/state$n
    mkdir -p "$H" "$STATE"
}
as_user() { env -u XDG_CONFIG_HOME -u XDG_DATA_HOME -u XDG_STATE_HOME -u XDG_CACHE_HOME -u HF_HOME -u HF_HUB_CACHE \
    HOME="$H" PATH="$T/stub:$PATH" "$@"; }
install() { as_user bash "$P/install.sh" "$@"; }
uninstall() { as_user bash "$H/.local/lib/diktilo/uninstall.sh" "$@"; }

fresh
check 'install' code 0 install --yes
check 'install: says that the service runs' said 'The service is running'
check 'install again (update)' code 0 install --yes
mkdir -p "$H/.local/share/diktilo/nagrania" "$H/.config/diktilo" "$H/.local/state/diktilo-gui/dzwieki"
touch "$H/.local/share/diktilo/nagrania/"{a,b}.wav "$H/.local/state/diktilo-gui/dzwieki/start.wav" "$H/.config/diktilo/config.toml"
check 'uninstall' code 0 uninstall
check 'uninstall: removed' said 'Diktilo was removed.'
check 'uninstall: tells about the voice recordings' said 'Voice recordings there: 2 '
check 'uninstall: service stopped' absent "$STATE/active"
check 'uninstall: service disabled' absent "$STATE/enabled"
check 'uninstall: program gone' absent "$H/.local/bin/diktilo"
check 'uninstall: recordings stay' test -e "$H/.local/share/diktilo/nagrania/a.wav"

for changed in .config/systemd/user/diktilo.service .local/bin/diktilo .local/lib/diktilo/README.md; do
    fresh
    install --yes >/dev/null 2>&1
    echo '# changed' >>"$H/$changed"
    check "uninstall, changed $changed" code 0 uninstall
    check '  service stopped' absent "$STATE/active"
    check '  service disabled' absent "$STATE/enabled"
    check '  the file stays and is named' said "$H/$changed"
    check '  does not claim that all is removed' silent 'Diktilo was removed.'
    check '  the file is there' test -e "$H/$changed"
done

fresh
install --yes >/dev/null 2>&1
touch "$STATE/stuck"
check 'uninstall, the service does not stop' code 1 uninstall
check '  nothing removed' test -e "$H/.local/bin/diktilo"

fresh
install --yes >/dev/null 2>&1
mkdir -p "$H/.config/systemd/user/graphical-session.target.wants" "$H/.local/share/diktilo/nagrania"
ln -s ../diktilo.service "$H/.config/systemd/user/graphical-session.target.wants/diktilo.service"
touch "$STATE/no-bus"
check 'uninstall --purge without systemd' code 0 uninstall --purge
check '  no autostart link' absent "$H/.config/systemd/user/graphical-session.target.wants/diktilo.service"
check '  recordings gone' absent "$H/.local/share/diktilo"

fresh
touch "$STATE/crashes"
check 'install, the service stops at once' code 1 install --yes
check '  no false success' silent 'The service is running'
check '  shows the reason' said 'last message of the service'

fresh
mkdir -p "$H/.local/bin"
echo other >"$H/.local/bin/diktilo"
check 'install over another installation' code 3 install --yes
check '  it is not touched' grep -qx other "$H/.local/bin/diktilo"
check 'install, damaged package' code 1 env HOME="$H" PATH="$T/stub:$PATH" bash -c 'cp -r "$1" "$2" && echo x >>"$2/VERSION" && bash "$2/install.sh" --take-over' _ "$P" "$T/damaged"

if command -v systemd-analyze >/dev/null; then
    mkdir -p "$T/unit" && sed 's#%h/.local/bin/diktilo#/bin/true#' "$ROOT/packaging/deck/diktilo.service" >"$T/unit/diktilo.service"
    check 'unit: known options only' bash -c '! systemd-analyze --user verify "$1" 2>&1 | grep -F "$1" | grep -i "unknown\|failed to parse"' _ "$T/unit/diktilo.service"
fi
[ "$failed" = 0 ] && echo "test-packaging: ok"
exit "$failed"
