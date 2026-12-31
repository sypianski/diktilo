# Diktilo dla Linuksa / Steam Decka

*[English](README.md)*

Dyktowanie na Steam Decku: stuknij **View**, mów, stuknij **View** jeszcze raz, a tekst wpisze się w pole, w którym
jesteś. Działa w trybie gry i w trybie pulpitu. Mowę rozpoznaje sam Deck (Whisper, na karcie graficznej) albo Twój
własny serwer. Nie trzeba zakładać żadnego konta.

## Instalacja na Steam Decku

Potrzebny jest SteamOS 3, około 900 MB wolnego miejsca i internet przy pierwszych ustawieniach. Bez `sudo` i bez
trybu dewelopera; aktualizacje SteamOS nie usuwają programu, bo wszystko leży w katalogu domowym.

1. Przejdź do trybu pulpitu (Steam → Zasilanie → Przełącz na pulpit) i otwórz **Konsole**.
2. Pobierz paczkę i jej sumę kontrolną ze
   [strony wydań](https://github.com/sypianski/diktilo/releases) (`diktilo-deck-…-x86_64.tar.gz` i `.sha256`),
   a potem (przy polskim SteamOS katalog pobranych plików to `~/Pobrane`):

   ```bash
   cd ~/Downloads
   sha256sum -c diktilo-deck-*-x86_64.tar.gz.sha256
   tar xzf diktilo-deck-*-x86_64.tar.gz
   cd diktilo-deck-*-x86_64/
   ./install.sh
   ```

3. Odpowiedz na trzy pytania: gdzie rozpoznawać mowę, który model pobrać i w jakim języku dyktujesz.
   - **Na tym urządzeniu**: nagrania nie opuszczają Decka. Model (574 MB) pobiera się raz z Hugging Face.
   - **Na moim serwerze**: podaj adres serwera zgodnego z OpenAI, na przykład
     [speaches](https://github.com/speaches-ai/speaches) w sieci domowej albo VPN.

Usługa rusza od razu i przy każdym starcie sesji.

## Używanie

Ustaw kursor w polu tekstowym, **stuknij View** (krócej niż 0,4 s), mów, **stuknij View** jeszcze raz. Pasek u góry
ekranu pokazuje, że Deck słucha, a potem tekst. Przytrzymanie View nic nie robi, więc w grach działa jak dotąd.

- Pierwsze dyktowanie po przerwie trwa kilka sekund dłużej, bo model musi się wczytać.
- W trybie pulpitu tekst wpisuje się tylko do okien X11 (XWayland).
- Gra, która traktuje litery jako sterowanie, dostanie je jako naciśnięcia klawiszy. Dyktuj tylko w polach tekstowych.
- Test mikrofonu: `diktilo record-test 5`. Test rozpoznawania: `diktilo transcribe /tmp/diktilo-test.wav`.
- Dziennik: `journalctl --user -u diktilo -f`.

Jeśli system nie znajduje `diktilo`, użyj pełnej ścieżki: `~/.local/bin/diktilo`.

## Ustawienia

`diktilo setup --force` zadaje pytania od nowa (stary plik zostaje jako kopia). Wszystkie ustawienia są w
`~/.config/diktilo/config.toml`, a ich opis w [config.example.toml](docs/config.example.toml); po zmianie uruchom
`systemctl --user restart diktilo`.

Poprawianie tekstu modelem językowym jest wyłączone. Żeby je włączyć, ustaw `llm_endpoint`, `llm_model` i
`llm_api_key`: rozpoznany tekst jest wtedy wysyłany pod ten adres.

## Aktualizacja i usuwanie

Aktualizacja: pobierz nową paczkę i uruchom jej `./install.sh`. Ustawienia i model zostają.

Usuwanie: `~/.local/lib/diktilo/uninstall.sh`. Ustawienia i historia zostają, `--purge` usuwa także je. Model zostaje
w `~/.cache/huggingface`, wspólnym z innymi programami, a skrypt wypisuje jego ścieżkę.

## Inny komputer z Linuksem

Ta sama paczka działa na Linuksie x86_64 z PipeWire, Vulkanem (`libvulkan.so.1`) i glibc 2.34 albo nowszym. Domyślny
skrót to tam przytrzymanie **F9**. Odczyt klawiatury wymaga portalu GlobalShortcuts (KDE, GNOME) albo grupy `input`,
a wpisywanie tekstu `xdotool` (X11) lub `wtype` / `ydotool` (Wayland).

## Budowanie

```bash
cargo test --workspace
scripts/build-public.sh     # diktilo + whisper-server dla x86_64 (macOS albo Linux; zig, cmake, ninja, glslc)
scripts/package-deck.sh     # dist/release/*.tar.gz + SHA-256
```

Okno (`src-tauri/`) to osobny program i nie wchodzi do paczki.

## Licencja

GPL-3.0, jak reszta Diktilo: część tego klienta to przeniesiony kod z aplikacji na macOS, forka
[VoiceInk](https://github.com/Beingpax/VoiceInk). Licencje dołączonych programów: `THIRD-PARTY-NOTICES.txt` w paczce.
