#!/usr/bin/env bash
# Install Diktilo on SteamOS (Steam Deck) without root and without pacman (TASK-44).
# Everything lands in $HOME. Idempotent; never overwrites the user's configuration.
#
# Usage: bash scripts/install-deck.sh [--dry-run] [--enable-service] [--install-rust] [--uninstall]
set -euo pipefail

DRY=0 ENABLE=0 INSTALL_RUST=0 UNINSTALL=0
usage() {
    cat <<'U'
Użycie: bash scripts/install-deck.sh [opcje]
  --dry-run         pokaż co zostałoby zrobione, niczego nie zapisuj
  --enable-service  po instalacji włącz i uruchom usługę (systemctl --user enable --now)
  --install-rust    jeśli brak cargo: zainstaluj rustup do ~/.cargo (tylko przy budowie ze źródeł)
  --uninstall       usuń binarek, unit i .desktop (konfiguracja zostaje)
  -h, --help        ta pomoc
U
}
for a in "$@"; do
    case "$a" in
        --dry-run) DRY=1 ;;
        --enable-service) ENABLE=1 ;;
        --install-rust) INSTALL_RUST=1 ;;
        --uninstall) UNINSTALL=1 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Nieznana opcja: $a" >&2; usage >&2; exit 2 ;;
    esac
done

SRC_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
BIN_DIR="$HOME/.local/bin"
BIN="$BIN_DIR/diktilo"
CONF_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/diktilo"
CONF="$CONF_DIR/config.toml"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
UNIT="$UNIT_DIR/diktilo.service"
APP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
DESKTOP="$APP_DIR/diktilo.desktop"

say() { printf '%s\n' "$*"; }
run() { # run it or (in --dry-run) only print it
    if [ "$DRY" = 1 ]; then say "[dry-run] $*"; else "$@"; fi
}

if [ "$UNINSTALL" = 1 ]; then
    if command -v systemctl >/dev/null 2>&1 && [ "$DRY" = 0 ]; then
        systemctl --user disable --now diktilo.service >/dev/null 2>&1 || true
    fi
    for f in "$BIN" "$UNIT" "$DESKTOP"; do
        if [ -e "$f" ]; then run rm -f -- "$f"; say "Usunięto: $f"; else say "Brak (pomijam): $f"; fi
    done
    if command -v systemctl >/dev/null 2>&1 && [ "$DRY" = 0 ]; then
        systemctl --user daemon-reload >/dev/null 2>&1 || true
    fi
    say "Konfiguracja zostaje: $CONF"
    exit 0
fi

# (a) binary: $DIKTILO_BIN, a ready one next to the script / in the package, or a build from source
CANDIDATES=("${DIKTILO_BIN:-}" "$SRC_DIR/diktilo" "$SRC_DIR/scripts/diktilo" "$SRC_DIR/dist/diktilo-x86_64-linux-musl")
READY=""
for c in "${CANDIDATES[@]}"; do
    [ -n "$c" ] || continue
    if [ -f "$c" ] && [ -x "$c" ]; then READY="$c"; break; fi
done
if [ -z "$READY" ]; then
    if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
        export PATH="$HOME/.cargo/bin:$PATH"
    fi
    if ! command -v cargo >/dev/null 2>&1; then
        if [ "$INSTALL_RUST" = 1 ]; then
            say "Instaluję rustup do ~/.cargo (--install-rust)..."
            if [ "$DRY" = 1 ]; then
                say "[dry-run] curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal"
            else
                command -v curl >/dev/null 2>&1 || { echo "Brak curl — nie mogę pobrać rustup." >&2; exit 1; }
                curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
                export PATH="$HOME/.cargo/bin:$PATH"
            fi
        else
            cat >&2 <<'M'
Brak gotowego binarka (./diktilo) i brak cargo.
Opcje:
  1) uruchom ponownie z --install-rust (instaluje rustup do ~/.cargo, bez roota),
  2) albo dostarcz gotowy binarek x86_64 jako ./diktilo obok tego skryptu
     (zob. scripts/build-release-x86_64.sh na innej maszynie).
