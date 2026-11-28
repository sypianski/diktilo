# Budowanie okna Tauri v2 dla Steam Decka (TASK-46)

Spike z 2026-10-07. Cel: binarek okna Tauri v2 (`src-tauri/`) na **x86_64 / SteamOS**,
budowany z VPS my-vps (**aarch64**, Ubuntu 24.04, bez roota). Wszystkie tezy
poniżej mają dowód — polecenie i jego wynik. Gdzie dowodu brak, jest to napisane.

## TL;DR

* **Rekomendacja:** natywny cross-build w kontenerze **arm64** Debian bookworm z
  multiarch `amd64` (ścieżka 5, `scripts/build-tauri-x86_64.sh`). rustc działa natywnie,
  linkuje `x86_64-linux-gnu-gcc` z bibliotekami `libwebkit2gtk-4.1-dev:amd64`. Bez qemu.
* **Działa:** `src-tauri/target/x86_64-unknown-linux-gnu/release/diktilo-okno` —
  ELF x86-64, 7,3 MB, wymaga glibc ≤ 2.34. Zimny build 144 s, po zmianie `main.rs` 31 s.
* **Nie działa:** `docker --platform linux/amd64` (qemu 8.2) — rustc i nasz binarek
  padają z `QEMU internal SIGSEGV`. Na Macu nie ma Dockera. Deck był offline.
* **Otwarte:** pełny AppImage z dołączonymi bibliotekami nie powstał cross
  (linuxdeploy woła `ldd`, a ten nie czyta ELF-ów x86_64 na arm64). Powstał „chudy”
  AppImage x86_64 (3,5 MB) — sam binarek, korzysta z WebKitGTK systemu. Czy SteamOS
  ma `webkit2gtk-4.1`, trzeba sprawdzić na Decku (sekcja „Do sprawdzenia na Decku”).
* **Uruchomienie okna nie zostało sprawdzone nigdzie** — VPS nie umie odpalić tego
  binarka (qemu), a Deck był offline. Pierwszy test „hello window” musi być na Decku.

## Stan wyjściowy (dowody)

| Fakt | Polecenie | Wynik |
|---|---|---|
| Wolne miejsce przed spike'iem | `df -h /` | 12 GB wolne (97% zajęte) |
| binfmt qemu-x86_64 jest | `cat /proc/sys/fs/binfmt_misc/qemu-x86_64` | `enabled`, interpreter `/usr/libexec/qemu-binfmt/x86_64-binfmt-P`, flagi `POF` |
| Wersja qemu | `dpkg -l qemu-user-static` | `1:8.2.2+ds-0ubuntu1.16` |
| VPS **ma** nagłówki WebKitGTK/GTK, ale arm64 | `pkg-config --modversion webkit2gtk-4.1 gtk+-3.0` | `2.52.6`, `3.24.41` (pakiety `:arm64`) |
| Rust na VPS | `rustup show` | stable aarch64; dodany cel `x86_64-unknown-linux-gnu` (`rustup target add`, ~30 MB w `~/.rustup`, bez roota) |
| Deck | `tailscale status \| grep steamdeck` | `offline, last seen 44m ago` (i 48 min później ponownie offline) |

Uwaga do opisu taska: VPS nie jest „bez nagłówków webkit2gtk” — ma je, tylko dla
aarch64. Dlatego Tauri buduje się tu natywnie dla aarch64 (tak powstał lokalny build
Butiko w `~/aparati/steamdeck/app-store`), ale to nie uruchomi się na Decku.

Precedens: **Butiko** (`~/aparati/steamdeck/app-store`, Tauri 2 na Decku jako
AppImage). Jego `CLAUDE.md` dokumentuje (2026-10-02): Docker+qemu na VPS segfaultuje
na rustc, AppImage x86_64 buduje GitHub Actions (`ubuntu-22.04`), a pod gamescope
WebKitGTK potrzebuje `WEBKIT_DISABLE_DMABUF_RENDERER=1` („inaczej czarne okno”).

## Porównanie ścieżek

