#!/usr/bin/env bash
# deck-probe.sh — diagnostyka środowiska Steam Deck / SteamOS pod klienta Diktilo.
# Bez roota, bez instalowania pakietów. Wynik: Markdown na stdout.
# Użycie: bash linux/scripts/deck-probe.sh [--out PLIK]
set -u

OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --out) OUT="${2:-}"; shift 2 || shift ;;
    --out=*) OUT="${1#--out=}"; shift ;;
    -h|--help) echo "Użycie: $0 [--out PLIK]"; exit 0 ;;
    *) echo "Nieznana opcja: $1" >&2; exit 2 ;;
  esac
done

if [ -n "$OUT" ]; then
  exec > >(tee "$OUT")
fi

have() { command -v "$1" >/dev/null 2>&1; }

# run <narzędzie> <polecenie...> — wykonuje polecenie albo drukuje "brak: <narzędzie>".
run() {
  local tool="$1"; shift
  if have "$tool"; then
    echo '```'
    "$@" 2>&1 | head -n 80 || true
    echo '```'
  else
    echo "brak: $tool"
  fi
}

section() { printf '\n## %s\n\n' "$1"; }

echo "# deck-probe"
echo
echo "- data: $(date -Is 2>/dev/null || date)"
echo "- host: $(hostname 2>/dev/null || echo '?')"
echo "- użytkownik: $(id -un 2>/dev/null || echo '?')"

section "System"
echo "/etc/os-release:"
if [ -r /etc/os-release ]; then
  echo '```'; cat /etc/os-release; echo '```'
else
  echo "brak: /etc/os-release"
fi
echo "uname -a:"
run uname uname -a
echo "steamos-readonly status:"
run steamos-readonly steamos-readonly status

section "Sesja"
echo "- XDG_SESSION_TYPE: ${XDG_SESSION_TYPE:-<nieustawione>}"
echo "- XDG_CURRENT_DESKTOP: ${XDG_CURRENT_DESKTOP:-<nieustawione>}"
echo "- WAYLAND_DISPLAY: ${WAYLAND_DISPLAY:-<nieustawione>}"
echo "- DISPLAY: ${DISPLAY:-<nieustawione>}"
echo "- plasmashell --version:"
run plasmashell plasmashell --version
if have pgrep; then
  if pgrep -x gamescope >/dev/null 2>&1 || pgrep -x gamescope-wl >/dev/null 2>&1; then
    echo "- gamescope: działa"
  else
    echo "- gamescope: nie działa"
  fi
else
  echo "- gamescope: brak: pgrep"
fi

section "Audio"
echo "pipewire:"
if have pgrep; then
  if pgrep -x pipewire >/dev/null 2>&1; then echo "- PipeWire: działa"; else echo "- PipeWire: nie działa"; fi
else
  echo "brak: pgrep"
fi
echo "wpctl status:"
run wpctl wpctl status
echo "pw-cli info 0:"
run pw-cli pw-cli info 0
echo "pactl info:"
run pactl pactl info
echo "pactl list short sources:"
run pactl pactl list short sources

section "Narzędzia"
for t in wtype xdotool ydotool wl-copy wl-paste xclip notify-send flatpak cargo; do
  p="$(command -v "$t" 2>/dev/null || true)"
  if [ -n "$p" ]; then echo "- $t: $p"; else echo "- $t: brak: $t"; fi
done

section "Uprawnienia"
echo "id:"
run id id
if have id; then
  if id -nG 2>/dev/null | tr ' ' '\n' | grep -qx input; then
    echo "- grupa input: TAK"
  else
    echo "- grupa input: NIE"
  fi
fi
echo "ls -l /dev/uinput:"
if [ -e /dev/uinput ]; then
  ls -l /dev/uinput 2>&1
  if [ -w /dev/uinput ]; then echo "- /dev/uinput zapisywalny: TAK"; else echo "- /dev/uinput zapisywalny: NIE"; fi
else
  echo "brak: /dev/uinput"
fi
echo "/dev/input/event*:"
total=0; readable=0
for f in /dev/input/event*; do
  [ -e "$f" ] || continue
  total=$((total + 1))
  [ -r "$f" ] && readable=$((readable + 1))
done
if [ "$total" -eq 0 ]; then
  echo "brak: /dev/input/event*"
else
  echo "- urządzeń: $total, czytelnych dla bieżącego użytkownika: $readable"
fi

section "Portal GlobalShortcuts"
echo "xdg-desktop-portal --version:"
if have xdg-desktop-portal; then
  run xdg-desktop-portal xdg-desktop-portal --version
else
  # Na Linuksie bywa poza PATH (libexec).
  found=""
  for p in /usr/libexec/xdg-desktop-portal /usr/lib/xdg-desktop-portal /usr/lib/x86_64-linux-gnu/xdg-desktop-portal; do
    if [ -x "$p" ]; then found="$p"; break; fi
  done
  if [ -n "$found" ]; then
    echo '```'; "$found" --version 2>&1 | head -n 5 || true; echo '```'
  else
    echo "brak: xdg-desktop-portal"
  fi
fi
echo "gdbus introspect (org.freedesktop.portal.Desktop):"
if have gdbus; then
  intro="$(timeout 10 gdbus introspect --session --dest org.freedesktop.portal.Desktop \
    --object-path /org/freedesktop/portal/desktop 2>&1 || true)"
  if printf '%s' "$intro" | grep -q 'org.freedesktop.portal.GlobalShortcuts'; then
    echo "- interfejs org.freedesktop.portal.GlobalShortcuts: JEST"
    printf '%s\n' "$intro" | grep -A8 'interface org.freedesktop.portal.GlobalShortcuts' \
      | grep -i 'version' | head -n 3 || true
  elif printf '%s' "$intro" | grep -q 'interface org.freedesktop.portal'; then
    echo "- interfejs org.freedesktop.portal.GlobalShortcuts: BRAK (portal działa, lista interfejsów poniżej)"
    printf '%s\n' "$intro" | grep -o 'interface org\.freedesktop\.portal\.[A-Za-z]*' | head -n 40
  else
    echo "- portal niedostępny (introspekcja nieudana):"
    echo '```'; printf '%s\n' "$intro" | head -n 5; echo '```'
  fi
else
  echo "brak: gdbus"
fi

section "Sieć (speaches)"
if have curl; then
  code="$(curl -m5 -s -o /dev/null -w '%{http_code}' http://100.64.0.10:8000/v1/models 2>/dev/null || true)"
  [ -z "$code" ] && code="000"
  echo "- http://100.64.0.10:8000/v1/models: HTTP $code"
else
  echo "brak: curl"
fi

echo
echo "_Koniec deck-probe._"
