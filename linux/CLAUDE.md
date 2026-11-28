# CLAUDE.md

Wskazówki dla Claude Code przy pracy w `linux/`.

## Czym jest

Klient Diktilo dla Linuksa / Steam Decka w Rust. Ten sam backend co macOS: speaches (Whisper, OpenAI Realtime) przez Tailscale + spekulatywny LLM enhancement. Zakres v1: `../decyzje/PC-001-*.md`. Protokół realtime: `../macos/CLAUDE.md`.

## Struktura

Workspace Cargo (TASK-47, PC-002):

| Crate | Ścieżka | Zawartość |
|---|---|---|
| `diktilo-core` (lib `diktilo_core`) | `crates/diktilo-core/` | wszystkie moduły poniżej + API dla GUI; testy w `crates/diktilo-core/tests/`, przykłady w `crates/diktilo-core/examples/` |
| `diktilo-cli` (bin `diktilo`) | `crates/diktilo-cli/` | `src/main.rs` — CLI bez zmian zachowania |
| `diktilo-tauri-glue` | `crates/diktilo-tauri-glue/` | komendy/zdarzenia okna bez Tauri (TASK-55) — patrz „Okno Tauri” |

Wersja wspólna w `[workspace.package]` (root `Cargo.toml`), zależności w `[workspace.dependencies]`.
`src-tauri/` (okno, bin `diktilo-okno`) jest celowo `exclude` z własnym `[workspace]` i
`Cargo.lock` (WebKitGTK/GTK nie wchodzą do locka rdzenia); zależy od `diktilo-tauri-glue` przez
path. `cargo run --example X`, `cargo test --test X` działają z korzenia jak dotąd.

Moduły w `crates/diktilo-core/src/` (`main.rs` w `crates/diktilo-cli/src/`):

| Plik | Rola | Zadanie |
|---|---|---|
| `config.rs` | config TOML, `config_path()` (nadpisanie `DIKTILO_CONFIG`) | TASK-37 |
| `error.rs` | wspólny `Error` (`NotImplemented`, `Config`, `Realtime`, `Http`, `Io`) | TASK-37/38 |
| `audio.rs` | nagrywanie (podproces pw-record/parec/arecord) + `Resampler` + helpery WAV | TASK-39 |
| `realtime.rs` | klient realtime speaches (async, `RealtimeSession`) + fallback batch | TASK-38 |
| `enhance/` | LLM (OpenAI-compatible) + spekulatywny prewarm + łańcuch mechaniczny | TASK-40 |
| `hotkey/` | globalny push-to-talk: parser skrótu, maszyna stanów, backendy portal/evdev | TASK-41 |
| `paste.rs` | wklejanie do aktywnego okna (schowek + wpisanie, podprocesy) | TASK-42 |
| `app/` | demon push-to-talk: orkiestracja potoku, kolejka wklejania, powiadomienia (`notify-send`) | TASK-43 |
| `main.rs` | CLI (`run`, `record-test`, `config-path`), sygnały, `tracing` (`RUST_LOG`, na stderr) | TASK-43 |
| `api.rs` | API dla GUI: `Event` (broadcast), `Core` (komendy), `LevelMeter` | TASK-47 |
| `history.rs` | historia transkrypcji JSONL (`HistoryStore`) | TASK-47 |
| `modes.rs` | tryby (`OutputProfile`) i cele zapisu (`SaveTarget`), `tryby.toml` | TASK-47 |
| `paths.rs` | katalogi stanu/danych (+ nadpisania env), zapis atomowy `0600` | TASK-47 |
| `util.rs` | RFC 3339, id w stylu ULID, `fold` (diakrytyki), `slug` | TASK-47 |
| `vocabulary.rs` | słownik nazw własnych: parsowanie `slownik.txt`, scalanie, prompt Whispera i sekcja promptu LLM | TASK-59.9.1 |
| `fidbek.rs` | fidbek głosowy z pada: przytrzymanie L4+R4 (Deck; zwykłe pady L2+R2+View+Menu) → zrzut ekranu + uwaga do folderu Syncthinga | TASK-64, TASK-88 |
| `fidbek_okno.rs` | fidbek z oknem: plik oczekującego fidbeku (demon → okno), odpowiedź serwera, polecenie otwarcia okna | 0.2.37 |

Config: `~/.config/diktilo/config.toml` (pola: `speaches_url`, `model`, `llm_endpoint`, `llm_model`, `llm_api_key`, `hotkey`, `prewarm_enabled`, `audio_device`, `llm_system_prompt`, `filler_words`, `text_formatting`, `replacements`, `vocabulary`, `vocabulary_file`, `hotkey_mode`, `hotkey_backend`, `hotkey_max_recording_secs`, `hotkey_debounce_ms`, `pad_buttons_file`, `fidbek`, `fidbek_root`, `fidbek_okno`, `fidbek_okno_cmd`, `paste_mode` (`type`/`ctrl_v`/`clipboard_only`/`xdotool_gamescope`), `paste_shortcut`, `language`, `speaches_api_key`, `feedback` (`notify`/`beep`/`both`), `overlay`, `overlay_herdr_host`, `overlay_herdr_chrome`, `overlay_grid_origin`, `overlay_map_settle_ms`, `pause_media`, `duck_percent`, `engine` (`speaches`/`local`), `korekto_file`, `lead_trim_ms`, `local_server_path`, `local_model`, `local_threads`, `local_port`, `local_idle_secs`, `silence_peak`; `hotkey_backend` przyjmuje też `pad`). Przykład z komentarzami: `docs/config.example.toml` — wymienia KAŻDE pole `Config` (aktywne albo zakomentowane; pilnuje `tests/app_config_example.rs`, dopisując pole do `Config` dopisz je też tam). Wczytanie configu z kluczem API i uprawnieniami `& 0o077` loguje ostrzeżenie (`chmod 600`). Testy ustawiają `DIKTILO_CONFIG`/używają ścieżek jawnych — nie dotykają `$HOME`.

## Audio (TASK-39)

`audio.rs` (async-friendly, bez bibliotek systemowych):

- `Recorder::start(config.audio_device)` → `recv().await` daje `Vec<i16>` (PCM16 mono 24 kHz,
  chunki 40 ms; `spawn(cmd, chunk_ms)` przyjmuje 20–100 ms) → `stop()` / `join()` (błąd, jeśli
  narzędzie padło samo). Chunki idą wprost do `RealtimeSession::send_audio`.
- `stop()` = kill + czekanie na wątek czytający **najwyżej ~2 s** (nigdy nie wisi); resztę
  chunków odbiera się przez `recv()` PO `stop()` aż do `None`. Kanał chunków jest
  nieograniczony (wątek nigdy nie czeka na odbiorcę — dawny `blocking_send` na kanale 64
  zakleszczał `stop()`, TASK-45/A2). Po kill wątek dobiera potok do EOF, max 500 ms.
  stderr narzędzia drenowany od startu osobnym wątkiem, w błędzie ostatnie ~8 KiB (A7).
- Backend = podproces, wykrywany w runtime: `DIKTILO_AUDIO_TOOL` (własne narzędzie, test) →
  `pw-record --raw --rate 24000 --channels 1 --format s16 [--target DEV] -` →
  `parec --raw …` → `arecord -t raw …`. **`--raw` w pw-record jest obowiązkowe**: bez niego
  pw-cat przy wyjściu `-` pisze kontener Sun AU (nagłówek + big-endian) → szum (TASK-45/A1).
  Wykrywanie testowalne bez `PATH`: `detect_capture_command_in(override, dirs, device)`.
  Brak wszystkich → `Error::Io(NotFound)` z czytelnym komunikatem. tokio nie ma feature'u
  `process`, więc użyto `std::process` + wątki (stdout → mpsc, stderr → ogon).
- `Resampler::new(rate, channels)` / `process(&[i16])`: downmix → (gdy rate > 24 kHz) FIR sinc
  63 odczepy, okno Hamminga, odcięcie 10,8 kHz → interpolacja liniowa; stan między chunkami.
  `CaptureCommand { rate, channels }` ≠ 24k/mono jest automatycznie resamplowane w `Recorder`
  (ścieżka dla przyszłego natywnego backendu; narzędzia dziś same dają 24 kHz).
- `wav_bytes` / `parse_wav` (minimalny RIFF PCM16), `record_to_wav(device, secs, path)`.

Testy: `tests/audio_resample.rs` (sinusy, downmix, chunki==całość, aliasing),
`tests/audio_capture.rs` (fałszywe narzędzie `sh -c`, bez mikrofonu), `tests/audio_regress.rs`
(TASK-45: argumenty `--raw`, `stop()` przy pełnym kanale, zalew stderr).

Ręczny test na Decku (Desktop Mode, terminal):

```bash
DIKTILO_RECORD_OUT=/tmp/test.wav [DIKTILO_AUDIO_DEVICE=<nazwa z `pw-cli ls Node`>] \
  cargo test --test audio_capture record_test_live -- --ignored --nocapture
# potem odsłuch /tmp/test.wav i transkrypcja przez realtime/batch
```

## Realtime (TASK-38)

`realtime::RealtimeSession` — async (tokio), port `OpenAICompatibleStreamingProvider.swift`:
`start(cfg)` (nigdy nie zawodzi; bez połączenia → tryb batch) / `connect(cfg)` (ścisłe) →
`send_audio(&[i16])` → `poll_events()` / `live_text()` → `finish()`.

- `send_audio` przyjmuje **PCM16 mono 24 kHz** — resampling robi `audio.rs`. **Nigdy nie
  czeka na sieć**: wysyłkę WS robi osobny task (`write_loop`) z kolejką
  `SEND_QUEUE_MESSAGES` (128); pełna kolejka (zwis Tailscale/Wi-Fi) albo błąd wysyłki →
  sesja przechodzi na batch (TASK-45/A3). Commit też idzie przez kolejkę (kolejność).
- `api_key` (z `speaches_api_key`) → `Authorization: Bearer` w handshake'u WS i w batchu;
  pusty = brak nagłówka; maskowany w `Debug` (A8).
- Całe audio jest buforowane; `finish()` przy dowolnym błędzie streamingu (connect, błąd
  serwera, zerwanie, timeout `finish_timeout`) **automatycznie** wysyła WAV 24 kHz do
  `/v1/audio/transcriptions` i zwraca `Transcript { source: Batch }`.
- Koniec realtime: jawny commit potwierdzony (`input_audio_buffer.committed` lub błąd
  „buffer too small/empty”) i wszystkie zatwierdzone `item_id` mają `completed`.
- Reguły protokołu (`?model=`, pełny `turn_detection` z `create_response: false`) —
  `realtime_url()` / `session_update()`, pilnowane testami.

Stos: tokio + tokio-tungstenite + reqwest, TLS tylko rustls (bez OpenSSL) — TASK-39/40
reużywają tego runtime'u i klienta HTTP.

Testy: `tests/realtime_mock.rs` (mock WS + ręczny mock HTTP na 127.0.0.1:0),
`tests/realtime_regress.rs` (zawieszone gniazdo → batch z całym audio; Bearer). Test na żywo
(z VPS speaches niedostępny):

```bash
DIKTILO_LIVE_URL=http://100.64.0.10:8000 [DIKTILO_LIVE_WAV=mowa-24k-mono.wav] \
  cargo test --test realtime_mock live_speaches -- --ignored --nocapture
```

## Enhance (TASK-40)

`enhance/` — port `EnhancementPrewarmService.swift` + fragmentu `TranscriptionPipeline.swift`:
`Enhancer::from_config(&cfg)` → `begin()` (jedna `PrewarmSession` na nagranie) →
`update(partial)` przy każdym częściowym transkrypcie → `finish(raw_final).await` →
`EnhanceOutcome { text_for_ai, text, source }` (`drop` sesji = anulowanie). Wymaga runtime'u tokio.

- `enhance/chain.rs`: łańcuch mechaniczny filtr (tagi, `[]()/{}`, `filler_words`, białe znaki)
  → trim → akapity (`text_formatting`) → `replacements`. Stosowany i do wejść spekulatywnych,
  i do finału — warunek trafienia cache. Akapity to przybliżenie `NLTokenizer` (podział na
  `.!?…` + biały znak), nie bajtowa kopia macOS.
- Throttling (stałe ze Swifta): wejście ≥12 znaków, |Δ długości| ≥12 od ostatnio wysłanego
  (albo tekst krótszy), ≥2 s między startami, jedno zapytanie w locie; nadmiar = `pending`.
- `finish`: cache bajt w bajt → `CacheHit`; zapytanie w locie z identycznym tekstem →
  dołączenie (`InFlight`); inaczej abort nieaktualnego + zwykłe zapytanie (`Fresh`) przez ten
  sam `reqwest::Client` (rozgrzane połączenie). Błąd/pusta odpowiedź → `Failed`, `text` =
  `text_for_ai` (transkrypt nie ginie).
- `llm_endpoint` = baza OpenAI-compatible (`https://openrouter.ai/api/v1`) albo pełny URL
  `…/chat/completions`; pusty → pass-through. `llm_api_key` → Bearer. Prompt:
  `llm_system_prompt` albo `DEFAULT_SYSTEM_PROMPT`; tekst w `<USER_MESSAGE>` jak w Swifcie.
- Kill switch: `prewarm_enabled = false` → brak spekulacji, zostaje zwykłe enhance na stop.
- Czas: trait `Clock` (`SystemClock` / `ManualClock` w testach) — bez `tokio::time::pause`.

Testy: `tests/enhance_prewarm.rs` + mock `/v1/chat/completions` w `tests/common/mod.rs`
(keep-alive, `Hold` wykrywa przerwane połączenie); jednostkowe w `src/enhance/*.rs`.

## Słownik nazw (TASK-59.9.1)

`vocabulary.rs` + pola `vocabulary` (lista) i `vocabulary_file` (opcjonalny plik, jeden termin na linię,
`#` = komentarz — format `slownik.txt` starego `diktilo.py`). To POPRAWNE zapisy nazw własnych, w odróżnieniu
od `replacements` (para błędny zapis → poprawka, mechanicznie po transkrypcji). `Config::vocabulary_terms()` =
`vocabulary` + plik, bez duplikatów (bez względu na wielkość liter, pierwszeństwo ma config). Kolejność = ważność.

* **LLM**: `LlmClient::from_config` dopisuje do promptu systemowego (domyślnego i własnego) sekcję „Custom vocabulary”
  (≤ `LLM_SECTION_MAX_CHARS` 6000 znaków, całe terminy) z instrukcją dopasowania fonetycznie bliskich wariantów.
  Pusta lista = prompt bez zmian.
* **Whisper**: `app::realtime_config` ustawia `RealtimeConfig::prompt` = początek listy („A, B, C.”, ≤ 400 znaków,
  `WHISPER_PROMPT_MAX_CHARS`; limit Whispera to ~224 tokenów, a przekroczenie obcina prompt od POCZĄTKU, więc idą
  tylko całe terminy z czoła listy). Prompt jedzie w polu `prompt` batcha (`/v1/audio/transcriptions`, speaches →
  `initial_prompt`). **Realtime speaches pola `prompt` nie ma** (`InputAudioTranscription` = `model` + `language`,
  `input_audio_buffer.py` przekazuje tylko te dwa), więc na ścieżce streamingowej Whisper słownika nie widzi — działa
  tylko etap LLM. Odblokowanie wymaga łatki speaches (pole `prompt` w `InputAudioTranscription` + przekazanie do klienta).
* **Hermetyczność**: bez `vocabulary_file` nie ma żadnego odczytu z dysku (testy nie zaglądają do `$HOME`). Plik czytany
  tylko jako zwykły plik ≤ 256 KiB (`MAX_FILE_BYTES`; FIFO / `/dev/zero` nie unieruchomią demona), brak = pusta lista.
* **Walidacja** (`Config::validate`): ≤ 2000 terminów, każdy niepusty, bez znaków sterujących, ≤ 80 znaków;
  `vocabulary_file` jak `pad_buttons_file` (`/…` lub `~/…`, bez `..`). `vocabulary` w `GUI_FIELDS`, `vocabulary_file` w `PROTECTED_FIELDS` (0.2.4: GUI nie może wskazać pliku, którego linie jadą do LLM).
* Testy: jednostkowe w `vocabulary.rs`, `config.rs` (`vocabulary_*`), `enhance/mod.rs`; `tests/realtime_mock.rs`
  (`batch_sends_prompt_only_when_set`).
* **Ekran w oknie (TASK-59.9, tylko UI, zero zmian w Rust)**: `ui/js/dict.js` — „Słownik i zamiany”, trzecia zakładka ekranu Tryby (Deck) / sekcja pod celami zapisu (desktop), za bramką `Features.dictionary`.
  Jedna lista zamian (`replacements`) i terminów (`vocabulary`) z szukaniem + sekcja słów wypełniających (`filler_words`); edycja przez `Bridge.getConfig`/`setConfig` (patch jednego pola, `vocabulary_file` nieruszane).
  Walidacja przy polu odwzorowuje `Config::validate` (limity porównuje test UI z `config.rs`/`vocabulary.rs`). Bramka jest tylko flagą UI: wyłączenie ukrywa ekran, ale demon nadal stosuje zapisane zamiany i terminy.
  Szczegóły: `ui/README.md` → „Słownik i zamiany”.

## Most dla aplikacji — `stato.json` i `ctl` (TASK-56 AC4)

`stato.rs` zastępuje to, co Ludilo i Spektilo dostawały od `diktilo.py`: `<katalog>/stato.json` (stan na żywo: `stan`
= bezczynny | nagrywam | rozpoznaje | gotowe | blad, `id`, `cel`, `sekundy`, `podglad`, `tekst`, `blad`, `zrodlo`)
i kolejkę FIFO `<katalog>/ctl` z poleceniami `start|toggle <wpisz|plik>`, `stop`, `cancel`. Cel `plik` =
`ControlCommand::StartFile`: nagranie bez wklejania, tekst tylko w `Event::Result` → `stato.json`.

* **Opt-in**: `app_bridge_dir` (np. `~/.local/state/diktilo`). Brak = most wyłączony, bo ten katalog zajmuje stary
  klient Python (`paths.rs`: nowy kod domyślnie tam nie pisze). Dwa klienty naraz na jednym katalogu = chaos.
  Pole w `PROTECTED_FIELDS` (okno nie przekieruje zapisu wyników ani FIFO).
* `Bridge` (czysta maszyna stanu, testy bez I/O) mapuje `Event` → `Stato`; `run` łączy ją ze zdarzeniami
  rdzenia, FIFO i zegarem (podgląd na żywo i sekundy zrzucane co 200 ms, zmiany stanu od razu, zapis atomowy `0600`).
  Spóźniony wynik poprzedniego zadania nie nadpisuje trwającego nagrania. Plik `ctl`, który nie jest FIFO, nie jest
  nadpisywany (most działa wtedy bez poleceń).