### 1. Docker na VPS z `--platform linux/amd64` (qemu-user) — NIE DZIAŁA

Dowody:

```text
$ docker run --rm --platform linux/amd64 alpine uname -m
x86_64                                   # binfmt działa dla prostych programów
$ docker run --rm --platform linux/amd64 debian:bookworm-slim sh -c '/bin/true; ls --version'
rc=0 / ls (GNU coreutils) 9.1            # proste programy glibc też
$ docker run --rm rust:1-bookworm rustc -V      # obraz amd64 (pozostałość po Butiko)
x86_64-binfmt-P: QEMU internal SIGSEGV {code=MAPERR, addr=0x20}
Segmentation fault (core dumped)
```

Ten sam błąd (`addr=0x20`) przy uruchomieniu naszego `diktilo-okno` x86_64 pod qemu
w kontenerze z bibliotekami amd64 (rc=139). Wniosek: qemu 8.2.2 z Ubuntu 24.04 nie
udźwignie rustc ani programów GTK/WebKit — niezależnie od miejsca na dysku. Naprawa
wymagałaby nowszego qemu-user-static (pakiet systemowy → sudo, poza zakresem).
Nawet gdyby działało, emulacja kompilacji jest wg dokumentacji Tauri „extremely slow” [1].

* Miejsce: obraz wzorowany na `docker/Dockerfile` Butiko (ubuntu:22.04 + webkit-dev +
  node + rustup) ≈ 2,2 GB (`rust:1-bookworm` amd64 leżący na VPS ma 2,23 GB).
* Czas: nie do zmierzenia (rustc nie startuje).

### 2. Budowa na samym Decku — NIE SPRAWDZONO (Deck offline), wykonalne w teorii

Dowód stanu: `tailscale status` → `steamdeck … offline` przez cały spike, więc żadne
polecenie odczytu na Decku nie zostało wykonane.

Z dokumentacji: od SteamOS 3.5 **distrobox i podman są preinstalowane** i działają bez
konfiguracji; kontenery leżą w `$HOME`, więc przeżywają aktualizacje systemu [2][3].
Budowa wyglądałaby tak: `distrobox create -i debian:bookworm diktilo-build`, w środku
`apt install libwebkit2gtk-4.1-dev build-essential …` (root w kontenerze, nie na
hoście) + rustup, potem `cargo build --release` natywnie na x86_64.

* Plusy: natywnie x86_64, można od razu uruchomić okno i testować w gamescope.
* Minusy: Deck bywa offline; ~4–5 GB w `/home` (obraz + ~1,4 GB pakietów dev + toolchain
  + `target/` ~1 GB); kompilacja na 4 rdzeniach Zen 2 — szacunkowo 5–8 min zimno
  (VPS z 16 rdzeniami: 144 s; szacunek, nie pomiar). Rootfs SteamOS jest niezmienialny,
  więc nic poza `$HOME` (zgodne z PC-001 Butiko: „nic nie buduj na Decku”).
* Wynik budowy w distroboksie nadal potrzebuje WebKitGTK na hoście albo dołączonych
  bibliotek — problem dostarczenia (pkt 4) zostaje.

### 3. Budowa na Macu (`ssh mac`) — NIE DZIAŁA (brak silnika kontenerów)

```text
$ ssh mac bash -ls   # login shell to fish
uname -m → arm64; sw_vers → 26.5.2
/usr/local/bin/docker -> /Applications/Docker.app/Contents/Resources/bin/docker
ls -d /Applications/*ocker*  → brak (Docker.app usunięty, symlink wisi)
docker info → "No such file or directory"
colima / podman / orb / limactl / nerdctl / qemu-system-x86_64 → brak
df -h /System/Volumes/Data → 23 GB wolne (95% zajęte)
8 rdzeni, 16 GB RAM; rustc/cargo w ~/.cargo/bin
```

