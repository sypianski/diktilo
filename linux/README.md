# Diktilo dla Linuksa (Steam Deck)

Klient dyktowania push-to-talk dla Steam Decka (Rust): skrót/przycisk -> nagranie ->
speaches (Whisper) -> LLM -> wklejenie tekstu do aktywnego okna. Szczegóły techniczne: `CLAUDE.md`,
pakowanie: `docs/pakowanie.md`.

**Zakres v1: tylko Desktop Mode (KDE Plasma).** Instalacja jest w całości w `$HOME`,
bez roota i bez `pacman`.

## 1. Dostarczenie paczki na Decka

Repo `linux/` nie ma jeszcze remote'a, więc `git pull` na Decku nie działa. Na komputerze z kodem:

```bash
bash scripts/make-source-tarball.sh          # dist/diktilo-linux-<wersja>.tar.gz + .sha256
bash scripts/build-release-x86_64.sh         # opcjonalnie: gotowy binarek dist/diktilo-x86_64-linux-musl
```

Przenieś na Decka (Desktop Mode) jednym ze sposobów:

* `scp` przez Tailscale: `scp dist/diktilo-linux-*.tar.gz deck@<ip-tailscale>:~/` (na Decku musi działać `sshd`);
* pendrive / karta SD;
* inny sposób przesyłania plików, jaki masz (np. Warehouse/Flatpak do wygodnego kopiowania — opcjonalnie).

Na Decku (Konsole):

```bash
cd ~ && sha256sum -c diktilo-linux-*.tar.gz.sha256   # jeśli przeniosłeś też sumę
tar xzf diktilo-linux-*.tar.gz && cd diktilo-linux-*/
# jeśli masz gotowy binarek: skopiuj go tu jako ./diktilo (chmod +x)
```

## 2. Instalacja

```bash
bash scripts/install-deck.sh --dry-run   # podgląd
bash scripts/install-deck.sh
```

Skrypt: użyje `./diktilo` (albo zbuduje ze źródeł — `--install-rust`, jeśli brak `cargo`),
zainstaluje `~/.local/bin/diktilo`, utworzy `~/.config/diktilo/config.toml` **tylko jeśli nie istnieje**,
doda unit `~/.config/systemd/user/diktilo.service` (bez włączania) i wpis w menu aplikacji,
a na końcu wypisze brakujące narzędzia i kroki ręczne. Ponowne uruchomienie jest bezpieczne
(aktualizuje binarek, nie rusza configu). Usunięcie: `bash scripts/install-deck.sh --uninstall` (config zostaje).

Brakujące narzędzia (`wl-copy`, `wtype`/`ydotool`, `xclip`/`xdotool`, `notify-send`, `pw-record`) skrypt
tylko raportuje. Bez zmiany systemu: pojedyncze binarki w `~/.local/bin`, Flatpak/distrobox;
ostateczność: `sudo steamos-readonly disable` + `pacman` — aktualizacje SteamOS to cofają.

## 3. Konfiguracja

Edytuj `~/.config/diktilo/config.toml`: `speaches_url` (domyślnie serwer przez Tailscale),
`llm_endpoint`, `llm_api_key` (nie commituj!), `hotkey` (domyślnie `F9`), `hotkey_mode`
(`push_to_talk` / `toggle`). Podgląd: `diktilo run --print-config`.
Backend skrótu `evdev` (gdy portal GlobalShortcuts nie działa) wymaga:
`sudo usermod -aG input deck` + ponowne zalogowanie.

## 4. Pierwszy test

```bash
diktilo --version
diktilo record-test 5      # nagranie 5 s do /tmp/diktilo-test.wav — sprawdza mikrofon
diktilo run                # trzymaj F9, mów, puść -> tekst w aktywnym oknie
```

Autostart z sesją graficzną: `bash scripts/install-deck.sh --enable-service`
(logi: `journalctl --user -u diktilo -f`).

## 5. Skrót w Steam Input (przycisk kontrolera -> F9)

Cel: przycisk Decka (np. tylny L4/R4/L5/R5 albo trackpad) ma wysyłać klawisz zgodny z
`hotkey` w configu (domyślnie `F9`). Diktilo nasłuchuje klawisza, więc dla niego
naciśnięcie przycisku jest zwykłym F9.

Ogólny przepis (nazwy menu mogą różnić się między wersjami Steama — **nie mam tu pewności co do
dokładnych nazw, sprawdź na swoim Decku**):

1. Otwórz ustawienia kontrolera dla **układu Desktop** (to ten, który obowiązuje w Desktop Mode —
   w Steamie: Ustawienia kontrolera / „Controller settings” -> układ „Desktop”, edycja układu).
2. Wybierz przycisk (np. tylny L4) i przypisz mu **akcję klawiatury** (kategoria
   „Keyboard” / klawisze) -> **F9**. Dla push-to-talk przypisz zwykłe naciśnięcie
   (trzymanie = nagrywanie, puszczenie = koniec); dla `hotkey_mode = "toggle"` także wystarczy zwykłe naciśnięcie.
3. Zapisz układ i sprawdź w Desktop Mode (np. otwórz edytor tekstu, trzymaj przycisk, mów).

Alternatywa: zmień `hotkey` w configu na klawisz, który i tak zmapujesz.

**Ograniczenie:** w trybie Gaming (gamescope) globalny skrót i wklejanie tekstu do gry nie działają
tak jak w Desktop Mode (portal GlobalShortcuts i narzędzia wklejania zakładają sesję KDE).
W v1 docelowy jest wyłącznie Desktop Mode; zachowanie układu Desktop vs układu gry
(oraz to, czy Steam Input wstrzykuje klawisze do aplikacji spoza Steama w danym trybie) trzeba
zweryfikować na Decku — nie jest przetestowane.

## Budowanie i testy (dev)

```bash
cargo build && cargo test --workspace && cargo clippy --workspace --all-targets --examples
```