* Podpięte w CLI (`diktilo-cli`, kanały zdarzeń i komend) i w oknie (`tauri-glue/daemon.rs`, `Core::control_sender`).
* Braki względem Pythona: `zrodlo` (nazwa mikrofonu) zostaje puste.
* Testy: `stato.rs` (maszyna stanu, FIFO e2e, plik zamiast FIFO), `tests/api_events.rs`
  (`start_file_delivers_result_without_pasting`), `tests/review_regress.rs` (`set_config_rejects_app_bridge_dir_…`).

## Paste (TASK-42)

`paste.rs`: `Paster::from_config(&cfg).paste(text).await -> Result<PasteOutcome>`.

- Koniec wklejanego tekstu (`app::deliver`): najpierw `enhance::chain::ensure_terminal_punctuation` (bez `.!?…:;`
  na końcu, także przed zamykającym cudzysłowem/nawiasem → dopisuje kropkę; działa też bez LLM i przy jego błędzie;
  dotyczy historii, `Event::Result` i pliku ratunkowego, NIE wejścia LLM ani cache prewarmu), potem `for_paste` dopisuje
  **jedną spację** (tylko schowek i wpisanie), żeby kolejna fraza się nie kleiła. Prompt domyślny też każe LLM kończyć
  tekst interpunkcją (nie dotyczy własnego `llm_system_prompt`). `Paster::paste` sam tekstu nie zmienia.
- Zawsze **najpierw schowek**, potem wpisanie/wklejenie; kroki są niezależne (porażka schowka
  nie blokuje wpisywania i odwrotnie). `Err` tylko gdy nie udało się nic.
- `PasteOutcome { clipboard, clipboard_tool, pasted_with, failures }` + `clipboard_only()`,
  `failure_summary()` — dla powiadomień (TASK-43).
- Sesja: `detect_session(env)` (`XDG_SESSION_TYPE` > `WAYLAND_DISPLAY` > `DISPLAY`).
  Wayland: `wl-copy` → `wtype` → `ydotool`; X11: `xclip` → `xsel` → `xdotool` → `ydotool`;
  nieznana: wszystkie. Narzędzia z `PATH`, albo z `DIKTILO_PASTE_TOOL_PATH` (zastępuje PATH).
- Tekst tylko przez stdin (schowek, `ydotool/xdotool type --file -`) lub jeden argument
  po `--` (`wtype`, kawałki ≤64 KiB); nigdy `sh -c`. Podprocesy w `spawn_blocking`.
- Config: `paste_mode` = `type` (domyślny: działa też w terminalach; uwaga — `\n` to Enter) |
  `ctrl_v` | `clipboard_only`; `paste_shortcut` = `ctrl_v` | `ctrl_shift_v` (terminale).
- Każdy podproces ma limit czasu (`Paster::with_timeout`, domyślnie 20 s): po nim `kill` + błąd
  „timeout” w `failures`, tekst zostaje w schowku, łańcuch idzie dalej. `spawn` ponawia przy
  ETXTBSY (`Text file busy`, ≤ ~1 s) — równoległy fork potrafi chwilowo odziedziczyć fd zapisu
  świeżo zapisanego skryptu.
- Testy: `tests/paste_fake_tools.rs` (fałszywe skrypty sh). Sonda na Decku:
  `cargo run --example paste_probe -- --mode type "Zażółć gęślą 😀"` (5 s na ustawienie fokusu).

## Fidbek głosowy (TASK-64)

`fidbek.rs` — port fidbeku z usuniętego `diktilo.py` (źródło: `git show d192637:diktilo-deck/diktilo.py` w `~/aparati/steamdeck`).
Config `fidbek = true` (domyślnie wyłączony), `fidbek_root` (domyślnie `~/video/YouTube`); oba w `PROTECTED_FIELDS`
(zrzut ekranu i zapis plików poza katalogami Diktilo).

* **Przyciski — stan od TASK-88 (PC-006 w repo steamdeck, decyzja usera 2026-11-21)**: wbudowany skrót fidbeku na **Decku to L4+R4** (`DECK_L4`+`DECK_R4`), przytrzymane **0,5 s** (`HOLD`). Pojedyncze L4/R4 przełączają aplikacje w `~/aparati/steamdeck/saltilo-deck` (dopiero po ≥ 120 ms przytrzymania; druga łopatka dociśnięta wcześniej = akord, saltilo nic nie robi), a fidbek wymaga obu przez 0,5 s — krótkie L4 albo R4 go nie wyzwala (test `matcher_arms_only_when_whole_combo_is_down_for_the_device_kind`). Zwykłe pady bez łopatek zostają na L2+R2+View+Menu (8BitDo: `BTN_C`+`BTN_Z` z `przyciski.json` Decka). Historia: (od 2026-11-12, decyzja usera; Y+Menu naraz nie da się wcisnąć jednym kciukiem) na **każdym padzie** (Deck, 8BitDo, DualSense) skrót fidbeku to był **L2+R2+View+Menu** (`BTN_TL2`+`BTN_TR2`+`BTN_SELECT`+`BTN_START`; na Decku L2/R2 to bity „wciśnięty do końca”), przytrzymanie **0,5 s** (`HOLD`; w trybie przełącznika stuknięcie/przytrzymanie, patrz niżej). Dawne L5+R5 (Deck) i Y+L4+R4 (8BitDo) przestały być domyślne — wracają przez sekcję `fidbek` w `przyciski.json`. **View+Menu to też domyślne dyktowanie (od 0.2.48 także w Konsole i Herdr; L2 jest tam wolne)**, więc `ButtonMap::closes` nie domyka kombinacji dyktowania, gdy trzymane jest R2 (`FIDBEK_MODIFIER`; wyjątek nie dotyczy zestawów zawierających samo R2): wciskaj **najpierw R2, potem L2, View i Menu** — View+Menu wciśnięte przed R2 zacznie dyktowanie. Przegląd (L5/R5, 8BitDo `BTN_C`/`BTN_Z`) bez zmian. Poprzednio (do 0.2.40): Deck L5+R5, 8BitDo Y+`BTN_C`+`BTN_Z` (Y odróżniało skrót od chordu C+Z saltilo, `EXT_MODIFIER`). Dawny domyślny L3+R3 zwykłych padów zastąpiono; DualSense/DS4 ustawiają skrót w sekcji `fidbek` (`"domyslnie": {"pad": [...]}`). Sekcja `fidbek` w `przyciski.json`
  (ten sam plik co dyktowanie, `ButtonMap` ją ignoruje): `domyslnie` (lista albo `{"deck":…,"pad":…}`), `aplikacje`,
  `klawisz` (klasa okna → skrót `xdotool key`, tylko `[A-Za-z0-9_+]`, pusty = usuń wpis), `tytul` (fragment tytułu → slug),
  `slug` (klasa okna → slug), `domyslny_slug`. Brak sekcji = wbudowane wartości z Pythona.
* **Architektura**: `spawn_pad_watch` to osobny wątek z własnymi czytnikami pada (te same `detect`/`open_device`/`spawn_reader`;
  hidraw i evdev mają wielu czytelników, brak `EVIOCGRAB`), więc działa niezależnie od `hotkey_backend`, a `PadBackend` zostaje
  bez zmian. `HoldMachine` zamienia wciśnięcia w `PadEvent::{Held, Released}`, `Flow` (czysta maszyna) prowadzi cykl na
  strumieniu zdarzeń: **przytrzymanie 0,5 s → `ControlCommand::StartFile` (bez wklejania) → `Recording`; puszczenie
  któregokolwiek przycisku kombinacji → `Stop` → `Result` → prośba** (od 0.2.35 „nagrywaj na przytrzymanie”, nie przełącznik).
  Puszczenie przed `HOLD` = nic; puszczenie w trakcie startu (`Starting`) zatrzymuje nagranie, gdy tylko ruszy
  (`Outcome::Stop`); drugie przytrzymanie w trakcie nagrania (zgubione puszczenie) też je kończy. Okno mpv zostaje
  przełącznikiem po stronie Lua (demon wysyła skrót tylko przy `Held`). CLI i okno Tauri tworzą kanał komend także gdy jest
  tylko fidbek (bez mostu).
* **Panel nakładki** (0.2.35): osobny kanał `overlay::model::Note::{Show{kind,text,ttl}, Hide}` (nie `api::Event`):
  `Options::with_panel()` zwraca odbiorcę dla `overlay::spawn_with_notes` (podpięte w `cli/main.rs` i `daemon.rs`; bez
  `overlay = true` komunikaty są po cichu gubione). Panel rysuje się zamiast pigułki w każdej aplikacji (`Renderer::draw_note`,
  do 4 linii, etykieta „Fidbek”, odznaka wg rodzaju) i nie uruchamia sondy pola w Herdrze. Komunikaty: „Mów uwagę — puść
  przyciski, żeby wysłać” (po zrzucie, żeby panel nie wszedł na zrzut); **po wysłaniu panel znika** (`notes.hide()`) —
  przez 5–30 s czekania na tiket NIC nie wisi na ekranie (od 2026-11-25, decyzja usera: panel „Wysłano — czekam na tiket”
  zasłaniał ekran, gdy robił coś innego) — a po odpowiedzi serwera pokazuje się jeden krótki komunikat (`show_reply`,
  ~6 s): opis tiketu albo błąd. Komunikaty bez końca (nagrywanie) mają limit 150 s.
* **Zrzut opcjonalny** (`fidbek_zrzut`, domyślnie `true`, pole chronione): `false` = skrót L4+R4 nie robi zrzutu, uwaga idzie
  bez niego (serwer zakłada tiket tak samo; w opisie „brak”). W oknie fidbeku decyduje przełącznik „załącz zrzut”.
* **Okno wysłało uwagę** (`fidbek::take_sent_markers`, `fidbek_okno::mark_sent`): okno fidbeku po wysłaniu zamyka się od razu
  (Steam wraca do poprzedniej aplikacji), więc zostawia w katalogu stanu pusty znacznik `fidbek-okno-wyslane-<id>`. Demon
  (pętla `watch`, co 1 s) odbiera znacznik, czeka w tle na odpowiedź dla tego id (`await_reply`, lustro HTTP) i pokazuje ten sam
  krótki komunikat co przy uwadze głosowej. Znacznik starszy niż 10 min jest sprzątany bez komunikatu; anulowanie = brak znacznika.
* **Serwer jest odporny na zawodny model** (`~/utensili/yt`, `yt_smart/fidbek.py`, 2026-11-25): limit odpowiedzi 1200 tokenów
  (600 obcinało długie uwagi w pół JSON-a), druga próba z podwojonym limitem, a gdy model zawiedzie dwa razy — tiket awaryjny
  z surowej transkrypcji (etykieta `bez-streszczenia`, `awaryjny_tiket = false` w `[fidbek]` wyłącza). Uwaga nie ginie.
* **Odpowiedź serwera**: `<root>/.spektilo/respondoj/<id>.json` (`stan`: `przyjeta`/`w_toku` → `gotowe` z `opis`
  i `wynik.{tiket,tytul}` albo `blad` z `opis`/`kod`); `await_reply` zagląda co 1 s przez 90 s (niepełny plik = jeszcze nie ma).
* **Okno mpv** (Ludilo/Kinetoskopo): demon wysyła tylko `xdotool key -- ctrl+alt+f`; wyjątek: tytuł pasuje do `tytul`
  (Spektilo, Kinetoskopo) — wtedy nagrywa sam. Zrzut: `gamescopectl screenshot` PRZED startem nagrania (czeka, aż plik przestanie rosnąć).
* **Prośba**: `<root>/.spektilo/petoj/<id>.json` (`typ=fidbek`, `od=deck`, `t`, `app`=slug, `tekst` ≤ 4000, `ekran{widok,okno,tytul_okna}`,
  `zrzut`) + `.spektilo/fidbek/<id>-zrzut.png`, zapis przez `*.part` (Syncthing ich nie rozsyła). Uwaga < 3 znaków albo brak folderu
  `.spektilo` = sygnał błędu i powód w powiadomieniu. Tekstu uwagi nie ma w logach. Dźwięki „gotowe”/„błąd” i `notify-send` wg `feedback`.
* **Znane ograniczenia**: `stato.json` pokazuje nagranie fidbeku z celem `wpisz` (Python ustawiał `fidbek`); `Result` jest dopasowywany
  po fazie, nie po numerze zadania (nagranie fidbeku rozpoczęte przy jeszcze przetwarzanym dyktowaniu mogłoby przejąć jego wynik).
* Testy: jednostkowe w `fidbek.rs` (mapa, przytrzymanie i puszczenie, dopasowanie per rodzaj pada, cykl, odpowiedź serwera,
  prośba, zapis atomowy, `xdotool key`) oraz w `overlay/{model,render}.rs` (panel).

## Fidbek z oknem (0.2.37; popup TASK-90)

`fidbek_okno = true` (z `fidbek = true`; oba pola w `PROTECTED_FIELDS`, jak `fidbek_okno_cmd`) zmienia skrót fidbeku z „nagrywaj na przytrzymanie” na
**popup z polem tekstowym** na środku ekranu: user pisze (wspólna klawiatura ekranowa, `ui/js/keyboard.js`) albo dyktuje (View+≡), przełącza „załącz zrzut ekranu: tak/nie” i „od razu uruchom sesję w projekcie”,
wysyła i okno **od razu znika** — wysyłka idzie w tle, wynik pokazuje demon krótkim powiadomieniem. Prośba jest ta sama co przy nagraniu głosowym (`send_request_extra`, `respondoj/<id>.json`). Bez `fidbek_okno` działa dawny tryb (TASK-64).

* **Demon** (`fidbek::open_window`, `fidbek_okno.rs`): po przytrzymaniu L5+R5 / Y+L4+R4 robi zrzut (`gamescopectl`, PRZED oknem, żeby okno nie zasłaniało treści),
  zapisuje `<state_dir>/fidbek-okno.json` (`Pending`: `id`, `t`, `app`, `ekran`, `zrzut` — atomowo `0600`; tylko dane do podglądu, ścieżek nie niesie) i uruchamia
  `fidbek_okno_cmd` (argv bez powłoki, brak = `diktilo-okno`). Gdy fidbek już czeka (plik świeży, TTL 10 min) tylko ponawia otwarcie okna — nowy zrzut pokazałby samo okno.
  Zrzut zostaje w katalogu stanu jako `zrzut-<id>.png`; do biblioteki trafia dopiero przy wysyłce i tylko przy „tak”.
* **Okno** (`diktilo-tauri-glue/src/fidbek_window.rs`, `src-tauri/src/main.rs`): obserwator co 300 ms czyta plik; `Watch` (czysta maszyna) przy nowym id przełącza okno
  `main` na `fidbek.html` (`eval(location.replace)`, dopiero po `on_page_load`), po `fidbek_close` wraca do `index.html`. **Proces uruchomiony dla fidbeku** (plik leżał już
  przy starcie) po formularzu **kończy aplikację** (`Leave{exit:true}`), żeby Steam wrócił do poprzedniej aplikacji. Komendy: `fidbek_pending` (dane + miniatura `data:` ≤ 4 MiB),
  `fidbek_send {text, with_shot, sesja}` (≥ 3 znaki; ścieżkę zrzutu i korzeń biblioteki liczy Rust z id i configu, nie z UI), `fidbek_reply {id}`, `fidbek_approve {id, chosen, sesja}`, `fidbek_dismiss {id}`, `fidbek_close`.
* **Popup (TASK-90)**: pod gamescope aplikacja z fokusem i tak dostaje cały ekran, więc na Decku popup to **karta 920 px na środku, na przyciemnionym zrzucie** aplikacji, z której wywołano uwagę
  (`#fb-backdrop` w `fidbek.html`); na pulpicie powłoka (`main.rs` `show_fidbek_form`) zmniejsza okno do `FIDBEK_POPUP_SIZE` 900×640, centruje je, stawia na wierzchu, a po formularzu przywraca rozmiar, pozycję i widoczność
  (`leave_fidbek_form`, `FIDBEK_RESTORE`). **Wysyłka w tle**: `fidbek_send` to zwykły fidbek (bez `tryb: "propozycje"` — serwer od razu zakłada tikety; ekran propozycji został tylko w przeglądzie), po zapisie prośby Rust zostawia
  w katalogu stanu pusty znacznik `fidbek-okno-wyslane-<id>` (`fidbek_okno::mark_sent`, `0600`), UI pokazuje „✓ Wysłano” 0,9 s i woła `fidbek_close`; na odpowiedź serwera czeka **demon** (`fidbek::take_sent_markers`, pętla 1 s,
  znaczniki starsze niż 10 min pomija) i pokazuje ją krótkim powiadomieniem (sukces z numerem tiketu albo błąd). Błąd zapisu prośby (krótka uwaga, brak biblioteki) zostaje w oknie. **Sesja w projekcie**: przełącznik dokłada
  `sesja: true` do prośby `fidbek` (`fidbek::send_request_extra`) i do `fidbek_zatwierdz` (w przeglądzie); serwer po założeniu tiketu uruchamia sesję Claude Code w repo aplikacji (slug z `[fidbek.aplikacje]` w
  `~/utensili/yt/config.toml`) — obsługa po stronie serwera to osobny etap, stary serwer pole pomija. **Wyjście zawsze działa** (trzy warstwy): B/Esc w UI (B zawsze anuluje, najpierw zamyka klawiaturę/podgląd);
  **przytrzymanie B 1,5 s czytane z hidraw w Rust** (`tikety::spawn_b_hold_watch_repeat`, działa, gdy `FIDBEK_FORM_SHOWN`; zamyka formularz, a proces uruchomiony tylko dla fidbeku na Decku po 3 s kończy się `process::exit`),
  więc martwe Gamepad API pod gamescope nie zostawi popupu; oraz `Watch` sam opuszcza formularz, gdy plik oczekującej uwagi zniknie na `MISSING_TICKS_TO_LEAVE` (7 ticków ≈ 2 s; wysłana, wygasła po TTL, skasowana).