Uwaga: kompilacja wymaga też kompilatora C (gcc/cc); na SteamOS bywa go brak
— wtedy użyj gotowego binarka.
M
            exit 1
        fi
    fi
    say "Buduję ze źródeł: cargo build --release -p diktilo-cli (kilka minut)..."
    if [ "$DRY" = 1 ]; then
        say "[dry-run] (cd $SRC_DIR && cargo build --release -p diktilo-cli)"
        READY="$SRC_DIR/target/release/diktilo"
    else
        (cd "$SRC_DIR" && cargo build --release -p diktilo-cli)
        READY="$SRC_DIR/target/release/diktilo"
    fi
else
    say "Używam gotowego binarka: $READY"
fi

# (b) binary -> ~/.local/bin/diktilo (atomically: copy + mv, safe when the service is running)
run mkdir -p -- "$BIN_DIR"
if [ "$DRY" = 1 ]; then
    say "[dry-run] install -m 755 $READY $BIN"
else
    install -m 755 "$READY" "$BIN.new"
    mv -f -- "$BIN.new" "$BIN"
fi
say "Binarek: $BIN"

# (c) configuration — only when it does not exist
EXAMPLE="$SRC_DIR/docs/config.example.toml"
if [ -e "$CONF" ]; then
    say "Konfiguracja już istnieje — nie ruszam: $CONF"
elif [ -f "$EXAMPLE" ]; then
    run mkdir -p -- "$CONF_DIR"
    run cp -- "$EXAMPLE" "$CONF"
    run chmod 600 -- "$CONF" # may contain an API key
    say "Skopiowano przykładową konfigurację: $CONF"
else
    say "UWAGA: brak $EXAMPLE — pomijam tworzenie konfiguracji."
fi

# (d) systemd user unit (NOT enabled without --enable-service)
# NOTE: on the Deck a DIFFERENT daemon with a similar name also runs — diktilo-deck
# (Python; voice-over in ludilo, sources in ~/aparati/steamdeck/diktilo-deck),
# unit diktilo-deck.service. It is not this program. On 2026-10-07 this installer
# overwrote its unit (then still diktilo.service) and ludilo's voice-over
# stopped working (ludilo TASK-24). Do not write a unit here under the name
# diktilo-deck.service and do not silently overwrite someone else's diktilo.service.
run mkdir -p -- "$UNIT_DIR"
if [ -f "$UNIT" ] && grep -q 'diktilo\.py' "$UNIT"; then
    say "UWAGA: $UNIT uruchamia demona Pythona (diktilo.py = diktilo-deck, komentarz głosowy ludilo)."
    say "       Nadpisanie wyłączy komentarz głosowy w ludilo. Przerwij (Ctrl-C), jeśli go używasz:"
    say "       zainstaluj najpierw diktilo-deck pod nazwą diktilo-deck.service (aparati/steamdeck/diktilo-deck/install.sh)."
    if [ -t 0 ] && [ "$DRY" = 0 ]; then sleep 5; fi
fi
if [ "$DRY" = 1 ]; then
    say "[dry-run] zapis $UNIT"
else
    cat >"$UNIT" <<'U'
# Diktilo — user service. It must start with the graphical session: the
# GlobalShortcuts portal (D-Bus) and pasting (Wayland/X11) work only in it.
[Unit]
Description=Diktilo — dyktowanie push-to-talk
After=graphical-session.target
PartOf=graphical-session.target

[Service]
ExecStart=%h/.local/bin/diktilo run
Restart=on-failure
RestartSec=3
# After SIGTERM the daemon finishes the queue for ≤ 30 s (DEFAULT_SHUTDOWN_GRACE), then saves
# unfinished recordings to ~/.local/state/diktilo — the stop limit must be larger.
TimeoutStopSec=45

