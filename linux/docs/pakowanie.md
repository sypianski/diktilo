# Pakowanie i instalacja na SteamOS (TASK-44)

## Cross-kompilacja x86_64 z VPS (aarch64) — WYKONALNA, bez roota

Sprawdzone 2026-10-07 na my-vps (Ubuntu aarch64), wersja crate 0.2.2.

* `rustup target add x86_64-unknown-linux-musl` — instalacja do `~/.rustup`, bez roota.
* Brak zig / `x86_64-linux-gnu-gcc` / `musl-gcc`, ale jest `clang` (cel x86_64 jest
  wbudowany) i `rust-lld` (dostarczany z toolchainem Rusta) — wystarczą.
* Jedyny crate z kodem C to `ring` (rustls). Nagłówków libc dla celu nie ma, ale `ring`
  wspiera `-DRING_CORE_NOSTDLIBINC=1`; do tego `-ffreestanding -nostdinc -isystem <clang resource-dir>/include`.
* Wynik: `ELF 64-bit LSB pie executable, x86-64, static-pie linked` — w pełni statyczny,
  nie zależy od glibc/libssl SteamOS. Uruchomiony pod `qemu-x86_64-static`:
  `diktilo --version` -> `diktilo 0.2.2`.
* Pierwszy build wymaga sieci (pobranie crate'ów dla celu); kolejne mogą być `--offline`.

Odtwarzalnie: `bash scripts/build-release-x86_64.sh` -> `dist/diktilo-x86_64-linux-musl` (+ `.sha256`).
Od TASK-47 `linux/` to workspace — skrypt buduje tylko `-p diktilo-cli` (binarek `diktilo`, rdzeń `crates/diktilo-core`).

Ograniczenia: binarek nie był uruchomiony na prawdziwym x86_64 / SteamOS (tylko emulacja
qemu-user, bez audio/D-Bus/Wayland). Funkcjonalnie (mikrofon, portal, wklejanie) weryfikuje się dopiero na Decku.
Binarek nie zawiera narzędzi pomocniczych (`wl-copy`, `wtype`, `pw-record`…) — to osobne programy.

## Dwie ścieżki dostarczenia

1. **Gotowy binarek (zalecane)** — zbudowany na VPS jak wyżej; na Decku nie jest potrzebny
   Rust ani kompilator C. Paczka: skopiuj `diktilo-x86_64-linux-musl` jako `./diktilo`
   obok `scripts/` rozpakowanego źródła (albo ustaw `DIKTILO_BIN=/ścieżka/do/binarka`).
2. **Budowa ze źródeł na Decku** — `scripts/install-deck.sh` użyje `cargo` (jeśli brak:
   `--install-rust` instaluje rustup do `~/.cargo`). Wymaga kompilatora C (`cc`) —
   na SteamOS z niezmienialnym rootfs może go brakować; wtedy ścieżka 1.

## Skrypty

| Skrypt | Do czego |
|---|---|
| `scripts/build-release-x86_64.sh` | cross-build statycznego binarka x86_64 (na VPS) |
| `scripts/make-source-tarball.sh` | `dist/diktilo-linux-<wersja>.tar.gz` z `git archive` (tylko pliki śledzone — commit przed użyciem) + SHA256 |
| `scripts/install-deck.sh` | instalacja w `$HOME` (bez roota): binarek, config (nie nadpisuje), unit systemd użytkownika, `.desktop`; `--dry-run`, `--enable-service`, `--install-rust`, `--uninstall` |

## Weryfikacja w symulacji (bez Decka)

`HOME=$(mktemp -d)` + `DIKTILO_BIN=…`: pliki trafiają do `~/.local/bin`, `~/.config/diktilo`,
`~/.config/systemd/user`, `~/.local/share/applications`; drugi przebieg nie rusza istniejącego
configu; `--uninstall` usuwa binarek/unit/.desktop, config zostaje; `--dry-run` niczego nie zapisuje.
**Nie zweryfikowano na prawdziwym SteamOS** (AC1 czeka na Decka).