* **UI** (`ui/fidbek.html`, `css/fidbek.css`, `js/fidbek.js`, osobne pliki; TASK-66.6, TASK-90): karta bez przewijania, czcionki wg konstytucji UI (22/18 px, nagłówek 34). Formularz: tytuł „Uwaga do tiketu”, odznaka „<widok> · <aplikacja>”,
  pole tekstu na szerokość karty, miniatura zrzutu 128 px (odznaka Y „Podgląd”) z przełącznikiem „Załącz zrzut ekranu: tak/nie”, przełącznik „Od razu uruchom sesję w projekcie <aplikacja>” (domyślnie wyłączony),
  cztery przyciski **X Pisz, View+≡ Dyktuj, ≡ Wyślij, B Anuluj**, dolna linia „Wysyłka idzie w tle, wynik przyjdzie w powiadomieniu · Y podgląd zrzutu” (Esc, Ctrl+Enter, F2 są w `title` przycisków).
  Dyktowanie: w trybie Deck okno samo odpala je akordem **View+≡** (Gamepad API, przełącznik) lub przyciskiem, wynik wraca zdarzeniem `result` i jest dopisywany do pola, gdy to okno zaczęło nagranie;
  tekst na żywo widać w polu szarą kursywą. **Klawiatura ekranowa = wspólny `ui/js/keyboard.js`**; przy otwartej klawiaturze karta przesuwa się do góry i chowa opcje oraz przyciski (`#fb[data-kb=open]`). Pad ma własną pętlę
  Gamepad API (strona nie ładuje `padnav.js`): fokus startowy: pole tekstowe, D-pad: pole → zrzut (miniatura, przełącznik) → sesja → przyciski, **A = to, co ma fokus**, **X pisz, Y podgląd zrzutu (w podglądzie A załącz tak/nie),
  ≡ wyślij/zatwierdź (po puszczeniu, bez View), B anuluj**; przy otwartej klawiaturze wszystko idzie do `Keyboard.handle`. „Kopiuj tekst” i czekanie na tiket w oknie zniknęły (TASK-90); `Bridge.copyToClipboard` i
  `caps.clipboard` zostają w moście bez użycia w fidbeku. Szczegóły: `ui/README.md` → „Fidbek z oknem jako popup”.
* **Podgląd zrzutu, kilka tiketów, X/Y (TASK-72/73/74/75)**: (a) miniatura zrzutu otwiera podgląd na cały ekran (UI, `ui/README.md`); (b) nakładka usługi **nie rysuje pigułki, gdy fokus ma `diktilo-okno`**
  (`overlay::model::OWN_WINDOW_CLASS`, `Model::suppressed` ustawiane przy starcie nagrania z klasy okna) — tekst na żywo i wynik widać w polu formularza, a pigułka nie zasłania go; komunikaty panelu fidbeku (`Note`) to nie dotyczy;
  (c) (do TASK-90; dziś tylko przegląd) okno wysyłało uwagę z **`tryb: "propozycje"`** (`fidbek::send_request_mode`), serwer odpowiada `wynik.propozycje` (`Reply::Proposals`; `fidbek_reply` → `state: "proposals"`, `items: [{title, description, kind}]`),
  a `fidbek_approve {id, chosen}` (`fidbek::send_approval`) zapisuje prośbę `typ=fidbek_zatwierdz` pod id `<id>-zatw` (`wybrane` = numery od 0, ≤ `MAX_PROPOSALS` 8) i zwraca `{id}` — odpowiedź z numerami tiketów czyta się pod nim;
  protokół serwera: `~/utensili/yt/docs/prosby.md` („Kilka tiketów z jednej uwagi”); fidbek głosowy (L5+R5 bez okna) i serwer bez trybu = jeden tiket jak dotąd; (d) X i Y zamienione w Gamepad API trybu Deck (patrz `ui/README.md`). TASK-77: nowe mapowanie pada okna (patrz wyżej; **niesprawdzone na Decku**: indeksy View/Menu 8/9, akord, X/Y; diagnostyka L3+R3).
  **Niesprawdzone na Decku**: zamiana X/Y, brak pigułki nad formularzem (klasa okna widziana przez nakładkę = `diktilo-okno`), cały przepływ propozycji. Wymaga wydania (podbicie wersji + build usługi i okna) i restartu `yt-smart.service`
  dla kanału HTTP (kanał plikowy bierze nowy kod z crona od razu).
* **Tryb przełącznika (TASK-79, `fidbek_przelacznik = true`, wymaga `fidbek_okno = true`)**: skrót fidbeku (domyślnie L2+R2+View+Menu; w tekście niżej „L5+R5” = ten skrót) nie otwiera już formularza. **Tap** = zrzut + start nagrania uwagi (nakładka: wąska pigułka „Uwaga do tiketu M:SS”
  bez tekstu na żywo — `NoteKind::Recording` z pustym tekstem = tryb kompaktowy `NOTE_COMPACT_W`); nagrywanie trwa do **kolejnego naciśnięcia** (to naciśnięcie jest połykane), po nim uwaga idzie do serwera z `tryb: "propozycje"`
  i ląduje w kolejce przeglądu (`fidbek_okno::review_push`, `<state_dir>/fidbek-przeglad.json`, ostatnie 20, TTL 24 h). **Przytrzymanie ~700 ms** (`HOLD_REVIEW`; pasek postępu od 150 ms: `PadEvent::Progress` → `NoteKind::Hold`
  z paskiem w nakładce) otwiera okno w trybie przeglądu (`Pending.tryb = "przeglad"`, `fidbek_pending` oddaje `tryb`): bez formularza, od razu propozycje najnowszej nieodrzuconej i niezatwierdzonej uwagi
  (`review_pick`); **≡ zatwierdza** (`fidbek_approve`), **B odrzuca** (`fidbek_dismiss {id}` → znacznik `odrzucone-<id>` w katalogu stanu). Przytrzymanie podczas nagrywania = stop (jak tap). Ekran formularza zostaje w kodzie
  (`fidbek.html`, `open_window`), ale w tym trybie nic go nie otwiera.
  **Przegląd w nakładce (domyślna ścieżka przeglądu, bez okna i bez Steama)**: przytrzymanie otwiera `Note::Review(ReviewView)` — panel `overlay::render::draw_review` (lista propozycji z polami wyboru, kursor, opis zaznaczonej,
  podpowiedź) — a demon steruje nim **wyłącznie L5 i R5** (krótko/długo): **R5 krótko = dalej** (cyklicznie), **L5 krótko = zaznacz/odznacz**, **R5 długo (≥ `REVIEW_LONG` 600 ms) = zatwierdź zaznaczone** (`send_approval`, wynik w panelu),
  **L5 długo = odrzuć** (`review_dismiss`). **L4/R4 Decka są zajęte** (przełączanie aplikacji w układzie Steam Input usera) — nie używać; na zewnętrznym 8BitDo Ultimate 2C te same role pełnią małe przyciski „L4/R4” (`BTN_C` = lewy jak L5, `BTN_Z` = prawy jak R5; `PAD_L`/`PAD_R` w `fidbek.rs`) — saltilo reaguje tam tylko na chord C+Z, więc pojedyncze naciśnięcia nie przełączają aplikacji; A/B/≡/D-pad wyciekałyby do aplikacji z fokusem, a L5/R5 wątek pada czyta z hidraw niezależnie od Steam Input.
  Gdy przegląd jest otwarty (`review_active`), `fidbek::watch` kieruje wciśnięcia do `ReviewPad` (rozróżnia krótkie/długie; akord L5+R5 nic nie robi) i wysyła `PadEvent::Key(ReviewKey)` zamiast rozpoznawać skrót; puszczenia nadal idą do
  `HoldMachine` (domyka przytrzymanie, które otworzyło przegląd). Stan listy to czysta struktura `Review` (testy w `fidbek.rs`); przegląd sam się zamyka po 5 min bezczynności (`REVIEW_IDLE`, uwaga zostaje w kolejce).
  Okno przeglądu (`fidbek_okno`) działa tylko jako zapas, gdy nie ma nakładki. **Niesprawdzone na Decku**: wygląd panelu w gamescope, wygodę długiego naciśnięcia L5/R5. Aplikacje mpv nadal dostają ctrl+alt+f z Lua (TASK-78). **Niesprawdzone na Decku.**
* **Deck** (config.toml): `fidbek_okno = true`, `fidbek_okno_cmd = "steam steam://rungameid/18061612346266091520"` — okno dostaje fokus pod gamescope tylko jako skrót Steam „Diktilo”
  (appid 4205296828), nie jako okno startowane z usługi. Dyktowanie z pada przez usługę w oknie jest wyłączone (`aplikacje.diktilo-okno = []` w `przyciski.json`) — akord View+≡ obsługuje samo okno (TASK-77), żeby nie było dubla ani wklejania.
* **Opóźnienie odpowiedzi** (zmierzone 2026-11-08): ~15 s brało się z Syncthinga (`fsWatcherDelayS = 10` folderu `yt-video` na VPS i Decku), nie z pollingu (1 s). Ustawione na 1 s
  przez REST API obu instancji (VPS → Deck 2,5 s, Deck → VPS 1,2 s); cofnięcie: `PATCH /rest/config/folders/yt-video {"fsWatcherDelayS":10}`.
* Testy: `fidbek_okno.rs` (plik, TTL, wrogi JSON, prywatność, zrzut przy „nie”, odpowiedź, znacznik wysyłki), `fidbek_window.rs` (maszyna, wyjście po zniknięciu pliku, wysyłka z/bez zrzutu i z `sesja`, znacznik, błędy, base64),
  `bridge_contract.rs` (komendy, argumenty, capability), `fidbek_tests` w `ui/tests/ui_tests.py` (popup na Decku i pulpicie, pad, klawiatura, wysyłka w tle, przegląd). Podgląd formularza bez Decka: `ui/fidbek.html?ui=deck` na makiecie.
  **Niesprawdzone na Decku**: fokus okna po `steam://rungameid`, Gamepad API w oknie fidbeku (w tym pętla pada i klawiatura ekranowa), wyjście przytrzymaniem B z hidraw, popup na zrzucie, powiadomienie demona po wysyłce, powrót do Konsole po wyjściu.

## Fidbek przez HTTPS po tailnecie (TASK-86.6; decyzja PC-013 w repo yt)

Prośby `fidbek*` (nagranie uwagi, zatwierdzenie, poprawka, lista, odrzucenie) idą jednym wywołaniem HTTPS do serwera yt-smart; pliki
w Syncthingu (`.spektilo/petoj/`) są **zapasem**. Włącza to wyłącznie config (pola chronione, domyślnie wyłączone → zachowanie jak dotąd):

```toml
fidbek_http_url   = "https://vps.example.ts.net/api/prosba"   # trasa `tailscale serve`, tylko tailnet, port 443
fidbek_token_file = "~/.config/diktilo/fidbek-token"                        # zwykły plik 0600, token Decka (osobny od innych)
```

- Kod: `crates/diktilo-core/src/fidbek_http.rs`. `fidbek::deliver()` (wspólne dla `send_request_timed` i `write_request`, więc dla demona
  i Tikety) woła `fidbek_http::try_deliver`: `Sent` = serwer przyjął, `Disabled` = kanał nie skonfigurowany, `Failed` = błąd → zapis pliku
  o tym samym `id` (serwer składa obie drogi przez `prosby.przyjmij()`, więc tiket powstaje raz).
- `POST` z limitem 6 s (połączenie 3 s), token **tylko w nagłówku** `X-Auth-Token` (oznaczony jako wrażliwy, nie trafia do logów ani
  `Debug`), bez przekierowań. Każdy błąd (sieć, 401/403/413/429/5xx, odpowiedź bez `stan`) = zapas plikowy. Plik tokenu: zwykły plik
  (bez dowiązania), bez uprawnień grupy/innych, ≥ 24 znaki — inaczej kanał jest pomijany z ostrzeżeniem w logu.
- **Odpowiedź leży w lustrze poza Syncthingiem:** `~/.local/state/diktilo-gui/fidbek-http/<id>.json` (0600, sprzątane po 7 dniach).
  Nie do `respondoj/` — ten sam plik pisze serwer i Syncthing zrobiłby pliki konfliktów. `fidbek::reply_path` wskazuje lustro (a gdy jest
  „w toku”, a plik z Syncthinga już ostateczny — plik), więc kod czytający odpowiedzi nie wie o kanale. Gdy serwer jeszcze pracuje,
  wątek w tle odpytuje `GET ?id=` co 1 s (do 150 s) i uaktualnia lustro. Lista lokalna Tikety (`tikety::list_local`) czyta też lustro.
- Zrzut ekranu dalej jedzie Syncthingiem (`.spektilo/fidbek/`) i nie blokuje tiketu — serwer w trybie propozycji w ogóle na niego nie
  czeka, pojedynczy tiket czeka najwyżej kilka sekund i dociąga zrzut później.
- Testy: `cargo test -p diktilo-core --lib fidbek_http` (atrapa serwera HTTP na 127.0.0.1; `http://` dozwolone tylko dla pętli
  zwrotnej) i `fidbek_http_fields_are_protected_and_validated` w `config.rs`. Na MacBooku — jak reszta (patrz „Budowanie”).
- Wdrożenie na Decka (po zgodzie): wydanie klienta (bump, build, Butiko), plik tokenu 0600 (token z 1Password, vault `robot`, wpis
  „yt-smart token Decka fidbek”; nie przez scp do configu), dwa pola w `config.toml`, restart `diktilo.service`. Pomiar:
  `python3 -m yt_smart.fidbek_czasy` w `~/utensili/yt` (mediany osobno dla kanału `http` i `plik`).

## Aplikacja Tikety (TASK-86, decyzja PC-013)

Pełnoekranowa aplikacja do przeglądu i poprawiania tiketów z fidbeku, zamiast okna fidbeku (`fidbek_okno`, wyłączone w configu Decka od 2026-11-21, bo zasłoniło ekran i nie dało się z niego wyjść). To **ta sama binarka** `diktilo-okno` uruchomiona jako osobny proces: `diktilo-okno --tikety` (albo `DIKTILO_TIKETY=1`), skrót Steam „Tikety” → `~/.local/bin/diktilo-okno-box --tikety` (wrapper przekazuje `"$@"`). Odrzucone: tryb wewnątrz okna fidbeku, osobna binarka Tauri, nakładka (PC-013).

* **Tryb procesu** (`src-tauri/src/main.rs`, `tikety::mode_from`): własna blokada jednej instancji w podkatalogu `diktilo-tikety` (obie aplikacje mogą działać naraz), zawsze **tylko-interfejs** (`BackendOptions.interface_only`; demona nie ma, dyktuje usługa przez `ctl`, `ui = Deck` ⇒ `start plik`, wynik zdarzeniem `result`), bez traya, bez obserwatora `fidbek-okno.json`. Plugin `diktilo-ui` dostaje `tikety::init_script`: `window.__DIKTILO_APP__ = "tikety"` i `location.replace('tikety.html')` zanim zadziała `index.html`. Klasa okna zostaje `diktilo-okno` (pigułka nakładki nie zasłania, usługa nie dubluje dyktowania — wpis `aplikacje.diktilo-okno = []` w `przyciski.json`).
* **Wyjście = przytrzymanie B, stuknięcie B tylko cofa** (lekcja z okna fidbeku: zawsze można wyjść; poprawka UX 2026-11-21: pojedyncze B wyrzucało z aplikacji zbyt łatwo). (1) UI: B (przycisk pada 1 albo Escape z układu Steam Input) obsługiwane PRZED wszystkim innym — `bDown`/`bUp` w `tikety.js`: przytrzymanie `HOLD_MS` = 1,5 s (pasek „Trzymaj dalej, żeby wyjść…” po 0,2 s) → `tikety_wyjdz`, także przy otwartej klawiaturze, w trakcie wysyłki i po błędzie; stuknięcie = krok wstecz (`stepBack`: pytanie o odrzucenie → podgląd zrzutu → klawiatura → edycja bez zapisu → na liście tylko komunikat, jak wyjść). Test/mock skracają próg przez `window.DIKTILO_TK_HOLD_MS`; (2) powłoka sprawdza `Shell::should_exit` co 200 ms → `quit`, a po `TIKETY_EXIT_DEADLINE` (3 s) `process::exit(0)` nawet gdy Tauri/WebKit stoi; (3) **przytrzymanie B 1,5 s czytane z pada w Rust** (`tikety::spawn_b_hold_watch`, te same `pad::detect/open_device/spawn_reader` co fidbek, `BTN_EAST` 305 także z hidraw Decka; czysta struktura `HoldB`) → natychmiast `process::exit(0)`, niezależnie od WebView; (4) `Guard`: brak pierwszego pulsu UI w 90 s, brak pulsu przez 60 s albo 15 min bez akcji usera → wyjście. Szkic poprawki zostaje w `localStorage` (`diktilo.tikety.szkic`, 24 h, z try/catch).
* **Komendy** (`diktilo-tauri-glue/src/tikety.rs`, w `COMMANDS` + capability + `bridge.js` + `mock.js` + `bridge_contract.rs`): `tikety_lista` (lokalnie z `<root>/.spektilo/respondoj/`: uwagi `fidbek`, zatwierdzenia `<id>-zatw`, poprawki `fidbek_popraw`; od razu, bez sieci), `tikety_odswiez` (prośba `fidbek_lista`), `tikety_odpowiedz {id}` (stan dowolnej prośby: waiting/pending/done/failed), `tikety_zatwierdz {id, chosen, edits}` (`fidbek_zatwierdz` ze `zmiany`), `tikety_popraw {app, ticket, title?, description?, source?}` (`fidbek_popraw`), `tikety_zrzut {id}` (archiwum → katalog stanu → kopia Syncthinga, data URL ≤ 4 MiB), `tikety_odrzuc {id}` (uwaga znika z listy tego Decka: znacznik `odrzucone-<id>` w katalogu stanu, ten sam co w przeglądzie nakładki; `tikety_lista` pomija je i zwraca `odrzucone: [id]`, UI filtruje też listę z serwera), `tikety_anuluj {app, ticket, source?}` (prośba `fidbek_anuluj` — serwer archiwizuje założony tiket; **handler po stronie serwera `~/utensili/yt` jeszcze trzeba dodać**, do tego czasu odrzucanie uwagi z założonym tiketem kończy się komunikatem błędu i uwaga zostaje), `tikety_puls {input}`, `tikety_wyjdz`. Walidacja po stronie Rust jak na serwerze (tytuł 1–100 znaków w jednej linii, opis ≤ 1500, slug aplikacji, numer tiketu).
* **Archiwum zrzutów** (`fidbek_okno::archive_shot`): po wysyłce/odrzuceniu uwagi lokalny zrzut idzie do `<katalog stanu>/zrzuty/<id>.png` (0700, ≤ 30 plików i 7 dni), bo serwer zabiera kopię z folderu Syncthinga; stąd podgląd starszych uwag.
* **Znaczniki czasu** (TASK-86.6): prośba `fidbek` niesie `czasy` (`zapis`, `tekst`, `nagranie_koniec`; `fidbek::send_request_timed`), serwer dopisuje `dotarla`/`podjeta`/`gotowe`; raport `python3 -m yt_smart.fidbek_czasy` w `~/utensili/yt`. Cron próśb odpytuje co 3 s (było 15).
* **UI** (`ui/tikety.html`, `css/tikety.css`, `js/tikety.js`): 1280×800 bez przewijania, 22/18 px. Lewa kolumna = lista uwag z odznaką stanu (Do zatwierdzenia / numer tiketu / Błąd / W toku), prawa = miniatura zrzutu, transkrypcja i propozycje (pole wyboru) albo założone tikety. Edycja (tytuł + opis) z klawiaturą ekranową `keyboard.js` (opcja `doneKey: 'View'`, B ma własny podpis „Zamknij”; stuknięcie B zamyka klawiaturę, przytrzymanie wychodzi) i dyktowaniem L2. **Sterowanie**: L1/R1 poprzednia/następna uwaga, ↑↓ wpis, R2 zaznacz propozycję, A zatwierdź zaznaczone (przy założonym tikecie: popraw), X popraw, L2 dyktuj poprawkę, Y podgląd zrzutu, View odśwież/wróć, ≡ na liście **odrzuć uwagę** (pytanie „Odrzucić tę uwagę?”: A tak, View/B nie; w edycji ≡ zapisuje), **B stuknięcie = wstecz, przytrzymanie = wyjście**. Podpowiedzi (`hintItems`): każdy przycisk ma własny opis, a przyciski w jednej pozycji stoją z jawnym „/” (alternatywa, np. „L1 / R1 uwaga”) — dwa chipy obok siebie bez znaku wyglądały jak akord; to samo dla klawiatury ekranowej („L2 / R2 Kursor”). **L4/R4/L5/R5 nie są używane** (L4/R4 przełączają aplikacje, L4+R4 to skrót fidbeku). Wejście: Gamepad API (X/Y zamienione w trybie Deck jak w `fidbek.js`) ORAZ klawisze z układu Steam Input (Enter, Escape, F4 X, F6 Y, F7/F8 L1/R1, F2 L2, F9 R2, F5 View, F10 ≡, strzałki). Makieta: `tikety.html?ui=deck` (`?tikety=pusto|blad|wolno`).
* **Skrót Steam i układ** (`deck/tikety/tikety_deck.py`, wzór `kodi-deck`; klocki z `~/aparati/steamdeck/wspolne`, ścieżka w `STEAMDECK_WSPOLNE`): skrót „Tikety” + układ „Tikety” (szablony neptune i typy zwykłych padów), L4/R4/L5/R5 bez wiązań, akord View+≡ wyciszony. **Nie jest wgrywany na Decka** — tylko `--dry-run` / `--print-layout`; wgranie wymaga restartu Steama (zgoda usera). Testy: `python3 deck/tikety/test_tikety_deck.py`.
* **Dostarczenie**: wymaga wydania (podbicie wersji `[workspace.package]` + `Cargo.lock` ×2, build okna `scripts/build-tauri-x86_64.sh`, `publish-deck.sh`) — nie zrobione w TASK-86 (czeka na zgodę usera).
* **Niesprawdzone na Decku**: cały przepływ pod gamescope, wejście Gamepad API vs klawisze Steam Input w tym oknie, fokus po `steam://`/skrócie, przytrzymanie B z hidraw Decka, dyktowanie L2 przez `ctl`, wygląd klawiatury ekranowej z podpowiedzią „View Gotowe”, to czy Steam Input trzyma klawisz Escape wciśnięty przez cały czas przytrzymania B (UI mierzy keydown→keyup; gdyby Steam wysyłał tylko krótki impuls, wyjście zapewnia przytrzymanie B z hidraw w Rust).
* Testy: `tikety.rs` (lista lokalna, odpowiedzi, prośby, zrzut, `Guard`, `HoldB`, tryb procesu), `fidbek.rs`/`fidbek_okno.rs` (czasy w prośbie, archiwum zrzutów), `ui/tests/ui_tests.py` (`DIKTILO_UI_ONLY=tikety`).