[Install]
# graphical-session.target, not default.target: PartOf stops the service on every closing of the graphical
# session (Steam restart, game/desktop mode change), and default.target does not start it back
# — dictation stayed silent until a manual `systemctl --user start`.
WantedBy=graphical-session.target
U
fi
say "Jednostka: $UNIT"

# (e) application menu entry (without an icon)
run mkdir -p -- "$APP_DIR"
if [ "$DRY" = 1 ]; then
    say "[dry-run] zapis $DESKTOP"
else
    cat >"$DESKTOP" <<D
[Desktop Entry]
Type=Application
Name=Diktilo
Comment=Dyktowanie push-to-talk (speaches + LLM)
Exec=$BIN run
Terminal=true
Categories=Utility;AudioVideo;
D
fi
say "Wpis menu: $DESKTOP"

if [ "$DRY" = 0 ] && command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload >/dev/null 2>&1 || say "(systemctl --user daemon-reload nie powiódł się — poza sesją użytkownika; pomijam)"
fi

if [ "$ENABLE" = 1 ]; then
    if [ "$DRY" = 1 ]; then
        say "[dry-run] systemctl --user enable --now diktilo.service"
    else
        systemctl --user enable --now diktilo.service
        say "Usługa włączona i uruchomiona."
    fi
fi

# (f) check of helper tools
say ""
say "=== Narzędzia pomocnicze ==="
MISSING=0
have() { command -v "$1" >/dev/null 2>&1; }
check_any() { # description, tools...
    local desc=$1; shift
    local found=""
    for t in "$@"; do if have "$t"; then found="$t"; break; fi; done
    if [ -n "$found" ]; then say "  OK     $desc: $found"; else say "  BRAK   $desc (jedno z: $*)"; MISSING=1; fi
}
check_any "nagrywanie" pw-record parec arecord
check_any "schowek Wayland (KDE Wayland)" wl-copy
check_any "pisanie Wayland" wtype ydotool
check_any "schowek X11" xclip xsel
check_any "pisanie X11" xdotool ydotool
check_any "powiadomienia" notify-send
say "(Wystarczy zestaw dla Twojej sesji: Wayland = wl-copy + wtype/ydotool; X11 = xclip + xdotool/ydotool.)"
if [ "$MISSING" = 1 ]; then
    cat <<'M'

Jak dostarczyć brakujące narzędzia na SteamOS BEZ zmiany systemu (nigdy nie robię tego za Ciebie):
  - pw-record / notify-send zwykle są w SteamOS od początku,
  - pojedyncze binarki (wl-clipboard, wtype, xdotool, ydotool) wrzuć do ~/.local/bin
    (np. zbudowane statycznie na innej maszynie) i upewnij się, że ~/.local/bin jest w PATH,
  - albo uruchom je w kontenerze (distrobox) / przez Flatpak, jeśli masz taki przepływ,
  - OSTATECZNOŚĆ: `sudo steamos-readonly disable` + pacman — aktualizacje SteamOS to cofają.
M
fi

case ":$PATH:" in *":$BIN_DIR:"*) ;; *) say ""; say "UWAGA: $BIN_DIR nie jest w PATH (dodaj do ~/.bashrc: export PATH=\"\$HOME/.local/bin:\$PATH\")." ;; esac

cat <<M

=== Kroki ręczne ===
 1. Edytuj $CONF — ustaw speaches_url, llm_endpoint i llm_api_key.
 2. Backend skrótu evdev (tylko gdy portal GlobalShortcuts nie działa):
      sudo usermod -aG input deck   # then log out and log in again
 3. Test mikrofonu:  diktilo record-test 5
 4. Test demona:     diktilo run   (trzymaj F9, mów, puść)
 5. Autostart:       bash scripts/install-deck.sh --enable-service
    (usługa startuje z sesją graficzną; logi: journalctl --user -u diktilo -f)
 6. Skrót na kontrolerze: zob. README.md (Steam Input).
 Wersja: $("$BIN" --version 2>/dev/null || echo "?")
M