Mac jest arm64, więc nawet po zainstalowaniu Dockera/Colimy dostalibyśmy maszynę
linux/arm64 — czyli dokładnie to, co już jest na VPS (ścieżka 5 działałaby tak samo).
Jedyny zysk to emulacja x86_64 przez Rosettę w Docker Desktop zamiast qemu — niesprawdzone.
Instalacja Dockera to zmiana na Macu (poza zakresem; tylko odczyt).

### 4. GitHub Actions (`ubuntu-22.04`, x86_64) — TYLKO OPIS (to publikacja)

Działa w Butiko (`.github/workflows/build.yml`: apt webkit-dev → `npm run build` →
`actions/upload-artifact`, pobranie `gh run download`). Natywny runner x86_64, pełny
AppImage z bibliotekami przez linuxdeploy, glibc 2.35. Wymaga pushu repo `linux/` na
GitHub (dziś brak remote'a) — decyzja użytkownika; nie tworzono workflow.
Czas w Butiko nie jest zapisany; typowo kilka minut na runnerze z cache Rusta.

### 5. Natywny cross-build w kontenerze arm64 + multiarch amd64 — DZIAŁA (rekomendacja)

`scripts/build-tauri-x86_64.sh`. Obraz `diktilo-tauri-cross:bookworm` (Debian
bookworm-slim arm64) z `dpkg --add-architecture amd64` i pakietami
`gcc-x86-64-linux-gnu libc6-dev-amd64-cross libwebkit2gtk-4.1-dev:amd64
libgtk-3-dev:amd64 librsvg2-dev:amd64 libssl-dev:amd64 libayatana-appindicator3-dev:amd64`.
Toolchain Rusta i rejestr crate'ów montowane z `$HOME` hosta (obraz ma tylko apt),
kontener chodzi z UID hosta, `CARGO_INCREMENTAL=0`, `debug = 0`.

Jedna pułapka (dowód — pierwsza próba): `gobject-introspection:amd64` zależy od
`python3:amd64 (<3.12)`, czego multiarch bookworm nie rozwiąże („held broken packages”).
Do linkowania nie jest potrzebny, więc skrypt instaluje pustą atrapę tego pakietu
(`dpkg-deb --build`) — potem apt rozwiązał 557 pakietów.

Dowody:

```text
apt: 557 newly installed, Need to get 348 MB, After this operation 1427 MB
docker image ls → diktilo-tauri-cross:bookworm 1.9GB
cargo: Finished `release` profile [optimized] target(s) in 2m 16s   (czas skryptu 144 s)
file diktilo-okno → ELF 64-bit LSB pie executable, x86-64, dynamically linked,
                    interpreter /lib64/ld-linux-x86-64.so.2, stripped   (7 349 480 B)
readelf NEEDED → libwebkit2gtk-4.1.so.0 libjavascriptcoregtk-4.1.so.0 libsoup-3.0.so.0
                 libgtk-3.so.0 libgdk-3.so.0 libpango-1.0 libcairo(-gobject) libgdk_pixbuf-2.0
                 libgobject/glib/gio-2.0 libdbus-1 libgcc_s libm libc ld-linux-x86-64
objdump -T → najwyższy symbol GLIBC_2.34
po `touch src/main.rs`: Finished in 30.03s (skrypt 31 s)
du -sh src-tauri/target → 1,0–1,1 GB
```

Wersje w obrazie: `libwebkit2gtk-4.1-0:amd64 2.50.6-1~deb12u2`, `libgtk-3-0:amd64
3.24.38`, `libc6:amd64 2.36`, `gcc-x86-64-linux-gnu 12.2`. Tauri 2.12.1 (Cargo.lock).

### Forma dostarczenia: binarek / AppImage / Flatpak

| Forma | Dowód / źródło | Ocena dla diktilo |
|---|---|---|
| **Binarek + systemowy WebKitGTK** | binarek x86_64 zbudowany (wyżej); wymaga `libwebkit2gtk-4.1.so.0` na hoście | Najprostsze. Działa tylko, jeśli SteamOS ma `webkit2gtk-4.1` — **nie sprawdzone** (Deck offline). |
| **„Chudy” AppImage** (sam binarek) | `appimagetool-aarch64 --runtime-file runtime-x86_64` natywnie → `diktilo_0.0.1_x86_64.AppImage`, 3,5 MB, ELF x86-64 static-pie | Tylko opakowanie binarka — ta sama zależność od systemowego WebKitGTK. |
| **Pełny AppImage** (WebKitGTK w środku, 70+ MB [1]) | `cargo tauri build --bundles appimage` w kontenerze: linuxdeploy x86_64 startuje pod qemu, ale `linuxdeploy-plugin-appimage` pada (`exit code 6`, zrzut `QEMU … core`); po wyłączeniu tego pluginu linuxdeploy nie widzi zależności (`… is not linked dynamically` — woła arm64 `ldd`), a plugin gtk chce `dpkg-architecture` | Nie zbudowany na VPS. Do zrobienia: zebrać biblioteki bez uruchamiania ELF-ów (np. `lddtree --root` z pax-utils, który parsuje ELF obcej architektury) + `appimagetool` natywnie, albo GitHub Actions (ścieżka 4, sprawdzona w Butiko). Tak działa Butiko na Decku (PC-001 Butiko: „AppImage pakuje WebKitGTK, bo SteamOS jest immutable”). |
| **Flatpak** (`org.gnome.Platform` 46/47 zawiera zależności Tauri [4]) | brak `flatpak`/`flatpak-builder` na VPS (`which` → pusto); Flatpak jest na SteamOS (Discover) | Technicznie najczystsze dla WebKitGTK, ale **zła para dla diktilo**: piaskownica blokuje to, czego rdzeń potrzebuje — `/dev/input` (evdev, skrót PTT), podprocesy `pw-record`, `wtype`/`ydotool`/`xdotool`, `notify-send`. Trzeba by `--device=all` + `flatpak-spawn --host` dla każdego narzędzia. Plus potrzebny `flatpak-builder` i vendorowane crate'y. Odradzam. |

## Rekomendacja

1. **Budowa:** ścieżka 5 (`scripts/build-tauri-x86_64.sh`) jako codzienna droga z VPS —
   natywna szybkość, bez qemu, bez sudo, bez publikacji.
2. **Dostarczenie:** najpierw sprawdzić na Decku, czy SteamOS ma `webkit2gtk-4.1`.
   * Jeśli **tak** → binarek/chudy AppImage + `install-deck.sh` (jak dziś CLI).
     Zaleta: systemowy WebKitGTK pasuje do systemowej Mesy (patrz ryzyko EGL).
   * Jeśli **nie** → pełny AppImage. Osobny task: kolektor bibliotek cross
     (`lddtree --root` + plugin gtk ręcznie) w `build-tauri-*.sh`, a jako plan B
     GitHub Actions (wymaga decyzji o pushu repo).
3. **Flatpak** — nie.

## Szacunki miejsca i czasu

| Pozycja | Miejsce | Czas |
|---|---|---|
| Obraz `diktilo-tauri-cross:bookworm` | 1,9 GB (348 MB pobrania) | ~4 min (apt; zmierzone: cały skrypt 6 min 31 s = obraz + build) |
| Baza `debian:bookworm-slim` (arm64 + amd64 z testu) | 252 MB | sekundy |
| `src-tauri/target` (release x86_64, `debug=0`) | 1,0–1,1 GB | zimno 144 s, ciepło 31 s (16 rdzeni, `nice 15`) |
| Rejestr crate'ów `~/.cargo/registry` | 360 → 367 MB (+7 MB) | — |
| `tauri-cli` (tylko do `cargo tauri build`, opcjonalne) | 37 MB binarek + 1,3 GB cache kompilacji | 2 min 23 s w kontenerze |
| Ścieżka 1 (qemu) | ~2,2 GB obrazu | nie działa |
| Ścieżka 2 (Deck) | ~4–5 GB w `$HOME` Decka (szacunek) | ~5–8 min zimno (szacunek) |
| Pełny AppImage | 70+ MB [1] | — |

Wolne na `/` VPS: 12 GB przed spike'iem → 7,3 GB po (granica 5 GB nie przekroczona).

## Po podpięciu rdzenia (TASK-55)

* `src-tauri/` zależy przez path od `../crates/diktilo-tauri-glue` i `../crates/diktilo-core`,
  a `build.rs` czyta `../crates/diktilo-tauri-glue/src/command_names.rs` — dlatego skrypt
  montuje **cały `linux/` tylko do odczytu** (`-v $ROOT:/work:ro`) i osobno `src-tauri/` do zapisu.
* Wynik (2026-10-07): `diktilo-okno` ELF x86-64, **17,8 MB** (rdzeń: tokio, reqwest+rustls/ring,
  zbus), glibc ≤ 2.34, czas cross-buildu 149 s (nowe crate'y rdzenia), `src-tauri/target` 2,8 GB
  (razem z natywnym arm64 `target/release`). `readelf -d` NEEDED: `libwebkit2gtk-4.1.so.0`,
  `libjavascriptcoregtk-4.1.so.0`, `libsoup-3.0.so.0`, `libgtk-3.so.0`, `libgdk-3.so.0`,
  `libpango-1.0.so.0`, `libgdk_pixbuf-2.0.so.0`, `libcairo(-gobject).so.2`, `libgio/gobject/glib-2.0.so.0`,
  `libdbus-1.so.3` (z `tao`, było już w szkielecie), `libgcc_s`, `libm`, `libc`. Bez OpenSSL.
* **Tray** nie jest w NEEDED: `tray-icon` → `libappindicator-sys` ładuje przez dlopen
  `libayatana-appindicator3.so.1`, potem `libappindicator3.so.1`; gdy żadnej nie ma — panika przy
  budowie traya. Powłoka sprawdza je wcześniej (`dlopen` w `main.rs`) i działa bez traya
  (zamknięcie okna = wyjście). Na SteamOS obecność tych bibliotek trzeba sprawdzić (polecenie niżej).
* **Uruchomienie na VPS (arm64, Xvfb) — DZIAŁA** (pierwsze faktyczne uruchomienie okna):
  natywny `cargo build --release` w `src-tauri/` (VPS ma `webkit2gtk-4.1` 2.52.6 dev), potem
  `xvfb-run -s "-screen 0 1280x800x24 -ac" dbus-run-session -- target/release/diktilo-okno`
  ze stanem w katalogu tymczasowym. Bez `dbus-run-session` WebKitGTK wisi przed utworzeniem okna.
  Sprawdzone: oba okna ładują UI z rdzenia (w logu `komenda okna cmd=get_config/get_state/list_modes/
  history_*` z obu okien — ACL i CSP przepuszczają bridge), ekran Start pokazuje dane rdzenia,
  klik „Nagrywaj” (xdotool) → `start_recording` → demon (skrót: zastępczy, brak portalu) →
  zdarzenia `state`/`error` w oknie, panel `recorder` pokazany na dole pośrodku; druga instancja
  kończy się kodem 0 z „już działa”. Tray: brak appindicatora na VPS → ścieżka „bez traya”.

## Ryzyka

1. **Okno x86_64 nie było uruchomione.** Link i zależności są sprawdzone statycznie
   (readelf/objdump); ten sam kod uruchomiony natywnie na arm64 pod Xvfb (TASK-55), ale start
   WebKitGTK na SteamOS/gamescope — dopiero na Decku.
2. **Czarne okno pod gamescope** (Gaming Mode): renderer DMABUF WebKitGTK. Szkielet
   ustawia `WEBKIT_DISABLE_DMABUF_RENDERER=1`, jeśli nie ustawiono (Butiko; [5]).
   Kolejne obejście z dokumentacji Tauri: `WEBKIT_DISABLE_COMPOSITING_MODE=1` [5].
3. **EGL_BAD_PARAMETER przy dołączonym WebKitGTK** na nowszej Mesie (Mesa 25, Arch):
   zgłaszane dla AppImage z WebKitGTK > 2.44 (bug WebKit 280239); obejście
   `EGL_PLATFORM=x11`/inna baza [6]. Bookworm daje 2.50.6 — przy pełnym AppImage to
   realne ryzyko; systemowy WebKitGTK SteamOS go omija.
4. **glibc:** binarek wymaga ≤ 2.34; SteamOS 3.x jest nowszy — OK. Baza bookworm (2.36)
   jest zgodna z zaleceniem Tauri „buduj na najstarszej wspieranej bazie” [1].
5. **Atrapa `gobject-introspection:amd64`** — jeśli kiedyś jakiś crate będzie
   generował bindingi GIR w buildzie, atrapa to zepsuje (dziś nie dotyczy).
6. **qemu-user** na VPS jest zepsuty dla dużych programów — nie da się „przy okazji”
   uruchomić testów x86_64; testy rdzenia nadal natywnie (aarch64).
7. Deck bywa offline — weryfikacja AC zależy od jego dostępności.

## Do sprawdzenia na Decku (tylko odczyt, `ssh deck bash -s`)

```bash
cat /etc/os-release | grep -E 'VERSION_ID|BUILD_ID'; ldd --version | head -1
ls /usr/lib/libwebkit2gtk* /usr/lib/libjavascriptcoregtk* /usr/lib/libsoup-3* 2>&1
ls /usr/lib/libayatana-appindicator3.so.1 /usr/lib/libappindicator3.so.1 2>&1   # tray (dlopen)
pacman -Q webkit2gtk-4.1 gtk3 libsoup3 mesa 2>&1
command -v distrobox podman flatpak gcc cc; flatpak list --columns=application,runtime | head
df -h /home; nproc
```

Potem test okna (Desktop Mode): skopiować `diktilo-okno` albo chudy AppImage do
`~/` i uruchomić z Konsole; w Gaming Mode jako non-Steam game.

## Pliki

* `src-tauri/` — okno Tauri v2 (`Cargo.toml` z własnym `[workspace]`, `tauri.conf.json`
  z oknami `main`/`recorder` i CSP, `capabilities/main.json`, `src/main.rs` — powłoka TASK-55,
  `build.rs` — ACL komend, `icons/icon.png` 64×64 RGBA, `Cargo.lock`). Poza workspace `linux/`.
  `permissions/autogenerated/` generuje `build.rs` (w `.gitignore`). Opis: `CLAUDE.md` → „Okno Tauri (TASK-55)”.
* `scripts/build-tauri-x86_64.sh` — obraz + cross-build; `--clean-image` usuwa obraz.

## Źródła

1. Tauri v2, „AppImage” — https://v2.tauri.app/distribute/appimage/ (rozmiar 70+ MB,
   budowanie na najstarszej bazie z WebKitGTK 4.1, emulacja „extremely slow”).
2. distrobox, „Steam Deck guide” — https://distrobox.it/posts/steamdeck_guide
3. Igalia (A. García), „More ways to install software in SteamOS: Distrobox and Nix”,
   2024-06-05 — https://blogs.igalia.com/berto/2024/06/05/more-ways-to-install-software-in-steamos-distrobox-and-nix/
   („Starting from SteamOS 3.5 the system comes with distrobox (and podman) preinstalled”).
4. Tauri v2, „Flathub” — https://v2.tauri.app/distribute/flatpak/ (runtime `org.gnome.Platform` 46/47).
5. Tauri v2, „Linux Graphics Issues” — https://v2.tauri.app/develop/debug/linux-graphics/
   (`WEBKIT_DISABLE_DMABUF_RENDERER`, `WEBKIT_DISABLE_COMPOSITING_MODE`).
6. Ampersand, issue #193 „AppImage launches with white screen … EGL_BAD_PARAMETER” —
   https://zff.dev/Ampersand/app/issues/193 ; WebKit Bugzilla — https://bugs.webkit.org/show_bug.cgi?id=238513
7. Butiko (lokalnie): `~/aparati/steamdeck/app-store/CLAUDE.md`, `decyzje/PC-001-*.md`,
   `docker/Dockerfile`, `.github/workflows/build.yml`.