## Hotkey (TASK-41)

`hotkey/` (async, tokio; bez bibliotek systemowych):
`HotkeySpec::parse(&cfg.hotkey)` → `select_backend(cfg.hotkey_backend, &spec).await?` →
`.start(spec).await?` → `HotkeyStream` (`recv().await` → `HotkeyEvent::{Pressed, Released}`;
`into_parts()` → `(mpsc::Receiver, TaskGuard)` — strażnik trzyma backend przy życiu) →
`machine::run(rx, PttMachine::new(PttConfig::from_config(&cfg)), clock, actions_tx)` →
`PttAction::{Start, Stop(StopReason::{User, Timeout, ReleaseLost})}`.

- `spec.rs`: „F9”, „Ctrl+Alt+Space”, „Super+D”, „KEY_F9”, „RightCtrl” (ostatni człon = klawisz,
  reszta = Ctrl/Alt/Shift/Super). Tabela nazw → kody `input-event-codes.h` + keysym XKB;
  `xdg_trigger()` → `preferred_trigger` portalu („CTRL+ALT+space”, Super → `LOGO`).
- `machine.rs` — czysta maszyna (każde wejście niesie `now`, `deadline()`/`tick()`), czas przez
  `enhance::Clock`. `hotkey_mode` = `push_to_talk` (domyślny) | `toggle`. Powtórzenia (evdev
  value=2, zdublowane `Activated`) ignorowane. Debounce `hotkey_debounce_ms` (30): w PTT stop
  zapada po `debounce` puszczenia (ponowne wciśnięcie w oknie = drganie, nagrywamy dalej);
  w Toggle wciśnięcie < debounce od przełączenia ignorowane. Bezpiecznik
  `hotkey_max_recording_secs` (120) → `Stop(Timeout)`, w PTT stan „zatrzaśnięty” do `Released`.
  `Pressed` przy „wciśniętym” klawiszu po ≥1 s ciszy = zgubione puszczenie (PTT: stop
  `ReleaseLost`; Toggle: zwykłe przełączenie). Zamknięty strumień w trakcie → `Stop(ReleaseLost)`.
- `hotkey_backend` = `auto` (portal → evdev) | `portal` | `evdev`; błąd `auto` wymienia powód
  porażki każdej próby. Próba portalu = cały handshake (probe + `CreateSession` +
  `BindShortcuts`, `PortalBackend::establish`) w `select_backend`, więc portal, który nie
  przypisał `diktilo-ptt`, w `auto` kończy się spadkiem na evdev (`select_backend_with` =
  wersja z wstrzykiwanymi próbami, testowalna). Przed pierwszym wywołaniem portalu:
  `org.freedesktop.host.portal.Registry.Register("diktilo")` (zgodne z `diktilo.desktop`;
  błąd ignorowany). Realne działanie do potwierdzenia na Decku (KDE).
- `portal.rs`: `org.freedesktop.portal.GlobalShortcuts` przez `zbus` (feature `tokio`, bez
  libdbus). Sonda = właściwość `version` (timeout 3 s). `CreateSession` (`handle_token`,
  `session_handle_token`) → `BindShortcuts` (`diktilo-ptt`, `description`, `preferred_trigger`)
  → `Activated`/`Deactivated`. Na `Request.Response` subskrybujemy PRZED wywołaniem (ścieżka
  liczona z unikalnej nazwy + tokenu); `session_handle` jako `s` lub `o`. KDE może pokazać okno
  potwierdzenia skrótu; ostateczne klawisze wybiera użytkownik w Ustawieniach → Skróty.
- `evdev.rs`: klawiatury z `/proc/bus/input/devices` (EV_KEY + bit klawisza w `B: KEY=`), wątek
  na urządzenie czyta surowe `struct input_event` (24 B na 64-bit), `KeyMatcher` wymaga
  dokładnego zestawu modyfikatorów (F9 ≠ Ctrl+F9). Bez `EVIOCGRAB` (klawisz trafia też do okna)
  i bez hotplugu (urządzenia wybierane przy starcie). Brak uprawnień → `Io(PermissionDenied)`
  z podpowiedzią: Deck `sudo usermod -aG input deck` + ponowne zalogowanie.
- X11 `XGrabKey` świadomie pominięty — evdev działa też pod X11.

Testy: `tests/hotkey_machine.rs` (maszyna + `machine::run` z `MockHotkey` i `ManualClock`),
`tests/hotkey_spec.rs`, `tests/hotkey_evdev.rs` (syntetyczne bajty, fałszywy plik urządzenia,
przykładowy `/proc/bus/input/devices`), `tests/hotkey_portal.rs` (budowanie żądań, parsowanie
odpowiedzi/sygnałów bez D-Bus).

Ręczny test na Decku (Desktop Mode, Konsole):

```bash
cargo run --example hotkey_probe                       # auto: portal → evdev
cargo run --example hotkey_probe -- --backend portal F9
cargo run --example hotkey_probe -- --backend evdev F9 # wymaga grupy input
cargo test --test hotkey_portal portal_live -- --ignored --nocapture
```

## Demon (TASK-43)

`app::App::new(AppDeps).run(shutdown)` — wszystkie zależności wstrzykiwane (`AppDeps`:
`hotkey: Box<dyn HotkeyBackend>`, `audio: AudioSource::{Detect, Command}`, `RealtimeConfig`,
`Enhancer`, `Paster`, `Arc<dyn Notifier>`, `Arc<dyn Clock>`, `max_pending`, `rescue_dir`,
opcjonalny kanał `JobReport`). Produkcyjnie `AppDeps::from_config(cfg, backend)`.

- Start: `Recorder` + `RealtimeSession::start` w tle (audio buforowane w `pcm` i dosyłane po
  połączeniu — połączenie nie blokuje nagrywania) + `Enhancer::begin()`. Co `poll_interval`
  (100 ms) `poll_events()`; zmiana `live_text()` → `PrewarmSession::update`.
- Stop (każdy `StopReason` tak samo) → zadanie per nagranie: `Recorder::stop` + dopięcie
  ogona chunków → `finish()` (fallback batch w środku) → `PrewarmSession::finish` → wynik do
  workera wklejania. **Kolejkowanie**: wciśnięcie w trakcie przetwarzania od razu nagrywa;
  transkrypcje równolegle, wklejanie FIFO; przy `max_pending` (3) czekających — odrzucenie
  z powiadomieniem (nic nie nagrano, nic nie ginie).
- Odporność: brak/awaria narzędzia audio → `AudioFailed` z podpowiedzią, demon żyje (awaria
  w trakcie — przetwarzamy to, co nagrano); wklejenie nieudane → tekst w schowku
  (`ClipboardOnly`); nic nie zadziałało → tekst do `~/.local/state/diktilo-gui/tekst-*.txt`
  (`$DIKTILO_STATE_DIR` nadpisuje; **nie** `~/.local/state/diktilo` — patrz TASK-47 niżej);
  transkrypcja nieudana → `nagranie-*.wav` tamże. SIGINT/SIGTERM: trwające nagranie jest
  przetwarzane, kolejka dokończona (≤ `shutdown_grace`, domyślnie 30 s); po tym czasie
  każde niedokończone zadanie jest zapisywane z rejestru `Ctx::inflight` (nagranie WAV albo
  gotowy tekst) + powiadomienie (TASK-45/A4). Unit systemd: `TimeoutStopSec=45`.
- Odrzucony start (pełna kolejka / błąd audio) → `PttFeedback::StartRejected` do maszyny
  (`machine::run_with_feedback`, `PttMachine::start_rejected`) — w toggle następne
  wciśnięcie znów startuje (A12).
- Powiadomienia (`app/notify.rs`): `NotifySend` = podproces `notify-send` (brak → tylko log),
  jedno na zmianę stanu: start → przetwarzanie → wynik/błąd; start/przetwarzanie z hintem
  `transient`. Summary/body są escapowane (`escape_markup`: `&`, `<`, `>`), bo serwery
  powiadomień traktują body jako markup. `MockNotifier` do testów.
- CLI: `diktilo [run] [--print-config]` (maskuje każde `*_api_key` jako `***`), `diktilo record-test [S] [PLIK]`, `diktilo config-path`.
  Błąd backendu skrótu → log z diagnostyką `select_backend` + podpowiedzi, kod wyjścia 1.

Testy: `tests/app_e2e.rs` (MockHotkey + `ManualClock`, fałszywe audio `sh -c 'cat pcm; …'`,
`SpeachesMock`/`spawn_batch_server` z `tests/common/ws.rs`, `LlmMock` z `tests/common/mod.rs`,
fałszywe `wl-copy`/`wtype`), `tests/app_config_example.rs`, `tests/app_regress.rs` (TASK-45:
zwis sieci + 16 MB audio, ratunek przy zamknięciu, toggle po odrzuconym starcie).

Na Decku (Desktop Mode, Konsole): `cp docs/config.example.toml ~/.config/diktilo/config.toml`
(uzupełnij `llm_api_key`), `cargo run --release -- run` → trzymaj F9, mów, puść → tekst
wpisany w aktywne okno + powiadomienie.

## API dla GUI (TASK-47)

`diktilo_core::api` — wszystko serializowalne serde (JSON dla Tauri):

- **Zdarzenia** `Event` (`#[serde(tag = "type")]`): `State { state: Idle|Recording|Processing|Done|Error }`,
  `LiveText { text }`, `Level { rms }` (RMS 0–1, okno 1200 próbek = 50 ms → ~20 Hz, liczone po
  próbkach), `Result { job, raw_text, text, source, duration_secs, language, time }`,
  `Error { message }` (po polsku). Kanał `tokio::sync::broadcast` (`EVENT_CAPACITY` 256).
  Powstają w pętli demona: `App::with_events(tx)`; stan wynika z tych samych miejsc co
  powiadomienia (`events_for(&Notification)` w `app/mod.rs`) — bez zdarzeń (CLI) demon
  działa identycznie. `Result` (+ wpis historii) idzie PRZED wklejeniem.
- **Komendy** `Core::new(CorePaths)` / `Core::from_env()`; `core.attach(App::new(deps))` podpina
  zdarzenia, kanał `ControlCommand::{Start, Stop, Cancel}` (`App::with_control`) i historię
  (`App::with_history`, id trybu domyślnego). Async: `start_recording`/`stop_recording`/
  `cancel_recording` (bez demona → `CommandError::NotRunning`), `get_config` (klucze `*_api_key`
  jako `"***"`), `set_config` (walidacja `Config::validate` → `CommandError::Invalid(Vec<FieldError>)`;
  `"***"` = zachowaj zapisany klucz — tylko przy niezmienionym powiązanym adresie, patrz „Bezpieczeństwo”; zapis atomowy `0600` tylko do `CorePaths::config`),
  `list_modes`/`add_mode`/`update_mode`/`remove_mode`/`set_default_mode`,
  `list_targets`/`add_target`/`update_target`/`remove_target`, `history_list`/`history_search`/
  `history_delete`/`history_count`. Stop/anuluj z okna wysyła do maszyny skrótu
  `PttFeedback::StartRejected` (toggle nie „myśli”, że nagrywa); start z okna maszyny nie
  informuje — w toggle po starcie z okna pierwsze wciśnięcie skrótu jest ignorowane.
- **Tryby** (`modes.rs`, `~/.config/diktilo/tryby.toml` obok configu, `$DIKTILO_MODES`):
  `OutputProfile { id, name, icon, output: paste|clipboard|file|command|url, save_target,
  enhance, llm_prompt, language }`, `SaveTarget { id, name, icon, type = file{directory,
  filename_template, format, append} | command{command} | url{template} }`, `default_mode`.
  Brak pliku = wbudowany „Wklej”. Walidacja: id `[a-z0-9_-]{1,64}`, cel o pasującym rodzaju,
  katalog `/…` lub `~/…` bez `..` i nie w `~/.local/state/diktilo`, szablon tylko z
  `{date}`/`{time}`/`{datetime}`/`{slug}`, URL tylko http(s). `render_filename` gotowe;
  **wykonanie celów (`deliver_to_target`) to stub**, demon jeszcze nie stosuje trybów
  (prompt/język/wyjście) — tylko zapisuje id trybu w historii.
- **Historia** (`history.rs`): `~/.local/share/diktilo/historia.jsonl` (`$DIKTILO_DATA_DIR`,
  `XDG_DATA_HOME`), katalog `0700`, plik `0600` (zaostrzane przy każdym dopisaniu). Rekord:
  `id` (ULID-like, `util::new_id`), `time` (RFC 3339 UTC), `raw_text`, `final_text`, `mode`,
  `duration_secs`, `language`, `source` (`realtime|batch|local`). Dopisanie = `O_APPEND` +
  `sync_data`; usunięcie = przepisanie atomowe (uszkodzone linie zachowane); lista/szukanie od
  najnowszych z `offset/limit` (`HistoryPage { items, total }`); szukanie po `util::fold`
  (wielkość liter + diakrytyki PL/EO/zachodnie) w surowym i końcowym tekście.
  **Usługa pisze, okno czyta (TASK-65.2):** `diktilo run` (CLI) podpina magazyn przez
  `api::attach_history(app, &CorePaths::from_env())` — ten sam `historia.jsonl` (`DIKTILO_DATA_DIR` /
  `XDG_DATA_HOME`, w distroboksie ten sam HOME) i id trybu domyślnego z `tryby.toml`, tak jak `Core::attach`
  w oknie. Między procesami dopis i usunięcie wyklucza advisory `flock` na `historia.jsonl.lock` (plik
  zostaje obok magazynu, 0600); odczyt nie blokuje (dopis `O_APPEND` jedną linią + atomowa podmiana pliku;
  ułamek linii jest pomijany). Okno w trybie interfejsu dostaje `result` z mostu `stato.json` (usługa zapisuje
  historię PRZED wklejeniem, więc wpis już jest) → Start odświeża listę/liczniki, Historia przeładowuje
  się, gdy lista jest na górze i wybrany jest pierwszy wpis (inaczej nowy wpis jest po ponownym wejściu na ekran).
- **Katalogi** (`paths.rs`): NIGDY nie zapisuj do `~/.local/state/diktilo/` — to stara usługa
  Python na Decku (FIFO `ctl`, `stato.json`, WAV). Stan = `~/.local/state/diktilo-gui/`.

