# Wynik z Decka — DO UZUPEŁNIENIA

Szablon: wynik diagnostyki środowiska Steam Decka (TASK-36). Nie zawiera jeszcze
danych z prawdziwego urządzenia.

## Instrukcja

1. Na Decku (tryb Desktop, terminal Konsole), w katalogu repo `diktilo`:

   ```bash
   bash linux/scripts/deck-probe.sh --out deck-probe-result.md
   ```

   Skrypt nie wymaga roota i niczego nie instaluje. Brakujące narzędzia są
   raportowane jako `brak: <narzędzie>`.

2. Wklej zawartość `deck-probe-result.md` poniżej, w sekcji „Wynik".
3. (Opcjonalnie) uruchom drugi raz w trybie Gaming (np. z poziomu Steam jako
   non-Steam shortcut), żeby porównać typ sesji i gamescope.

## Wynik

<!-- WKLEJ TU ZAWARTOŚĆ deck-probe-result.md -->

## Wnioski (po uzupełnieniu)

- Sesja (Wayland/X11), KDE:
- PipeWire:
- Portal GlobalShortcuts dostępny:
- Dostęp do /dev/uinput i /dev/input/event*:
- Narzędzia wklejania (wtype/ydotool/wl-clipboard/xclip):
- Dostęp do speaches (HTTP):
