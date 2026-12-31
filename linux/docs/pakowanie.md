# Pakowanie i wydawanie klienta Linux / Steam Deck

Są dwie osobne drogi. Różnią się tym, co jest wkompilowane, i nie wolno ich mieszać.

| | Publiczna paczka | Prywatne wydanie autora |
|---|---|---|
| Zawartość | usługa `diktilo` + `whisper-server` | usługa `diktilo` + okno `diktilo-okno` |
| Wbudowany adres serwera | brak, pyta `diktilo setup` | z `scripts/private-env.sh` |
| Budowanie | `scripts/build-public.sh` | `scripts/build-release-x86_64.sh`, `scripts/build-tauri-x86_64.sh` |
| Pakowanie | `scripts/package-deck.sh` | `scripts/publish-deck.sh` |
| Instalacja | `install.sh` z paczki | Butiko |

`scripts/private-env.sh` i `scripts/publish-deck.sh` nie wchodzą do publicznych źródeł. `publish-deck.sh` odmawia,
gdy binarek nie ma prywatnych ustawień.

## Publiczna paczka

1. Podbij wersję: `Cargo.toml`, `Cargo.lock`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `VERSION`.
2. `scripts/build-public.sh` na macOS albo Linuksie (zig, cmake, ninja, glslc, nagłówki Vulkana, Rust z celem
   `x86_64-unknown-linux-musl`, `cargo-zigbuild`). Wynik: `dist/public/`.
   * `diktilo` jest statyczny (musl).
   * `whisper-server` (whisper.cpp w przypiętej wersji, CPU + Vulkan) potrzebuje glibc ≥ 2.34 i systemowego
     `libvulkan.so.1`. Przy budowaniu zamiast niego jest atrapa z samymi nazwami funkcji.
3. Commit, potem `scripts/package-deck.sh` na Linuksie (GNU tar). Wynik w `dist/release/`: paczka
   `diktilo-deck-<wersja>-x86_64.tar.gz`, źródła `diktilo-linux-<wersja>-source.tar.gz` i ich sumy `.sha256`.
4. `scripts/check-private.sh` sprawdza paczkę i źródła: prywatny adres, nazwa hosta, katalog domowy albo klucz
   przerywa pakowanie. `package-deck.sh` uruchamia go sam.
5. Wydanie na GitHubie: osobny tag `linux-v<wersja>` i `gh release create … --latest=false`, bo link do pobrania
   aplikacji na macOS prowadzi do `releases/latest`.

## Instalator (`packaging/deck/`)

Bez roota; pliki trafiają do `~/.local/bin/diktilo`, `~/.local/lib/diktilo/` i
`~/.config/systemd/user/diktilo.service`. `MANIFEST` w `~/.local/lib/diktilo/` zapisuje ich sumy.

* Diktilo z innego źródła (bez `MANIFEST`) nie jest ruszane: kod wyjścia 3, chyba że podano `--take-over`.
* Istniejący `config.toml` zostaje bez zmian. `diktilo setup` sprawdza wtedy tylko, czy jest model.
* Kody wyjścia: 0 gotowe, 1 błąd, 2 złe opcje, 3 inna instalacja, 4 pliki są, ale ustawień nie dokończono.
* `uninstall.sh` usuwa tylko pliki niezmienione od instalacji. Ustawienia i historię kasuje `--purge`, a modelu nie
  kasuje nigdy, bo leży we wspólnym cache Hugging Face.

`scripts/install-deck.sh` to starsza droga dla programistów: buduje usługę ze źródeł, bez `whisper-server`.