Testy: `tests/api_events.rs` (kolejność zdarzeń, RMS, tekst na żywo, komendy start/stop/anuluj
z historią, błąd transkrypcji, brak klucza w JSON zdarzeń — na mockach jak `app_e2e`),
`tests/api_core.rs` (config: maskowanie/zachowanie kluczy/walidacja/0600, odmowa przypięcia klucza do zmienionego adresu, blokada klucza po http do niezaufanego hosta; tryby: CRUD,
walidacja, TOML/JSON; historia: dopisz/lista/paginacja/szukaj/usuń/0600/polskie znaki);
jednostkowe w `api.rs`, `paths.rs`, `util.rs`, `app/mod.rs`.
Regresje przeglądu TASK-57: `tests/review_regress.rs` (F1 pola chronione/ścieżki/port, F2 przekierowania, F3 historia
po przerwanym dopisie, F5 cel `command`, F6 pad bez treści pliku, F9 blokada demona), `crates/diktilo-tauri-glue/tests/glue_review.rs`
(F4 `Lagged`, F7 cache trybu, F9 demon okna bez blokady).

## Okno Tauri (TASK-55)

Powłoka `src-tauri/src/main.rs` (bin `diktilo-okno`) jest cienka; logika w `crates/diktilo-tauri-glue/`
(czysty Rust, testy na VPS bez okna):

- **Komendy**: `command_names.rs::COMMANDS` = jedno źródło prawdy (dyspozytor + `src-tauri/build.rs`
  przez `include!` → `tauri_build::AppManifest::commands` → uprawnienia `allow-<komenda>`). Powłoka ma
  jeden `invoke_handler`: nazwa z `COMMANDS` → `GuiCore::dispatch(nazwa, args JSON)` → `Core::*`.
  Nazwy/argumenty = `ui/js/bridge.js` (test `bridge_contract.rs` czyta bridge.js, capability i
  `tauri.conf.json`). Błędy = `CommandError` serde (`{kind, detail}`), złe argumenty → `invalid`
  z polem `args`/`config`. `get_config` = `Config` (maskowany) + `version` + `finish_chips` (pusta lista —
  rdzeń nie ma skrótów zakończeń) + `hotkey_label`/`hotkey_kind` (`UI_EXTRA_KEYS`; TASK-65.3); `set_config`
  usuwa te klucze przed odczytem `Config`. **Etykieta skrótu** liczy rdzeń (`hotkey::label::hotkey_label(&Config)`):
  `hotkey_backend = "pad"` → kombinacja z `ButtonMap` (`pad_buttons_file` albo `~/.config/diktilo/przyciski.json`,
  brak/błędny plik = domyślne) po ludzku („View + Menu na padzie”; wyjątek z pliku jako „…, w Konsole: L2”; aplikacje z pustą
  kombinacją pominięte; treść pliku NIE idzie do UI, tylko etykieta), `auto|portal|evdev` → `hotkey` („Ctrl + Alt + Space”),
  pusty `hotkey` → `none` + „brak skrótu — ustaw w Ustawieniach”. `hotkey_kind` = `pad|key|none`. Start (`views.js`) tylko wyświetla
  etykietę (+ dopisek z `hotkey_mode`); TASK-59.2/59.4 mają brać ten sam `hotkey_label`.
  `terminal_theme` (TASK-80) = `{dark: bool|null}`: jasność tła domyślnego profilu Konsole (`overlay::theme::default_terminal_is_dark`; nie `Session.profile`, bo okno z fokusem to nie Konsole) — okno w trybie Deck i „Auto” idzie za nią zamiast za `prefers-color-scheme` (pod gamescope zawsze jasny); `ui/js/theme-follow.js`.
  `get_state` = ostatni stan ze zdarzeń (śledzony w glue); rdzeń ma autorytatywny stan (`Core::current_state`,
  `watch` ustawiany w `Ctx::emit` przy `Event::State`) — `pump` po `RecvError::Lagged` emituje go jako `state` (F4).
  Id trybu domyślnego dla `result.mode` w pamięci `GuiCore` (`default_mode()`), wczytany przy starcie i odświeżany
  przez `list_modes`/`add_mode`/`update_mode`/`remove_mode`/`set_default_mode` — bez odczytu `tryby.toml` na wynik (F7). Strony historii ≤ 1000.
  **Nie ma** (ukryte przez `Bridge.caps` w Tauri): `reorder_modes`, `paste_text`, `list_audio_devices`/`mic_test` (`caps.audio`, TASK-66.5: lista mikrofonów, miernik, test; do czasu ich powstania `audio_device` to pole tekstowe), `copy_to_clipboard` (`caps.clipboard`, TASK-66.6: „Kopiuj tekst” w oknie fidbeku; bez niej `navigator.clipboard`).
- **Zdarzenia** (`events.rs`): `Event` → nazwa + sam payload: `state{state}`, `live_text{text}`,
  `level{rms}`, `result{raw, final, source, duration_s, mode, language, job, time}`, `error{message}`
  (`mode` = id trybu domyślnego). `pump` dosyła syntetyczne `idle` po `done` (2,8 s) / `error`
  (4,5 s) — rdzeń wraca do `idle` sam tylko po anulowaniu. Szóste zdarzenie `service` (stan usługi, TASK-65.1) nie
  pochodzi z `Event` — emituje je `service::watch`.
- **Okna** (`tauri.conf.json`): `main` (`index.html`) i `recorder` (`recorder.html`, 500×170, bez
  dekoracji, przezroczyste, zawsze na wierzchu, bez paska zadań, bez fokusu, ukryte). Panel pokazywany
  przy `state != idle`, chowany na `idle`, pozycja `window::recorder_position` (środek, 24 px nad dołem).
- **Demon** (`daemon.rs`): jak `diktilo run` (`select_backend_for` → `AppDeps::from_config` →
  `core.attach(App)`), w runtime Tauri. Skrót globalny nie wystartował → demon z pustym backendem
  (`MockHotkey`), zdarzenie `error` + powiadomienie; przyciski okna/tray działają. Zmiany configu z
  okna (desktop z własnym demonem) działają po ponownym uruchomieniu okna. Powłoka woła `daemon::run_backend`
  (rola okna, niżej); `run_daemon` = `lock_daemon` + `run_daemon_locked`.
- **Okno jako interfejs usługi** (TASK-65.1, `service.rs` + `daemon::run_backend`): **`DIKTILO_INTERFACE_ONLY=1`**
  (`1`/`true`/`yes`/`tak`; na Decku w `~/.local/bin/diktilo-okno-box`) = tryb tylko-interfejs: okno NIGDY nie startuje
  demona ani nie bierze `daemon.lock`, dyktuje usługa systemd `diktilo.service`. Bez flagi okno bierze blokadę jak dotąd;
  gdy jest zajęta (`Busy`), też przechodzi w tryb interfejsu (zamiast jednorazowego `error` i fałszywego „Gotowy”);
  błąd `Io` blokady → `error` jak dotąd + tryb interfejsu. `GuiCore::set_service_link` przełącza dyspozytor:
  `start/stop/cancel_recording` → FIFO `ctl` mostu (`start wpisz`/`stop`/`cancel`; w trybie Deck Nagrywaj wysyła `start plik` —
  fokus ma samo okno, więc nic się nie wkleja, a wynik widać w oknie — `service::start_ctl`, `BackendOptions::ui`; otwarcie `O_NONBLOCK`, tylko FIFO;
  bez czytelnika → `NotRunning`), `get_state` z mostu, nowe komendy `get_service` (`ServiceStatus`: `interface, forced,
  running, starting, pid, activity, bridge, control, message, apply, apply_message`; z własnym demonem `interface:false`)
  i `start_service`. **Stan** (`ServicePaths::snapshot`, co `POLL` = 500 ms): `daemon.lock` sprawdzany bez `flock`
  (`probe_lock`: wpis `FLOCK` w `/proc/locks` po inode pliku — urządzenie albo pid z pliku muszą się zgadzać; zapasowo
  pid z pliku żyje i `/proc/<pid>/comm` zaczyna się od `diktilo`, np. inna przestrzeń pid w kontenerze) + `stato.json`
  z `app_bridge_dir` configu (czytany tylko przy działającej usłudze). `StatoFollower` zamienia zmiany `stato.json` na
  zwykłe `Event` (`State`/`LiveText`/`Result`/`Error`) wstrzykiwane do kanału rdzenia (+ `state_sender`), więc ekrany
  i `pump` działają jak z własnym demonem; stary wynik przy starcie okna nie jest nowym zdarzeniem. **Uruchom usługę**:
  trait `ServiceManager` (`start`/`restart`), w powłoce `SystemdUser` = zbus na magistrali sesji →
  `org.freedesktop.systemd1.Manager.StartUnit/RestartUnit("diktilo.service", "replace")` (`UnitAction`; jednostka na
  sztywno, nigdy z WebView; bez powłoki; z distroboksa działa, bo `/run/user/<uid>/bus` jest wspólny). Brak blokady
  `START_TIMEOUT` (15 s) po starcie → komunikat z `journalctl --user -u diktilo`.
- **Zmiany ustawień w usłudze** (TASK-65.4, `service::ApplyMachine`, czysta maszyna z czasem z zewnątrz): po udanym
  `set_config`/`add|update|remove_mode`/`set_default_mode`/`add|update|remove_target` (`GuiCore::saved` →
  `ServiceLink::config_saved`) okno zleca **`RestartUnit diktilo.service`** — wariant „restart usługi”, nie
  przeładowanie na żywo, bo fidbek, nakładka (`spawn_with_notes`) i most są tworzone raz w `run_daemon`/`cli run_daemon`;
  restart odtwarza je spójnie. Restart tylko gdy: tryb wymuszony flagą (desktop z cudzym demonem → `apply: manual`),
  most jest (bez `stato.json` nie wiadomo, czy trwa nagranie → `manual`), od ostatniego zapisu i od wejścia w bezczynność
  minęło `QUIET` (1,5 s; Ustawienia zapisują pole po polu → jeden restart na serię). Bezczynność = `stan` mostu
  `bezczynny`/`gotowe`/`blad` (nieznany = zajęty). Wyścig: `confirm` na świeżym odczycie tuż przed D-Bus — gdy nagranie
  ruszyło, bez restartu i czekanie dalej (okno ms między odczytem a `RestartUnit` zostaje). Potem `applying` aż usługa
  zniknie i wróci albo zmieni pid → `applied` (8 s, potem `none`); `RESTART_TIMEOUT` 20 s → `failed`; zapis w trakcie
  restartu → kolejny restart; usługa nie działa → `applied` (wczyta przy starcie). UI: `ui/README.md` → „Okno jako
  interfejs usługi”. Testy: `service.rs` (sonda `/proc/locks`, follower, maszyna: nagranie blokuje, debounce, wyścig,
  brzegi), `tests/glue_service.rs` (tryb tylko-interfejs bez blokady i bez demona, zajęta blokada → stan na żywo bez
  `error`, start przez atrapę menedżera, FIFO `ctl`, zapis → atrapa usługi wczytuje nowy config, zapis w trakcie nagrania
  czeka na idle).
- **Tray**: menu Start/Stop, Otwórz, Wyjdź. `tray-icon` ładuje `libayatana-appindicator3.so.1` albo
  `libappindicator3.so.1` przez dlopen i PANIKUJE bez nich — powłoka sprawdza je wcześniej (`dlopen`),
  a pod gamescope (`GAMESCOPE_WAYLAND_DISPLAY`/`XDG_CURRENT_DESKTOP`) lub z `DIKTILO_NO_TRAY` traya
  nie tworzy. Z trayem zamknięcie okna chowa je; bez traya kończy aplikację (demon dokańcza kolejkę ≤ 35 s).
- **Jeden demon** (F9, TASK-57): `diktilo_core::daemon_lock::DaemonLock` = flock na `<state_dir>/daemon.lock`
  (`~/.local/state/diktilo-gui/`, katalog `0700`, plik `0600`, w środku pid; katalog starej usługi odrzucany).
  Brana PRZED wyborem backendu skrótu i trzymana przez `App::run` (`App::with_daemon_lock`) — w CLI (`diktilo run`:
  „diktilo już działa (pid …) — zatrzymaj je albo użyj okna”, kod 1) i w oknie (`daemon::run_backend`: `Busy` → okno
  jako interfejs tamtego demona — stan z blokady i mostu, przyciski przez `ctl`, patrz „Okno jako interfejs usługi”;
  `Io` → `lock_daemon`: zdarzenie `error`). Jądro zwalnia flock przy
  końcu procesu (także SIGKILL), stary plik nie blokuje.
- **Tryb Deck** (TASK-65.5, `window::ui_mode`): `DIKTILO_UI=deck|desktop` jawnie, inaczej Deck pod gamescope
  (`is_gamescope`: `GAMESCOPE_WAYLAND_DISPLAY` niepusty albo `XDG_CURRENT_DESKTOP` zawiera gamescope; z tej samej funkcji
  korzysta `tray_wanted`). W trybie Deck powłoka rejestruje plugin `diktilo-ui` bez komend, tylko z `js_init_script`
  (`window.__DIKTILO_UI__ = "deck"`, WebKit user script przed skryptami strony, poza CSP, bez wpisu w capability).
  Okno `main` pełnoekranowe i bez dekoracji (`setup`); panelu `recorder` nie pokazujemy, bo nakładkę ma usługa systemd.
  UI: `ui/README.md` → „Tryb Deck” (stronicowanie `js/deck.js` zamiast przewijania). Testy: `window.rs` (`ui_mode_*`),
  `ui/tests/ui_tests.py` (sekcja Deck, każdy ekran w 1280x800 bez przewijania).
  **Obsługa padem w trybie Deck** (TASK-65.6, `ui/js/padnav.js`, opis w `ui/README.md` → „Tryb Deck: obsługa padem”): sygnał pada
  trafia do UI przez **W3C Gamepad API WebKitGTK** (libmanette w distroboksie; pod gamescope Steam daje grze wirtualny pad) — bez nowych
  komend, uprawnień ani kodu w Rust; zapasowo Steam Input → klawiatura (ta sama ścieżka) albo przyszłe zdarzenie rdzenia `nav`. Okno używa
  d-pad/drążka, A, B, L1/R1 (ekrany), L2/R2 (strony); **nie używa View/Steam/L3/R3** (X/Y wolne), a **≡ tylko przytrzymane bez View** = ściągawka skrótów (`ui/js/sciagawka.js`, zamiast dawnej legendy na dole okna; opis w `ui/README.md`). **Podział z usługą**: usługa
  (`hotkey_backend = "pad"`) czyta pad niezależnie przez evdev/hidraw (bez `EVIOCGRAB`, więc oba procesy widzą te same wciśnięcia) i wybiera
  kombinację po klasie okna z fokusem (`pad.rs` `combo_for`, `focus.rs`). Okno ma WM_CLASS **`diktilo-okno`**, więc w `przyciski.json` na Decku
  wpis `"aplikacje": {"diktilo-okno": []}` wyłącza nagrywanie z pada, gdy okno ma fokus — nawigacja nigdy nie nagrywa, a nagrywanie z okna idzie
  przyciskiem **Nagrywaj (A)** przez most `ctl` (`start plik`). Bez tego wpisu domyślne View+Menu i tak nie kolidują z nawigacją (okno ich nie
  używa), ale wciśnięte w oknie nagrałyby z wklejaniem do okna. Fidbek (L5+R5 / Y+L4+R4) działa w oknie jak wszędzie (sekcja `fidbek` jest osobna).
- **Jedna instancja** (`single_instance.rs`, bez pluginu): `File::try_lock` na
  `$XDG_RUNTIME_DIR/diktilo-okno.lock` (inaczej katalog stanu) + gniazdo `diktilo-okno.sock`;
  drugie uruchomienie wysyła `show\n` i kończy się, główna pokazuje okno. Inne wiadomości ignorowane.
- **Bezpieczeństwo**: CSP w `tauri.conf.json` (nie `null`; tylko `'self'`, `data:` dla obrazów,
  `ipc:`/`http://ipc.localhost`; `'unsafe-inline'` tylko w `style-src` — atrybut `style` sprite'a w
  `ui/index.html`); jedna capability `capabilities/main.json` dla okien `main`+`recorder`, bez `remote`:
  `core:event:allow-listen`/`allow-unlisten` + `allow-<komenda>`; brak pluginów z komendami (tylko `diktilo-ui` ze skryptem startowym, w trybie Deck). Z manifestem aplikacji
  Tauri sprawdza ACL także dla komend aplikacji. Argumentów komend nie logujemy (klucze).
  Cele `command`/`url`: wykonanie (`deliver_to_target`) wciąż stub — model (też w doc `SaveTargetKind::Command`):
  bez powłoki (napis → argv, pierwszy token = program, `Command::new` + argumenty, tekst przez stdin, nigdy `sh -c`),
  natywne potwierdzenie (poza WebView) przy tworzeniu/zmianie celu `command`. Walidacja już teraz: niepusty, ≤ 4096,
  bez znaków sterujących (nowa linia itp.).
- **Budowa**: `scripts/build-tauri-x86_64.sh` (montuje cały `linux/` tylko do odczytu, zapis w
  `src-tauri/`); natywnie arm64 na VPS: `cd src-tauri && cargo build --release`. Smoke test na VPS:
  `xvfb-run -s "-screen 0 1280x800x24 -ac" dbus-run-session -- src-tauri/target/release/diktilo-okno`
  (bez sesji D-Bus WebKitGTK wisi przy starcie), z `DIKTILO_CONFIG/MODES/DATA_DIR/STATE_DIR` w katalogu tymczasowym.
- Testy: `crates/diktilo-tauri-glue/tests/` — `glue_commands.rs`, `glue_events.rs`,
  `glue_single_instance.rs`, `bridge_contract.rs`; jednostkowe w `commands.rs`, `window.rs`.

## Build

```bash
cd ~/utensili/diktilo/linux
cargo build && cargo test --workspace
```

VPS (aarch64) nie ma `libpipewire` — nie dodawaj crate `pipewire` bez zapewnienia bibliotek (TASK-39). `scripts/` i `docs/` to diagnostyka Steam Decka (TASK-36).

## Synchronizacja

`linux/` jest **osobnym repo git** (`git init`, remote dodawany później) i jest wykluczone z Syncthing — `diktilo` jest już w `~/projekti/.stignore`. Syncthing niszczy refy `.git`; kod między maszynami (VPS ↔ Steam Deck) przenosi się wyłącznie przez `git push` / `git pull`. W repo głównym `diktilo` nie commituj zawartości `linux/` (podobnie jak `macos/`, `android/`). `target/` jest w `.gitignore`.

## Pakowanie (TASK-44)

* Wersja: 0.2.2 (`diktilo --version`) — jedna, w `[workspace.package]` root `Cargo.toml`. Przy każdym wydaniu podbij ją + wpisy `diktilo-core`/`diktilo-cli` w `Cargo.lock` (`cargo build` zrobi to sam).
* Cross-build x86_64 z VPS działa bez roota: `scripts/build-release-x86_64.sh` (target musl + clang + rust-lld, `ring` z `RING_CORE_NOSTDLIBINC`); wynik w `dist/` (statyczny ELF x86-64). Szczegóły: `docs/pakowanie.md`.
* `scripts/make-source-tarball.sh` -> `dist/diktilo-linux-<wersja>.tar.gz` (`git archive`, tylko śledzone pliki — commituj przed użyciem). `dist/` jest w `.gitignore`.
* `scripts/install-deck.sh` — instalacja w `$HOME` (bez roota; `--dry-run`, `--enable-service`, `--install-rust`, `--uninstall`; `DIKTILO_BIN` wskazuje gotowy binarek). Test w symulacji: `HOME=$(mktemp -d)` (uwaga: rustup nie działa z podmienionym HOME — użyj `DIKTILO_BIN`).
* AC1 (instalacja na prawdziwym SteamOS) wymaga Decka; README opisuje mapowanie Steam Input (nieprzetestowane).

## Bezpieczeństwo (przegląd po TASK-45)

* **Pliki ratunkowe** (`~/.local/state/diktilo-gui/nagranie-*.wav`, `tekst-*.txt`; do TASK-47 było `~/.local/state/diktilo/`, kolizja ze starą usługą Python): katalog `0700`, pliki `0600`, także gdy katalog istniał wcześniej z luźniejszymi uprawnieniami (`write_rescue` w `crates/diktilo-core/src/app/mod.rs`). Historia (`historia.jsonl`), `tryby.toml` i config zapisywany z GUI też `0600` (zapis atomowy `paths::write_atomic_private`).
* **GUI**: `Core::get_config` maskuje `*_api_key`; zdarzenia nie niosą configu (test na brak klucza w JSON).
* **Klucze API**: `Config` ma ręczny `Debug` — każde niepuste pole `*_api_key` jest maskowane (`"***"`), więc `{:?}` i logi ich nie ujawniają; `--print-config` maskuje tak samo.
* **Klucz jawnym tekstem**: `Config::load_from` ostrzega (`tracing::warn!`), gdy `speaches_api_key`/`llm_api_key` miałby iść po `http://`/`ws://` do hosta spoza localhost, Tailscale (100.64.0.0/10, `*.ts.net`) — przy wczytaniu to tylko ostrzeżenie; zapis z GUI (`Core::set_config` → `Config::validate`) jest wtedy **odrzucany** (`FieldError` na polu klucza).
* **Pola chronione** (F1, TASK-57): `config::PROTECTED_FIELDS` = pola wskazujące PROGRAM do uruchomienia
  (`local_server_path`). `Core::set_config` odrzuca każdą zmianę względem zapisanego configu (`Config::protected_changes`,
  `FieldError` „to pole wskazuje program do uruchomienia — zmień je ręcznie w ~/.config/diktilo/config.toml”, plik
  bez zmian); niezmieniona wartość przechodzi, `engine` (speaches↔local) przełączalny z GUI. Każde pole `Config` musi
  być w `PROTECTED_FIELDS` albo `GUI_FIELDS` (test `field_classes_cover_all_config_fields`). Argumenty danych (nie
  programy) — walidacja formatu (`Config::exec_field_errors`, część `validate`; przy wczytaniu z pliku tylko
  ostrzeżenia): `local_server_path` nazwa bez `/` albo `/…`/`~/…`, `local_model` i `pad_buttons_file` `/…`/`~/…`,
  wszystkie bez `..` i znaków sterujących; `local_port` 1024–65535 i ≠ 8177; `audio_device` — lista dozwolonych
  (niżej). UI: pola chronione i nieznane tylko do odczytu (`view-settings.js` `readonly()`), mock odrzuca jak rdzeń.
* **Zasada argv** (audyt po TASK-57): wartości z configu wskazujące PROGRAM są chronione (`PROTECTED_FIELDS`);
  wartości trafiające do argv/ścieżek podlegają SEMANTYCZNEJ liście dozwolonych (co wartość znaczy dla programu
  docelowego), nie czarnej liście znaków. Przykład: `arecord -D "tee:null,|touch /x,raw"` WYKONUJE polecenie,
  a `-D "tee:null,/ścieżka,raw"` / `file:/ścieżka` nadpisuje dowolny plik użytkownika (sprawdzone na arecord 1.2.9) —
  bez znaków sterujących i bez wiodącego `-`. Pola docierające do podprocesu także z pliku/env sprawdzaj drugi raz
  w miejscu wykonania (przy wczytaniu z pliku walidacja daje tylko ostrzeżenie).
* **`audio_device`** (`config::is_safe_audio_device`, jedna funkcja w dwóch miejscach): bez `:` → nazwa węzła
  PipeWire/PulseAudio lub prosta nazwa ALSA, tylko `[A-Za-z0-9._@+-]`, 1–256, nie od `-`; z `:` → prefiks przed
  pierwszym `:` z `ALSA_DEVICE_PREFIXES` (hw, plughw, default, sysdefault, front, rear, center_lfe, side,
  surround40/51/71, iec958, dsnoop, pulse, pipewire, usbstream; bez rozróżniania wielkości liter), reszta tylko
  `[A-Za-z0-9._=,:@+-]`. Egzekwowane w `Config::exec_field_errors` (GUI: `FieldError` z `AUDIO_DEVICE_MESSAGE`, plik
  bez zmian) i w `audio::detect_capture_command_in` (każde narzędzie i `DIKTILO_AUDIO_TOOL`: `Error::Config`, żaden
  podproces nie startuje). Pusty napis = domyślny mikrofon. UI (`validate.js` `isSafeAudioDevice`) ma tę samą listę
  i komunikat (test UI porównuje z `config.rs`). Testy: `tests/audio_device_regress.rs`; `#[ignore]`
  `arecord_alsa_tee_vector_is_real` dokumentuje wektor na prawdziwym `arecord` (marker w katalogu tymczasowym).
* **`language`** → `whisper-server -l`: przy zapisie z GUI `modes::valid_language`; w miejscu wykonania
  `LocalConfig::language` przepuszcza tylko kod ISO (inaczej `auto`) — wartość z pliku nie wniesie opcji do argv.
* **`pad_buttons_file`**: `ButtonMap::load` czyta tylko zwykły plik ≤ 1 MiB (`MAX_BUTTONS_FILE_BYTES`); FIFO (wieczne
  `open`) i `/dev/zero` (brak pamięci) → wbudowane przyciski + ostrzeżenie.
* **`replacements`/`filler_words`**: bez regexów (ręczne dopasowanie, brak ReDoS/paniki), ale łańcuch zamian rósł
  wykładniczo (`a` → `a a a a` w wielu grupach). `apply_replacements` ogranicza wynik do
  `replacement_budget` (8× tekst, min. 64 KiB), `Config::validate` limituje listy (`MAX_REPLACEMENTS` 1000, oryginał
  ≤ 500, zamiennik ≤ 2000; `MAX_FILLER_WORDS` 1000, słowo ≤ 100).
* **Cele zapisu** (`modes.rs`): `deliver_to_target` to wciąż stub — dziś nic nie zapisuje ani nie uruchamia. Przy
  implementacji celu `file`: `{slug}` daje tylko `[a-z0-9-]`, szablon bez `/` i nie od `.`, katalog bez `..`, ale
  KATALOG może być symlinkiem — kanonizuj (`canonicalize`) i sprawdź ponownie `is_in_legacy_state_dir`, twórz plik
  `create_new`/`O_NOFOLLOW`; cel `command` — argv bez powłoki + natywne potwierdzenie (patrz „Okno Tauri”).
* **Przekierowania HTTP** (F2): klienci reqwest z kluczem API (speaches batch, LLM) i lokalny (whisper-server) mają
  `redirect::Policy::none()`; 3xx → błąd „serwer odpowiedział przekierowaniem…” (`realtime::http_status_error`).
* **Historia przy ENOSPC** (F3): `HistoryStore::append` sprawdza ostatni bajt pliku; bez `\n` (przerwany dopis)
  dokleja separator przed rekordem — uszkodzona linia jest pomijana, następny rekord przeżywa.
* **Pad** (F6): błąd `przyciski.json` w logu = rodzaj + linia/kolumna, bez treści pliku.
* **Klucz przypięty do adresu** (confused deputy): `config::API_KEY_ENDPOINTS` = tabela pole klucza → pole adresu (`speaches_api_key`↔`speaches_url`, `llm_api_key`↔`llm_endpoint`). `Core::set_config` z kluczem `"***"` przy zmienionym adresie (`same_endpoint`: schemat, host, port z domyślnym, użytkownik, ścieżka bez końcowego `/`, zapytanie) → `FieldError` „zmieniono adres — wpisz klucz ponownie”, nic nie jest zapisywane (`Config::masked_key_rebinds`); `unmask_from` sam też nie przenosi klucza na inny adres. Zmiana adresu z nowym kluczem = OK. Nowe pole `*_api_key` MUSI dostać wpis w tabeli (test `api_key_table_covers_all_key_fields`).

## Gamescope i dźwięki (TASK-50)

* **Backend `paste_mode = "xdotool_gamescope"`** (`paste.rs`, port z `diktilo.py` na Decku): schowek nadal pierwszy (xclip → xsel → wl-copy, z `DISPLAY` wybranego wyświetlacza), potem `xdotool type --delay 8 --file -` — tekst WYŁĄCZNIE przez stdin (nigdy argv/powłoka, więc tekst zaczynający się od `-` nie jest opcją). Wyświetlacz: `xprop -root GAMESCOPE_FOCUSED_APP` na `:0`; AppID `769` (Steam), brak atomu, brak `xprop` lub nie-liczba → `:0`, inna aplikacja → `:1` (`select_gamescope_display`, czysta funkcja). Okno z klasą z `DIKTILO_NO_TYPE` (domyślnie `mpv`, lista po przecinku) → tekst zostaje w schowku, w `PasteOutcome.failures` jest powód. Wykrywanie wyświetlacza/klasy pochodzi z `focus.rs` (jedno źródło prawdy): `paste::gamescope_display`/`gamescope_focused_class`/`select_gamescope_display` to cienkie nakładki na `focus::gamescope_display_with`/`focused_class_with`/`display_from_xprop(…, MissingAtom::SteamDisplay)` z wykonawcą szukającym narzędzi w katalogach `Paster` (`DIKTILO_PASTE_TOOL_PATH`/`PATH`).
* **Dźwięki** (`app/beep.rs`, `app/notify.rs`): config `feedback = "notify"` (domyślnie) | `"beep"` | `"both"`. `BeepNotifier` mapuje na MELODIE (nie pojedyncze piki): `RecordingStarted` → `start` (660→880 Hz, w górę), `Processing` → `stop` (880→587 Hz, w dół), `Pasted`/`ClipboardOnly` → `gotowe` (784 Hz + 1047 Hz), błędy i `NothingRecognized` → `blad` (dwa 220 Hz), `Rejected` → cisza. Każdy WAV zaczyna się 200 ms ciszy (`LEAD_IN_MS`) — uśpiony głośnik Bluetooth połyka początek, a pojedynczy pik 0,12 s ginął (Deck w domu gra przez Edifier BT); amplituda 16000 (~49%). `CompositeNotifier` = powiadomienia + dźwięki (`both`). WAV (44,1 kHz, mono 16 bit) generowane do `<state_dir>/dzwieki/` (`~/.local/state/diktilo-gui/dzwieki/`, katalog 0700, pliki 0600; stare pliki o innym rozmiarze są nadpisywane). Odtwarzacz wykrywany w runtime: `pw-play` > `paplay` > `aplay -q`; podproces w osobnym wątku, zabijany po 5 s; brak odtwarzacza = jedno ostrzeżenie w logu. Gdy nie da się przygotować dźwięków, wraca samo `notify`.
* **Nakładka** (`overlay/`, config `overlay = true`, domyślnie wyłączona; tylko tryb Gaming/gamescope): pigułka u góry ekranu wzorowana na panelu „Notch” z klienta na Maka (`macos/VoiceInk/Views/Recorder/NotchRecorderView.swift`): rząd główny z kropką stanu i licznikiem (czerwona kropka + `0:07` → bursztynowy obracający się łuk + „Przetwarzam…” → zielony ptaszek + „Gotowe” → pomarańczowy „!” + „Błąd”), po prawej 15 słupków fali (wzór z `AudioVisualizer.swift`, wysokość z `Event::Level`), pod spodem przerywana linia („perforacja Taśmy”) i do 3 linii tekstu na żywo z `Event::LiveText` (najstarsza wygaszona); po wyniku gotowy tekst widać 2,5 s, błąd 4 s (pusty wynik = podpowiedź o mikrofonie). Moduły: `model.rs` (zdarzenia → stan, czysta logika), `render.rs` (`tiny-skia` + `ab_glyph`, czcionka Alegreya Sans Medium wbudowana z `assets/`, licencja OFL obok), `x11.rs` (czysty-Rust `x11rb`: pełnoekranowe okno ARGB 32 bit `override_redirect` z `GAMESCOPE_EXTERNAL_OVERLAY=1` na wyświetlaczu Steama `:0`, pusty region wejścia przez SHAPE, obraz przez `PutImage` tylko w prostokącie pigułki), `mod.rs` (wątek czytający ten sam `broadcast` zdarzeń co most `stato.json`; CLI i okno Tauri spawnują go, gdy `overlay = true`). Wymiary dla ekranu 1920 px (tak raportuje Xwayland gamescope na Decku), skalowane do szerokości ekranu. Pierwsza klatka tuż po `map` ginie (sprawdzone prototypem), stąd pusta klatka i 300 ms zwłoki przy łączeniu. Chowanie: pusta klatka (3 razy co 80 ms), potem `destroy_window` — samo `unmap` zostawiało ostatni obraz pigułki na ekranie gamescope. Podgląd bez Decka: `cargo run -p diktilo-core --example overlay_preview -- <katalog>` zapisuje klatki `.bgra` (premultiplikowane). Wibracja kontrolera Decka NIE działa: rozkaz `0xEB` (SDL) na `hidraw` kontroler przyjmuje, ale Steam go ignoruje, a wirtualny pad Xbox z FF Steam tworzy tylko czasami — odłożone.
* **Barwy per aplikacja** (`overlay/theme.rs`, 0.2.15): przy starcie nagrania (`Model::starts_recording`) wątek nakładki pyta `focus::focused_app_class_with` o klasę okna z fokusem i bierze z `ThemeBook` pięć barw: tło, tekst, linia, akcent (łuk „Przetwarzam…” i słupki fali) i `rec` (kropka nagrywania; Tokyo Night `F7768E`, domyślnie `E5484D`, 0.2.23). Zielony ptaszek i pomarańczowy błąd są stałe. Wbudowane: `konsole` (Tokyo Night: tło `1A1B26`, akcent `FF9E64`) — to tylko ZAPAS; reszta aplikacji = ciepły „Notch”. **Barwy terminala są żywe, nie na sztywno** (`theme::live_terminal_theme`, 0.2.32): przy starcie nagrania w Konsole nakładka pyta o profil bieżącej sesji (`Session.profile` po D-Bus, ta sama ścieżka co `paste::konsole_session`; zapas: `DefaultProfile` z `konsolerc`), czyta jego `ColorScheme=` z `~/.local/share/konsole/*.colorscheme` (albo `/usr/share/konsole`) i składa motyw: tło/tekst/linia (`Color0Intense`)/kropka (`Color1`) wprost ze schematu, akcent z `Color3Intense` dosunięty do kontrastu 3:1 z tłem (`with_contrast`). Profil dzienny (`DeckJasny` → TokyoNightDay) daje więc jasne tło i ciemniejszy akcent, nocny (`Deck` → TokyoNight) ciemne tło i jasny; Herdr idzie za tłem terminala (`theme.auto_switch`), więc nie ma osobnej barwy do odczytu. `kolory.toml` nadpisuje pojedyncze pola także nad paletą żywą (`ThemeBook::for_class_live`). **Dyktowany tekst w polu** ma barwę `Theme::dictation()` = akcent przygaszony w stronę tła o 35% (ciemniejszy na ciemnym terminalu, jaśniejszy na jasnym), a nie pełny akcent ani barwę tekstu; akcent zostaje w liczniku i etykietach, a linie `────` mają ten sam przygaszony kolor co stary tekst w polu (`dimmed()`; pełny akcent był zbyt jaskrawy). Własne i nadpisania: `~/.config/diktilo/kolory.toml` obok `config.toml`, sekcja = klasa okna małymi literami (`[konsole]`, `[vivaldi-stable]`), pola `background`/`ink`/`rule`/`accent`/`rec` jako `#RRGGBB`, brakujące dziedziczą; zły plik lub sekcja = ostrzeżenie w logu i pominięcie. Plik czytany raz przy starcie demona. Poziom `RUST_LOG=diktilo_core::overlay=debug` pokazuje wykrytą klasę. **Pigułka jest w pełni nieprzezroczysta** (0.2.16, `PILL_ALPHA = 0xFF`). **Czcionka per aplikacja** (0.2.16): `Theme::font` = nazwa rodziny albo ścieżka (`/…`, `~/…`), `None` = wbudowana Alegreya Sans. Dla `konsole` nazwa pochodzi z domyślnego profilu Konsole (`konsolerc` → `DefaultProfile` → `Font=`, na Decku „FantasqueSansM Nerd Font Mono”), więc pigułka pisze krojem terminala i Herdra; w `kolory.toml` pole `font` nadpisuje. Plik rozwiązuje `fc-list -f '%{file}\n' '<rodzina>:style=Regular'` (kopie `sync-conflict` Syncthinga są pomijane), wczytuje `Renderer::use_font` raz i pamięta wynik (`loaded`; plik ≤ 32 MiB); brak pliku = ostrzeżenie i Alegreya. Pomysł na później: aplikacje same deklarują barwę (właściwość okna X11), zamiast tabeli po klasie.
* **Pole tekstowe w Herdrze** (`overlay/anchor.rs`, `overlay/herdr.rs`, 0.2.17, config `overlay_herdr_host`): gdy okno z fokusem to `konsole`, przy starcie nagrania osobny wątek (`probe_field`) ustala prostokąt pola `❯` Claude Code i `Model::field` przełącza rysowanie z pigułki u góry na `Renderer::draw_field` — tło dokładnie jak w terminalu (wyróżnia tylko kolor pisma: dwie linie `────`, tekst i licznik w akcencie terminala; zabarwione tło odrzucone w 0.2.21), krój terminala (rozmiar czcionki dobrany tak, by szerokość `M` = komórka siatki), znacznik stanu w kolumnie `❯`, licznik z prawej, tekst na żywo od kolumny 2 jak tekst Claude Code (zanim cokolwiek usłyszymy: etykieta „Słucham…” / „Przetwarzam…”); fali tu nie ma (w ciszy dawała jasnoniebieskie kreseczki, 0.2.19) — poziom głosu pokazuje sama kropka (`draw_badge(…, Some(level))`: w ciszy mniejsza i przygaszona, przy mowie pełna, 0.2.23), siedząca w środku kolumny `❯`; gdy tekst się nie mieści, pole rośnie w górę (dół zostaje, do `MAX_FIELD_LINES` = 8). W Konsole nic się nie rysuje, dopóki trwa zapytanie o pole (SSH ~0,3 s, najwyżej `FIELD_WAIT` = 2,5 s, czyli trochę dłużej niż `ConnectTimeout` ssh; potem zwykła pigułka) — wcześniej przez ten czas mignęła pigułka u góry ekranu (0.2.24); okno jest mapowane od razu, żeby 300 ms `MAP_SETTLE` nie dochodziło do czasu zapytania. `Renderer::commit` czyści stary prostokąt (klatka = suma poprzedniego i nowego). **Tekst już wpisany w polu** (0.2.25): zdalny skrypt (`REMOTE_SCRIPT`: `herdr pane layout` bez argumentów = pane z globalnym fokusem, id wycinane samym bashem, potem `herdr pane read --format ansi`; bez `jq` i bez 30 KB snapshotu, ~40 → ~14 ms na VPS, 0.2.28) zwraca JSON układu, `---` i tekst z kolorami — z tego samego tekstu wychodzą i wiersze pola, i wpisany tekst; `herdr::typed_text` bierze wiersze między liniami bez `❯`/wcięcia, pomija tekst przyciemniony (SGR 2 = podpowiedź Claude Code w pustym polu) i kursor, a przy rozjechaniu wierszy ANSI z układem (linie `────` nie tam, gdzie trzeba) zwraca pusty wynik; `Probed { field, typed }` → `Model::typed`. Nakładka rysuje go barwą terminala (`Theme::ink`, bez zawijania — to wiersze pola), a dyktowany tekst dopisuje po spacji barwą akcentu (`wrap_after`); etykieta „Słucham…” nie dopisuje się do cudzego tekstu, licznik znika, gdy tekst sięga do jego kolumn. Założenie: dyktowany tekst trafi na koniec (kursor nie jest czytany). **Co naprawdę opóźnia nakładkę** (0.2.29–0.2.31, log `nakładka: sonda`): siatka ~21 ms + zapytanie do Herdra przez żywą sesję 90–130 ms, ale nakładka pojawia się po stałych ~337 ms, bo wątek po zmapowaniu okna śpi `MAP_SETTLE` (300 ms) i nie odbiera odpowiedzi — dlatego prefetch układu nic by nie dał; czas ustawia `overlay_map_settle_ms`. Zerwaną sesję otwiera od razu w tle `herdr::session_ready` + `warm` (log „sesja z Herdrem otwarta ponownie”), a nie dopiero następne nagranie (które płaciło 0,5–1,6 s). **Opóźnienie sondy** (0.2.26, zmierzone z Decka; sam `herdr` + ssh, bez `MAP_SETTLE`): ~450–900 ms na zapytanie, z czego `herdr` to 15 ms, a ~220 ms to start fisha jako login shella na VPS (sshd uruchamia komendę przez fisha, a `config.fish` robi `brew shellenv`, `op whoami` itd. także dla poleceń nieinteraktywnych — pomogłoby opakowanie ciężkiej części w `status is-interactive`, ale `config.fish` ustawia też PATH, więc ostrożnie), reszta to sieć i handshake; pierwsze połączenie po przerwie ~1,1 s. Dlatego zapytania idą przez **długo żyjącą sesję** (`herdr::Session`, 0.2.27): jedno `ssh … bash --noprofile --norc -s` (fish startuje raz), każde zapytanie to linia `( skrypt ); echo; echo __DIKTILO_END__` na stdin i odczyt do znacznika (podpowłoka, żeby `exit 1` ze skryptu nie zabijało sesji; limit `REPLY` 1,5 s, pierwsza odpowiedź `FIRST_REPLY` 3 s; `ServerAliveInterval=15`). Sesja, która nie odpowiedziała albo padła, jest porzucana (drop zabija ssh) i zapytanie idzie jednorazowo (`herdr::query`, z `ControlMaster`/`ControlPersist=3600` w `$XDG_RUNTIME_DIR`); sesja zdrowa, ale bez pola Herdra (`Ok(None)`), nie wywołuje spadku. `herdr::warm` otwiera ją przy starcie nakładki. Powód każdego powrotu do pigułki jest w logu (`journalctl --user -u diktilo | grep nakładka`: czas odpowiedzi Herdra i „brak pola” / „nie odpowiedział” / „nie odczytałem siatki”). Tekstu nie ma w logach (`probe_field` loguje tylko liczbę wierszy). Źródła: **siatka** — `xdotool getwindowfocus getwindowgeometry/getwindowpid` na `:1` + `TIOCGWINSZ` pty potomka procesu Konsole (`libc`; wiersze, kolumny i piksele → komórka **całkowita**: 11×22 px na Decku (`snap_grid`; ioctl podaje rozmiar obszaru treści RAZEM z resztą po dzieleniu, 1258×779, więc dawne `piksele/kolumny` = 11,035×22,257 rozjeżdżało pole o ok. 4 px na dole, 0.2.23), początek siatki = róg okna + wycentrowanie siatki `kolumny×komórka` (`TerminalCenter=true` w profilu Konsole: `floor((okno − siatka)/2)`, na Decku (13; 15) px — zakładanie rogu okna przesuwało pigułkę o całą komórkę w lewo, 0.2.20) + korekta `overlay_grid_origin`; baza tekstu na całkowitym pikselu (`floor`, Konsole: 17 px od góry komórki), linie `────` z glifu `─` czcionki (`rule_glyph`: środek 5,4 px nad bazą, nie w połowie komórki); obraz pola jest zaokrąglany na zewnątrz, a siatka leży w nim z ułamkowym przesunięciem `dx`/`dy`); **układ Herdra** — `REMOTE_SCRIPT` przez sesję ssh (Herdr chodzi na VPS, nie na Decku; poza sesją `ssh … bash -c '…'` bez apostrofów, bo login shell to fish): `herdr pane layout` → pane z fokusem (`focused_pane_id`, prostokąt w komórkach) + `herdr pane read <id> --source visible --format ansi`, z którego `find_input_rows` bierze ostatnią parę linii `────` z `❯`/`>` pod górną. **Chrom Herdra** (panel boczny 37 kol., pasek 1 rząd) API nie podaje — domyślnie z różnicy `siatka − obszar pane'ów` (panel po lewej, pasek u góry), `overlay_herdr_chrome = [kol, rzędy]` to nadpisuje. **Weryfikacja wzrokiem**: `ffmpeg x11grab` pod gamescope daje czarny obraz, ale `XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=gamescope-0 gamescopectl screenshot /tmp/x.png` (po ssh na Decku) robi prawdziwy zrzut 1280×800 z tym, co widać na ekranie — z niego mierzy się kursor (komórka 11×22), linie i bazę tekstu (tak ustalono geometrię w 0.2.23); kalibracja: `diktilo overlay-probe` na Decku drukuje siatkę, układ i pole w pikselach. Host jest w `PROTECTED_FIELDS` (dokąd łączy się `ssh`; `herdr::query` odrzuca puste, zaczynające się od `-` i z białymi znakami). Brak odpowiedzi, brak pola `❯` albo inna aplikacja = zwykła pigułka. Pane z fokusem jest globalny dla serwera Herdra (przy kilku klientach — ten, który ostatnio dostał fokus).
* **Kontrola pola w trakcie nagrania** (`overlay/mod.rs`: `recheck`, `apply_recheck`; `anchor.rs`: `pick_winsize`, `Field::same_place`): pole ustalone na starcie nie jest już wieczne. Dopóki trwa nagranie albo przetwarzanie i model ma `field`, wątek w tle co `RECHECK` (300 ms po końcu poprzedniej kontroli) pyta o fokus (`focused_app_class_with`) i — tylko gdy to nadal `konsole` — robi pełną sondę (siatka + Herdr, ta sama co na starcie). Wynik: `Same` (to samo miejsce, tolerancja 1 px), `Moved` (inny rozmiar okna/czcionki albo pole urosło: nakładka przyjmuje nowe pole i wpisany tekst), `Lost` (inna aplikacja z fokusem, Herdr bez pola albo bez odpowiedzi, siatka nieczytelna): `Model::drop_field` i **powrót do zwykłej pigułki u góry** z dotychczasowym tekstem na żywo; barwy dobiera się od nowa dla okna z fokusem (w terminalu nadal żywy motyw Konsole, np. Tokyo Night; w innej aplikacji jej barwy; okno Diktilo/mpv wycisza pigułkę jak na starcie). Po `Lost` pole nie wraca w tym nagraniu (bez migotania), a po fazie wyniku kontrola już nie rusza pola (✓ dogasa nad polem). Pojedyncza chwilowa awaria ssh też kończy się pigułką — to zamierzone („wątpliwość = standardowy widok”). **Sanity siatki** (`probe_grid`): sesja pty wybierana spośród wszystkich potomków Konsole jako ta o rozmiarze pikseli najbliższym oknu (wcześniej pierwsza napotkana, mogła mieć stary rozmiar po zmianie okna/czcionki); piksele z pty większe niż okno albo siatka `kolumny × komórka` większa niż okno = brak pola; wyświetlacz Steama (`:0`) i aplikacji (`:1`) o różnym rozmiarze (`xdotool getdisplaygeometry`) = brak pola, bo nakładka rysuje w układzie `:0`, a siatka jest mierzona w `:1`. Testy: `cargo test -p diktilo-core --lib overlay` (logika bez X; obejście `stato.rs` na MacBooku w notatce o testach). Nie sprawdzone na sprzęcie: zachowanie przy prawdziwej zmianie rozdzielczości/ekranu na Decku.
* **Pauza mediów i wyciszanie gier** (`media.rs`, 0.2.18, config `pause_media`, `duck_percent`): wątek na tym samym `broadcast` zdarzeń. `State::Recording` → `Media::engage`: każdy odtwarzacz MPRIS (`busctl --user list` → `org.mpris.MediaPlayer2.*`, `PlaybackStatus == "Playing"`) dostaje `Pause`; pozostałe niezatrzymane strumienie `pactl -f json list sink-inputs` są wyciszane flagą mute (`duck_percent = 0`) albo ściszane do N % (tylko jeśli były głośniejsze); własne `pw-play`/`paplay`/`aplay` (dźwięki Diktilo) pomijane. Koniec nagrania (`Processing`, `Done`, `Idle`, `Error`, wynik) → `release`: najpierw głośność, potem `Play` tylko dla odtwarzaczy zatrzymanych przez nas (nie wznawiamy tego, co sam user zatrzymał). Stan zapisany w `<state_dir>/media.json` (0600); po padnięciu demona `restore_leftover` przy starcie przywraca dźwięk i sprawdza, czy numer strumienia wciąż należy do tego samego procesu (`who`). `Drop` też zwalnia. Test bez nagrywania: `diktilo media-test [S]`. Zweryfikowane na Decku: wyciszenie i odciszenie prawdziwego strumienia, składnia `busctl call … Pause/Play`; pauza grającego odtwarzacza tylko w testach z fałszywym wykonawcą.
* **Config na Deck Gaming**: `paste_mode = "xdotool_gamescope"`, `feedback = "both"`, `overlay = true`.
* Testy: `tests/paste_gamescope.rs` (fałszywe xprop/xdotool/xclip: wybór wyświetlacza, dokładny tekst, kolejność, pomijanie `mpv`), `tests/feedback_beep.rs` (WAV, odtwarzacz z limitem czasu, mapowanie, łącznik), jednostkowe w `paste.rs`/`config.rs`.
* **Test na Decku (AC3, wymaga użytkownika)**: `cargo run -p diktilo-core --example gamescope_probe -- --beep --delay 8 "Test ł 😀"` — w trakcie opóźnienia przełącz fokus na okno docelowe w trybie Gaming; sonda wypisuje wyświetlacz (`:0`/`:1`) i klasę okna i wpisuje tekst.

## Rozpoznawanie zdalne i jakość nagrania (0.2.14)

* **`remote.rs`** — port `zdalne_rozpoznanie()` z `diktilo.py`: gdy `korekto_file` wskazuje JSON usługi korekto (`url`, `token`, `transkrypcja: true`), `process()` wysyła nagranie (WAV 24 kHz) `POST {url}/transkrypcja` (Bearer) i dostaje `{"tekst": …}` z **large-v3 na Macu** (VPS `diktilo-korekto.service` → tunel `diktilo-whisper-tunel.service` → `whisper-server` na Macu). To PIERWSZY wybór (`Transcript.source = Remote`, historia `remote`); błąd, brak sieci, pusty tekst albo cisza → zwykły silnik (lokalny / speaches). Po błędzie 60 s przerwy (`COOLDOWN`), limit czasu 5 s + 0,5×nagranie (≤ 40 s). Odpowiedź ze znakami sterującymi jest odrzucana (idzie do okna z fokusem). Token maskowany w `Debug`, nie trafia do logów. `korekto_file` jest w `PROTECTED_FIELDS` (okno go nie zmieni).
* **Bramki ciszy/zmyśleń** (`local_engine::gated_peak`) pomijają pierwsze `GATE_SKIP_MS` (500 ms) nagrania: narzędzie audio daje na starcie pstryknięcie pełnej skali (~22 ms), które zawyżało szczyt do 32768 i wyłączało `silence_peak` oraz `HALLUCINATION_PEAK` (cisza → „Dziękuję za oglądanie” z large-v3).
* **`lead_trim_ms`** (domyślnie 120, 0–1000): `Recorder::start_trimmed` fizycznie odrzuca tyle początku nagrania (pstryknięcie + początek dźwięku „start”). Początek mowy zostaje; bramki nadal pomijają pierwsze 500 ms tylko przy ocenie ciszy.
* Testy: `remote.rs` (parsowanie, mock HTTP: sukces + Bearer, 5xx → przerwa, niedostępny serwer), `local_engine.rs` (`start_click_does_not_defeat_the_gates`), `tests/audio_capture.rs` (`lead_trim_drops_first_samples_across_chunks`), `config.rs` (`lead_trim_and_korekto_file_are_validated`).
* Na Decku: `korekto_file = "~/.config/diktilo/korekto.json"` (ten sam plik co stary klient). Build pod `CARGO_TARGET_DIR` innym niż `target/`: `scripts/build-release-x86_64.sh` kopiuje z `target/`, więc skopiuj binarek ręcznie z `$CARGO_TARGET_DIR/x86_64-unknown-linux-musl/release/diktilo` i sprawdź `diktilo --version`.

## Pad (TASK-49)

`hotkey/pad.rs` — port `Pads`/`load_buttons()` z `~/aparati/steamdeck/diktilo-deck/diktilo.py`; `focus.rs` — okno z fokusem pod gamescope.

* **Włączenie**: `hotkey_backend = "pad"` (tylko jawnie; `auto` nigdy nie wybiera pada). Pad jest wtedy jedynym źródłem skrótu (klawiatura — przez GUI/inny backend). Demon używa `select_backend_for(&cfg, &spec)` (bierze `hotkey_mode` i `pad_buttons_file`); `select_backend(pref, spec)` daje pada z ustawieniami domyślnymi. `HotkeySpec` (`hotkey`) pad ignoruje.
* **Urządzenia**: DualSense = `/proc/bus/input/devices`, nazwa zawiera „DualSense”/„Wireless Controller”, bez „Motion Sensors”/„Touchpad”; surowe `struct input_event` jak w `evdev.rs`. Kontroler Decka = `/sys/class/hidraw/hidraw*/device/uevent` z `28DE:00001205` i interfejs USB `…:1.2` (rodzic `realpath(device)`), raporty 64 B z nagłówkiem `01 00 09`, przyciski w bajtach 8–13 (`DECK_BITS`, układ `hid-steam`). Hotplug co 3 s. Bez `EVIOCGRAB` — stara usługa Python może czytać równolegle.
* **Przyciski**: `BTN` — nazwy wg położenia (BTN_NORTH = △ = Y, BTN_WEST = □ = X) + `DECK_L4/R4/L5/R5` (0x2c0–0x2c3). Kombinacja = wszystkie z listy wciśnięte naraz, odpala się na wciśnięciu ostatniego; fokus (2 podprocesy) sprawdzany tylko dla przycisków z jakiegoś zestawu.
* **`przyciski.json`** (`pad_buttons_file`, domyślnie `~/.config/diktilo/przyciski.json`) — format starego klienta: `{"domyslnie": [...], "aplikacje": {"konsole": ["BTN_TL2"]}, "tryb": {"domyslnie": "przelacznik", "aplikacje": {"konsole": "trzymaj"}}}`; nakładany na wbudowane, pusta lista wyłącza pada w aplikacji, nieznane nazwy i nieznane wartości `tryb` pomijane, brak pliku / zły JSON → wbudowane (+ ostrzeżenie). **Wbudowane od PC-020 (2026-11-28): Deck = stuknięcie View, zwykły pad = Select + Start — szczegóły w punkcie „Stuknięcie View” niżej.** Wcześniej, **od TASK-88 = układ Decka** (przedtem L3+R3 i △ w Konsole z `diktilo.py`): View+≡ (`BTN_SELECT`+`BTN_START`, na zwykłym padzie Select+Start) jako przełącznik; `konsole` i `herdr-app` bez wyjątku, też View+≡ (od 0.2.48, 2026-11-27; L2 jest tam wolne — do 0.2.45 L2 z przytrzymaniem, w 0.2.46–0.2.47 L2 jako przełącznik; `przyciski.json` ze starym wpisem `konsole`/`herdr-app` `[BTN_TL2]` ten wpis nadal wygrywa i trzeba go usunąć); `mpv` i `diktilo-okno` []. Plik na Decku (stan 2026-11-24) ma te same kombinacje i nie ma sekcji `tryb`, więc dostaje wbudowane tryby bez edycji.
* **Tryb per aplikacja (TASK-88, PC-006)**: przy `hotkey_mode = "push_to_talk"` (config Decka) kombinacja w trybie `przelacznik` wysyła `HotkeyEvent::Tap` — maszyna (`PttMachine::handle`) przełącza nagranie jak w `Toggle` (debounce 30 ms), nie ruszając stanu klawisza — a w trybie `trzymaj` (nie używanym przez wbudowane domyślne; do 2026-11-25 miały go Konsole i Herdr na L2) `Pressed` przy domknięciu i `Released` przy puszczeniu któregokolwiek przycisku (`with_hold`). Jedna maszyna PTT obsługuje więc i przełącznik View+≡, i (opcjonalnie, z `przyciski.json`) przytrzymanie. `Tap` (a nie wirtualnie trzymany klawisz `PadToggle`) dlatego, że maszyna zna prawdziwy stan: po timeoucie, `ctl stop` czy stopie z okna (`start_rejected`) kolejne naciśnięcie od razu startuje. `hotkey_mode = "toggle"` przełącza każdą kombinację przez `PadToggle`, jak przed TASK-88. Kombinacja przełącznika odpala raz na naciśnięcie (`tapped`): View i ≡ w jednym raporcie hidraw dają dwa „świeże” wciśnięcia z pełnym stanem, drugie nie może od razu zatrzymać nagrania; zatrzask zwalnia puszczenie (albo stan `down` bez któregoś z przycisków).
* **Okno akordu i ściągawka** (TASK-88): przytrzymane ≡ (> 400 ms) otwiera w aplikacjach ściągawkę skrótów (układ Steam Input wysyła F1, `with_sciagawka` w `~/aparati/steamdeck/wspolne/steaminput.py`), a akord View+≡ w układzie tę zwłokę tłumi (`with_chord`). Demon czyta pad z hidraw niezależnie od układu, więc sam pilnuje: kombinacja z ≥ 2 przycisków odpala tylko, gdy wszystkie wciśnięto w ciągu `CHORD_WINDOW` = **200 ms** (czas z `PadPress::at`, odczyt w wątku czytającym — nie z chwili dopasowania, które może czekać na zapytanie o fokus). ≡ trzymane dla ściągawki + View dociśnięte później nie dyktuje; ≡ i View po kolei (jedno puszczone przed drugim) się nie łączą; samo ≡ nigdy nie dyktuje. 200 ms: wygodne dla dwóch kciuków i z zapasem poniżej progu 400 ms przytrzymania ≡. Przycisk trzymany, którego wciśnięcia matcher jeszcze nie widział (ten sam raport), liczy się jako wciśnięty „teraz”. **Pole tekstowe nie jest wykrywane** (PC-006 mówi „gdy jest pole tekstowe”): View+≡ jest przełącznikiem zawsze — świadomy skrót, opisany w TASK-88.
* **Stuknięcie View na Decku (PC-020 w repo steamdeck, 2026-11-28, TASK-93)**: wbudowane domyślne są **osobno dla rodzaju urządzenia** (`PadKind`, przeniesiony z `fidbek.rs` do `pad.rs`; `PadPress.kind` ustawia `spawn_reader`): kontroler Decka `deck_default = [BTN_SELECT]` w trybie `deck_default_mode = stukniecie` (`PadMode::Tap`), zwykły pad `default = [BTN_SELECT, BTN_START]` w trybie `przelacznik` (bez zmian — w układach zwykłych padów stuknięcie Select ma akcję w Steam Input, np. Esc w Konsole, a frapo czyta tylko Decka; decyzja usera 2026-11-28). **Stuknięcie** = przycisk trybu `stukniecie` (kombinacja z JEDNEGO przycisku, `ButtonMap::tap_button`) puszczony krócej niż `TAP_MAX` = **400 ms** po wciśnięciu i bez żadnego innego przycisku z tego samego urządzenia w międzyczasie (trzymanego wcześniej albo wciśniętego w trakcie, w dowolnej kolejności — `PendingTap.used`, jak „zużycie” w frapo); `Tap` (albo `Pressed`+`Released` przy `hotkey_mode = "toggle"`) idzie od razu przy puszczeniu (`PadMatcher::on_release_at(code, at, kind)`; wciśnięcie: `on_press_from(kind, …)`, klasa okna pytana przy wciśnięciu). Przytrzymane View (≥ 400 ms) = ściągawka z układu Steam Input (PC-016), akord View + ≡ = nic (rezerwa globalna, konstytucja UI §9), samo ≡ = nic (jego stuknięcie to klawiatura z frapo). Zgubione puszczenie (raport bez View) i `on_release` bez czasu kasują trwające stuknięcie. Konsole i Herdr dyktują stuknięciem View jak wszędzie (dotąd robiło to w Konsole frapo przez `ctl`; po migracji frapo nie dyktuje — patrz README diktilo-deck), `mpv` i `diktilo-okno` dalej `[]`. **Format pliku**: `domyslnie` i `tryb.domyslnie` przyjmują też `{"deck": …, "pad": …}` (brak klucza = wbudowane dla tego rodzaju); wpisy `aplikacje` i `tryb.aplikacje` dotyczą obu rodzajów. **Zgodność wstecz**: zwykła lista w `domyslnie` (format sprzed PC-020) ustawia oba rodzaje i **tryb Decka jak na padzie** (bez stuknięcia), a tryb `stukniecie` z kombinacją kilku przycisków działa jak `przelacznik` — więc plik na Decku z `"domyslnie": ["BTN_SELECT", "BTN_START"]` dyktuje dalej na akordzie, a demon przy wczytaniu loguje ostrzeżenie z propozycją migracji (`warn_reserved_chord`, także dla aplikacji z View + ≡). `pad_probe` wypisuje oba domyślne i „STUKNIĘCIE” przy puszczeniu; etykieta okna (`label.rs`): „stuknięcie View na Decku, View + Menu na padzie”.
* **Toggle** (`PadToggle`): `push_to_talk` bez trybu `przelacznik` (`with_hold(false)`, np. testy) → 1. kombinacja `Pressed`, 2. `Released` („wirtualnie trzymany klawisz”; po `Stop(Timeout)` rozjeżdża się o jedno wciśnięcie — dlatego przełącznik idzie przez `Tap`); `toggle` → każda kombinacja `Pressed`+`Released`.
* **`focus.rs`**: `focused_display() -> Option<String>` (`xprop -root GAMESCOPE_FOCUSED_APP` na `:0`; `769` → `":0"`, inny appid → `":1"`, brak atomu/xprop → `None` = użyj `$DISPLAY`), `focused_class(Option<&str>) -> Option<String>` (`xdotool getwindowfocus getwindowclassname`, małe litery). Wersje `*_with(&dyn CommandRunner, …)` do testów; limit 3 s na polecenie. Brak atomu ma dwie jawne semantyki (`MissingAtom`): `InheritDisplay` (pad, `focused_display` → `None`) i `SteamDisplay` (wklejanie `xdotool_gamescope`, `gamescope_display` → `:0`, jak `diktilo.py`); `display_from_xprop` = czysta funkcja wyboru.
* **Uprawnienia**: wykryte pady bez prawa odczytu → `Io(PermissionDenied)` z `PAD_PERMISSION_HINT` (SteamOS: ACL `uaccess` dla `deck` z reguł udev Steama, `getfacl`; poza Deckiem grupa `input` / reguła udev). Brak pada przy starcie to nie błąd (czekamy na hotplug).
* Testy: `tests/pad_parse.rs` (raporty hidraw i evdev na syntetycznych bajtach, toggle, PC-020: akord i stuknięcie View na raportach Decka), `tests/pad_buttons.rs` (format i dopasowanie per aplikacja, pusta lista, brak pliku, zły JSON; TASK-88: tryby, przełącznik, okno akordu — od PC-020 jako zachowanie zwykłego pada; PC-020: stuknięcie przy puszczeniu, próg 400 ms, akord w obu kolejnościach i w jednym raporcie, View przy trzymanym ≡, inne przyciski, Konsole/Herdr/mpv, klasa z chwili wciśnięcia, zwykły pad, dwa urządzenia, zgubione puszczenie, `toggle`, stary plik, forma `{deck, pad}`), `tests/pad_detect.rs` (też backend na pliku hidraw: stuknięcie View dyktuje, akord nie), `tests/hotkey_machine.rs` (`tap_*`), `tests/pad_detect.rs` (przykładowe `/proc/bus/input/devices`, atrapa `/sys/class/hidraw` z symlinkami, uprawnienia, `focus` z fałszywym wykonawcą, backend na plikach).
* **Test na Decku (AC3, tryb Gaming)**: `cargo run --release -p diktilo-core --example pad_probe` (z Konsoli w Desktop albo przez ssh przy uruchomionym trybie Gaming) — wypisuje wykryte pady, zestawy przycisków, a przy każdym wciśnięciu przycisk, trzymane przyciski, klasę okna i START/STOP (przytrzymanie) albo PRZEŁĄCZ (przełącznik) po domknięciu kombinacji — tak jak demon (`with_hold(true)`, czas z `PadPress::at`).

## Silnik lokalny (TASK-48)

`local_engine.rs` — port klasy `Whisper` z `~/aparati/steamdeck/diktilo-deck/diktilo.py`: lokalny `whisper-server` (whisper.cpp, na Decku GPU/Vulkan) jako alternatywa dla speaches.

* **Config**: `engine = "speaches"` (domyślnie) | `"local"`; `local_server_path` (domyślnie `/home/linuxbrew/.linuxbrew/bin/whisper-server`; gdy nie istnieje — `whisper-server` z `PATH`; sama nazwa też szukana w `PATH`), `local_model` (domyślnie pusty/`~/.local/share/diktilo/ggml-large-v3-turbo-q5_0.bin` = model domyślny ze wspólnego cache Hugging Face, patrz „Model we wspólnym cache HF” niżej; każda inna wartość = jawny plik, bez zmian), `local_threads` (6), `local_port` (**18080** — nie 8177/`DIKTILO_PORT` starej usługi Python), `local_idle_secs` (300), `silence_peak` (600; 0 = tylko odrzucanie < 0,5 s). Język z `language` (`-l`, brak/`auto` → `auto`).
* **Model we wspólnym cache Hugging Face (TASK-84, PC-012)**: `model_cache.rs` + `LocalConfig::resolve_model`. Kontrakt wspólny z Bernardinem i Diktilo macOS: `decyzje/PC-012-…` w repo-parasolu (to samo co `bernardino/docs/wspolny-magazyn-modeli.md`). Model domyślny = `ggerganov/whisper.cpp`, commit `5359861c…`, `ggml-large-v3-turbo-q5_0.bin`, 574041195 B, SHA-256 `39422170…` (`model_cache::DEFAULT_SPEC`). Kolejność: (1) jawne `local_model` (inne niż puste/stara domyślna ścieżka) — bez zmian; (2) cache HF: `HF_HUB_CACHE` > `HF_HOME/hub` > `XDG_CACHE_HOME/huggingface/hub` > `~/.cache/huggingface/hub`, plik `models--ggerganov--whisper.cpp/blobs/{sha}` (rozmiar sprawdzany, suma = nazwa bloba, brakujący symlink względny w `snapshots/{commit}/` dopisywany; do `-m` idzie ścieżka snapshotu); (3) stara ścieżka `~/.local/share/diktilo/…`: pełne SHA-256, potem jednorazowa migracja (`rename`, a między wolumenami kopia przez `.incomplete`; pod `flock` w `.locks/`, zajęty → plik używany w miejscu) i symlink w `snapshots/`; na starej ścieżce zostaje symlink do snapshotu (stara usługa Python nadal widzi model). Zła suma/rozmiar = błąd po polsku, plik NIE jest kasowany; wynik pełnej sumy pamiętany w procesie (klucz: ścieżka+rozmiar+mtime), więc liczy się raz na demona. Brak modelu = komunikat z `hf download ggerganov/whisper.cpp ggml-large-v3-turbo-q5_0.bin --revision 5359861c…` i alternatywą `curl` do `blobs/{sha}` + `ln -s` (bez zmiennych powłoki, działa w fish). Środowisko (`CacheEnv`) wstrzykiwane: `LocalEngine::with_model_env`, legacy liczone od `env.home` — testy nie dotykają `~/.cache/huggingface` ani `$HOME`. Diktilo Linux nie pobiera modeli samo (bez UI pobierania). Testy: `model_cache.rs` (SHA-256 wektory, kolejność env, blob+symlink, zły rozmiar/suma, migracja idempotentna, blokada), `local_engine.rs`, `tests/local_engine.rs` (`missing_default_model_gives_hf_cache_hint`).
* **Wpięcie**: `app::realtime_config` przy `engine = "local"` ustawia `RealtimeConfig::local = Some(Arc<LocalEngine>)` (jeden na demona). `RealtimeSession::start` wtedy NIE łączy się ze speaches: startuje `whisper-server` w tle (model ładuje się, gdy użytkownik mówi), `poll_events()` robi podgląd, `finish()` → `Transcript { source: Local }` (historia: `local`). Gdy sesja nie powstała, `process` woła `realtime::transcribe_final` (lokalny albo batch speaches). Przy `engine = "local"` brak fallbacku local → speaches: błąd = powiadomienie + ratunkowy WAV jak dotąd.
* **`engine = "auto"`** (hierarchia: speaches, a bez niego lokalny): `RealtimeConfig::prefer_remote`. `RealtimeSession::start` sprawdza TCP do `speaches_url` (`remote_reachable`, `REACH_TIMEOUT` 1,5 s — reguła sieci zrzucająca pakiety nie daje odmowy, a pełny timeout uścisku dłoni to 10 s) i przy braku odpowiedzi startuje `whisper-server` jak przy `local`; gdy serwer jest, idzie zwykłe realtime. Batch, który zawiedzie (`batch_or_local`), też spada na silnik lokalny. Na Decku `speaches_url = "https://vps.example.ts.net/speaches/v1"` (ACL tailnetu przepuszcza z Decka tylko TCP 443; ścieżka `/speaches` wymaga `tailscale serve --bg --set-path /speaches http://127.0.0.1:8000` na serwerze). Koniec `App::run` → `LocalEngine::shutdown()`.
* **Ścieżka HTTP**: whisper-server ma `--inference-path` (domyślnie `/inference`); uruchamiamy z `--inference-path /v1/audio/transcriptions`, więc transkrypcję robi istniejący `realtime::transcribe_batch` (multipart `file` WAV 24 kHz + `response_format=json` + `language`; odpowiedź `{"text":…}`; miniaudio w serwerze sam resampluje do 16 kHz; pole `model` ignorowane). Stara binarka bez tej opcji kończy się `unknown argument` → błąd z podpowiedzią `brew upgrade whisper-cpp`.
* **Proces**: argumenty jako lista (`-m -l -t -nt --host 127.0.0.1 --port --inference-path`), stdin/stdout `/dev/null`, stderr drenowany (ogon ~8 KiB w błędach). Gotowość = `GET /health` 200 (model ładowany przed `listen`), limit `start_timeout` (120 s) → kill. Przed startem sprawdzenie, że port wolny (`port_precheck`). Jedno zapytanie naraz (`tokio::Mutex`). Wygaszacz (zadanie tokio na `Clock`, `Weak`) zabija proces po `idle` bezczynności, nie w trakcie zapytania; następne nagranie startuje go ponownie. `kill` + `wait` przy wygaszeniu, `shutdown()` i `Drop` — bez zombie. Brak binarki/modelu → `Error::Config` z podpowiedzią (`brew install whisper-cpp` / `curl -L -o … huggingface.co/ggerganov/whisper.cpp/…`). Ograniczenie: SIGKILL demona osieroca serwer (brak `PR_SET_PDEATHSIG` bez `libc`) — kolejny start zgłosi zajęty port z poleceniem `pkill`.
* **Bramka ciszy** (`is_silent`): < 0,5 s albo szczyt |próbki| < `silence_peak` → `""` bez zapytania (Whisper zmyśla zdania w ciszy). Dotyczy silnika lokalnego (podglądu i finału); speaches bez zmian. Tekst czyszczony z `[…]`/`(…)` (`clean_text`).
* **Podgląd na żywo** (`LocalPreview`): od 1,5 s audio co chwilę (300 ms po poprzednim wyniku) transkrypcja ostatnich 28 s (z „… ”, gdy ucięte) → `live_text()` → `Event::LiveText` + prewarm. Przed finałem podgląd w toku jest przerywany (finał czeka jednak, aż serwer dokończy bieżące zapytanie).
* Testy: `tests/local_engine.rs` — atrapa HTTP (ręczny `TcpListener`: `/health`, `/v1/audio/transcriptions`) + fałszywy `whisper-server` (skrypt sh: zapis argumentów/PID, `exec sleep`): start/health/argumenty/multipart, bramka ciszy (0 zapytań, także przez sesję), wygaszanie z `ManualClock` i restart, kill przy `Drop`/`shutdown` (brak wpisu w `/proc`), padnięcie ze stderr, timeout startu, brak binarki/modelu, zajęty port, sesja lokalna (podgląd + finał); jednostkowe w `local_engine.rs` i `config.rs`.
* **Test na Decku (AC3, wymaga użytkownika)**: `DIKTILO_LIVE_WAV=mowa-24k-mono.wav [DIKTILO_LOCAL_MODEL=…] [DIKTILO_LOCAL_SERVER=…] cargo test --test local_engine local_live -- --ignored --nocapture` (WAV np. z `diktilo record-test 5 /tmp/mowa.wav`); potem demon z `engine = "local"` w configu.

## Dostarczanie na Decka przez Butiko (TASK-76)

Wydania idą przez Butiko, nie scp. Wpis `diktilo` (`deck/apps.d/diktilo.toml` → `~/.config/butiko/apps.d/` na Decku, przeżywa
samoaktualizację Butiko; stary `diktilo-deck` jest tam ukryty) to `source = "git"` na `diktilo-linux` (klon `~/src/diktilo-linux`,
klucz SSH Decka) z przepisem z repo `deck/butiko.sh`. Binarek nie ma w gicie — przepis pobiera `diktilo` i `diktilo-okno` z VPS-a
(`ssh myvps`, `~/deck-dist/diktilo/`, sumy SHA256SUMS), robi kopię `.<stara wersja>.bak` (zostaje 5), podmienia pliki przez rename
i restartuje `diktilo.service` tylko gdy `stato.json` ma stan bezczynny/gotowe/blad (inaczej zostaje do ręcznego restartu).
Nie rusza Steama ani `diktilo-okno-box`. Wersja w Butiko = plik `VERSION` w repo.

Wydanie: (1) podbij wersję (`Cargo.toml` ×2 + `Cargo.lock` ×2), (2) zbuduj usługę i okno (`scripts/build-release-x86_64.sh`,
`scripts/build-tauri-x86_64.sh` — ciężkie, za zgodą), (3) `scripts/publish-deck.sh` (kopiuje do `~/deck-dist/diktilo/`, zapisuje
`VERSION`), (4) `git add VERSION && git commit && git push` — dopiero ten push pokazuje Deckowi nową wersję (przepis odmówi, gdy
wersja z klonu różni się od wersji na serwerze). Test przepisu bez ruszania Decka: `DIKTILO_BIN_DIR=/tmp/x DIKTILO_NO_RESTART=1`.
