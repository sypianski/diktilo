//! Konfiguracja TOML (domyślnie `~/.config/diktilo/config.toml`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, FieldError, Result};

/// Zmienna środowiskowa nadpisująca ścieżkę configu (używana w testach).
pub const CONFIG_ENV: &str = "DIKTILO_CONFIG";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub speaches_url: String,
    pub model: String,
    pub llm_endpoint: String,
    pub llm_model: String,
    pub llm_api_key: Option<String>,
    pub hotkey: String,
    pub prewarm_enabled: bool,
    pub audio_device: Option<String>,
    /// Własny prompt systemowy LLM; brak/pusty → `enhance::DEFAULT_SYSTEM_PROMPT`.
    pub llm_system_prompt: Option<String>,
    /// Wypełniacze usuwane przed LLM (domyślnie lista ze Swifta).
    pub filler_words: Vec<String>,
    /// Podział na akapity przed LLM (`IsTextFormattingEnabled`, domyślnie włączony).
    pub text_formatting: bool,
    /// Słownik zamian `[["oryginał, wariant", "zamiennik"], …]` stosowany przed LLM.
    #[serde(default)]
    pub replacements: Vec<(String, String)>,
    /// Poprawne zapisy nazw własnych (TASK-59.9.1): początek idzie do promptu transkrypcji batch,
    /// całość do promptu systemowego LLM. Kolejność = ważność (od najważniejszej).
    /// Scalane z plikiem `vocabulary_file` ([`Config::vocabulary_terms`]).
    #[serde(default)]
    pub vocabulary: Vec<String>,
    /// Opcjonalny plik z terminami (jeden na linię, `#` = komentarz; format `slownik.txt`
    /// starego `diktilo.py`), np. `~/.config/diktilo/slownik.txt`. Brak/pusty = tylko `vocabulary`.
    #[serde(default)]
    pub vocabulary_file: Option<String>,
    /// Katalog mostu dla aplikacji (TASK-56): `stato.json` + kolejka `ctl`, zgodne ze starym
    /// `diktilo.py` (Ludilo, Spektilo). Zwykle `~/.local/state/diktilo`. Brak = most wyłączony
    /// (tak, by nie kolidować z działającą usługą Python). Pole chronione przed zmianą z GUI.
    #[serde(default)]
    pub app_bridge_dir: Option<String>,
    /// Fidbek głosowy (TASK-64): przytrzymanie L5+R5 (Deck) albo Y+L4+R4 (pad 8BitDo: małe przyciski BTN_C/BTN_Z) przez 0,5 s
    /// robi zrzut ekranu i nagrywa uwagę, którą następne przytrzymanie wysyła jako prośbę do
    /// folderu Syncthinga (`fidbek_root`). Domyślnie wyłączony. Pole chronione przed zmianą z GUI
    /// (zrzut ekranu i zapis plików poza katalogami Diktilo).
    #[serde(default)]
    pub fidbek: bool,
    /// Korzeń biblioteki wideo, w którego `.spektilo/` trafiają prośby fidbeku (domyślnie
    /// `~/video/YouTube`). Pole chronione przed zmianą z GUI.
    #[serde(default)]
    pub fidbek_root: Option<String>,
    /// Fidbek z oknem: skrót nie nagrywa na przytrzymanie, tylko robi zrzut ekranu i otwiera okno z
    /// polem tekstowym (pisanie, dyktowanie, przełącznik „załącz zrzut”). Wymaga `fidbek = true`.
    /// Pole chronione przed zmianą z GUI.
    #[serde(default)]
    pub fidbek_okno: bool,
    /// Zrzut ekranu przy fidbeku głosowym (skrót L4+R4 na Decku, bez okna): `false` = uwaga idzie bez zrzutu
    /// (serwer zakłada tiket tak samo, w opisie „brak”). Domyślnie `true`. W oknie fidbeku (`fidbek_okno`) o zrzucie
    /// decyduje przełącznik „załącz zrzut”. Pole chronione przed zmianą z GUI (jak `fidbek`).
    #[serde(default = "default_true")]
    pub fidbek_zrzut: bool,
    /// Fidbek „przełącznik” (TASK-79): krótkie wciśnięcie skrótu (Deck L5+R5) startuje nagranie uwagi (mały pasek u góry,
    /// bez tekstu), kolejne je kończy i wysyła; przytrzymanie 0,7 s (z paskiem postępu) otwiera przegląd propozycji tiketów
    /// z ostatniej uwagi bezpośrednio w nakładce demona (bez okna i bez Steama; sterowanie tylko L5/R5:
    /// R5 dalej, L5 zaznacz, przytrzymany R5 zatwierdza, przytrzymany L5 odrzuca). Formularz z polem tekstowym nie jest wtedy otwierany. Wymaga
    /// `fidbek = true`; okno przeglądu (`fidbek_okno = true`) to tylko zapas, gdy nie ma nakładki. Pole chronione przed zmianą z GUI.
    #[serde(default)]
    pub fidbek_przelacznik: bool,
    /// Polecenie otwierające okno fidbeku (argv bez powłoki, argumenty rozdzielone białymi znakami;
    /// pierwszy człon to program). Brak = `diktilo-okno`. Na Decku w trybie gry okno dostaje fokus
    /// tylko z Steama, np. `steam steam://rungameid/<id skrótu non-Steam>`. Pole chronione.
    #[serde(default)]
    pub fidbek_okno_cmd: Option<String>,
    /// Polecenie otwierające aplikację Tikety (argv bez powłoki, argumenty rozdzielone białymi znakami), np.
    /// `steam steam://rungameid/<id skrótu non-Steam „Tikety”>`. W trybie przełącznika (`fidbek_przelacznik`)
    /// przytrzymanie skrótu fidbeku (0,7 s) uruchamia je zamiast przeglądu w nakładce, a komunikat po tiketach podpowiada
    /// to przytrzymanie. Brak = przegląd w nakładce / oknie jak dotąd. Pole chronione przed zmianą z GUI.
    #[serde(default)]
    pub fidbek_tikety_cmd: Option<String>,
    /// Adres HTTPS prośb fidbeku na serwerze (TASK-86.6, PC-013 w repo yt), np.
    /// `https://vps.example.ts.net/api/prosba` (trasa `tailscale serve`, tylko tailnet). Gdy ustawiony wraz z
    /// `fidbek_token_file`, prośby `fidbek*` idą jednym wywołaniem HTTPS (odpowiedź w sekundach), a pliki w Syncthingu
    /// są zapasem na brak sieci. Brak = tylko pliki. Dozwolone `https://`; `http://` tylko dla pętli zwrotnej (testy).
    /// Pole chronione przed zmianą z GUI (adres, do którego idzie token).
    #[serde(default)]
    pub fidbek_http_url: Option<String>,
    /// Plik z tokenem Decka dla `fidbek_http_url` (zwykły plik, tryb 0600, `~/…` albo ścieżka bezwzględna). Token jest
    /// osobny od tokenów innych usług i obejmuje na serwerze wyłącznie prośby `fidbek*`. Pole chronione.
    #[serde(default)]
    pub fidbek_token_file: Option<String>,
    /// Plik JSON usługi korekto (`{"url": "...", "token": "...", "transkrypcja": true}`, ten sam co
    /// w `diktilo.py`, zwykle `~/.config/diktilo/korekto.json`). Gdy `transkrypcja` jest `true`,
    /// nagranie leci najpierw na large-v3 na Macu (przez VPS), a dopiero przy błędzie do
    /// lokalnego silnika. Zawiera token, więc pole jest chronione przed zmianą z GUI. Brak =
    /// tylko silnik z `engine`.
    #[serde(default)]
    pub korekto_file: Option<String>,
    /// Ile ms początku nagrania odrzucić: narzędzie nagrywające na Decku zaczyna od pełnoskalowego
    /// trzasku ~20 ms. (Własny sygnał startowy nie jest wycinany — pierwsze 0,5 s tylko nie liczy
    /// się do oceny ciszy, patrz `local_engine::GATE_SKIP_MS`.) 0 = bez wycinania.
    #[serde(default = "default_lead_trim_ms")]
    pub lead_trim_ms: u32,
    /// Tryb skrótu: `push_to_talk` (domyślny) | `toggle` (TASK-41).
    #[serde(default)]
    pub hotkey_mode: crate::hotkey::HotkeyMode,
    /// Backend skrótu: `auto` (portal → evdev) | `portal` | `evdev`.
    #[serde(default)]
    pub hotkey_backend: crate::hotkey::BackendPreference,
    /// Długość ODCINKA nagrania [s] (TASK-70, ciągły bufor): po niej demon rozpoznaje i wkleja
    /// odcinek, a nagrywanie trwa dalej bez luki (wpisy historii z tym samym `utterance`).
    /// Do 0.2.37 był to twardy limit nagrania; dziś limitem całości jest `hotkey_max_total_secs`.
    pub hotkey_max_recording_secs: u64,
    /// Bezpiecznik całej wypowiedzi [s] (zgubione puszczenie klawisza, TASK-70): po nim stop
    /// z innym sygnałem niż zwykły; ~15 s wcześniej sygnał ostrzegawczy. Równy
    /// `hotkey_max_recording_secs` = dawne zachowanie (jeden odcinek, potem stop).
    pub hotkey_max_total_secs: u64,
    /// Próg debounce drgania klawisza [ms].
    pub hotkey_debounce_ms: u64,
    /// Ile ostatnich nagrań trzymać jako WAV obok `historia.jsonl` (`nagrania/<id>.wav`,
    /// TASK-70 AC5; `diktilo retranscribe <id>`). 0 = nie zapisuj.
    pub recordings_keep: u32,
    /// Łączny limit katalogu nagrań [MB]; najstarsze są usuwane rotacyjnie.
    pub recordings_max_mb: u64,
    /// Plik przycisków pada dla `hotkey_backend = "pad"` (TASK-49); brak/pusty =
    /// `~/.config/diktilo/przyciski.json` (format starego klienta z Decka).
    #[serde(default)]
    pub pad_buttons_file: Option<String>,
    /// Sposób dostarczenia tekstu do okna: `type` | `ctrl_v` | `clipboard_only` (TASK-42).
    pub paste_mode: crate::paste::PasteMode,
    /// Skrót w trybie `ctrl_v`: `ctrl_v` | `ctrl_shift_v` (terminale).
    pub paste_shortcut: crate::paste::PasteShortcut,
    /// Język dyktowania dla speaches (np. `"pl"`); brak/`"auto"` = autodetekcja (TASK-43).
    #[serde(default)]
    pub language: Option<String>,
    /// Opcjonalny klucz API speaches (`Authorization: Bearer …` w WS i batch); brak/pusty =
    /// bez nagłówka. Maskowany w `--print-config` jak każde `*_api_key` (TASK-45/A8).
    #[serde(default)]
    pub speaches_api_key: Option<String>,
    /// Sygnalizacja stanu: `notify` (domyślnie) | `beep` | `both` (TASK-50).
    #[serde(default)]
    pub feedback: crate::app::notify::FeedbackMode,
    /// Kolorowy znak stanu na ekranie pod gamescope (czerwony = nagrywanie, pomarańczowy =
    /// rozpoznawanie, zielony = gotowe, fioletowy = błąd), obok `feedback`. Domyślnie wyłączony.
    #[serde(default)]
    pub overlay: bool,
    /// Host SSH z Herdrem (np. `myvps`): w Konsole nakładka siada wtedy na polu tekstowym
    /// Claude Code w pane'ie z fokusem zamiast u góry ekranu. Pole chronione (dokąd łączy się `ssh`).
    #[serde(default)]
    pub overlay_herdr_host: Option<String>,
    /// Na czas dyktowania zatrzymuje odtwarzacze MPRIS (mpv, przeglądarka) i wycisza pozostałe
    /// strumienie dźwięku (gry). Po nagraniu wszystko wraca. Domyślnie wyłączone.
    #[serde(default)]
    pub pause_media: bool,
    /// Do ilu procent ściszać strumienie bez MPRIS (gry) przy `pause_media`; `0` = wyciszenie.
    #[serde(default)]
    pub duck_percent: u8,
    /// Przesunięcie chromu Herdra (panel boczny, pasek) w komórkach `[kolumny, rzędy]`; brak =
    /// z różnicy między siatką terminala a obszarem pane'ów.
    #[serde(default)]
    pub overlay_herdr_chrome: Option<[u32; 2]>,
    /// Korekta lewego górnego rogu siatki terminala względem okna w pikselach `[x, y]`.
    #[serde(default)]
    pub overlay_grid_origin: Option<[i32; 2]>,
    /// Czekanie po zmapowaniu okna nakładki przed pierwszą klatką, w ms (domyślnie 300, max 1000).
    /// Tyle najwcześniej pojawia się nakładka po wciśnięciu skrótu; za mało → pierwsza klatka ginie.
    #[serde(default)]
    pub overlay_map_settle_ms: Option<u64>,
    /// Silnik transkrypcji: `speaches` (domyślnie) | `local` (whisper-server, TASK-48).
    #[serde(default)]
    pub engine: crate::local_engine::Engine,
    /// Binarka `whisper-server` (pełna ścieżka albo nazwa w `PATH`).
    #[serde(default = "default_local_server_path")]
    pub local_server_path: String,
    /// Model whisper.cpp (`ggml-*.bin`, `~/` rozwijane).
    #[serde(default = "default_local_model")]
    pub local_model: String,
    /// Wątki `whisper-server` (`-t`).
    #[serde(default = "default_local_threads")]
    pub local_threads: u32,
    /// Port lokalny serwera (inny niż `DIKTILO_PORT` = 8177 starej usługi Python).
    #[serde(default = "default_local_port")]
    pub local_port: u16,
    /// Po tylu sekundach bezczynności proces serwera jest zamykany.
    #[serde(default = "default_local_idle_secs")]
    pub local_idle_secs: u64,
    /// Bramka ciszy silnika lokalnego: szczyt próbki (skala 32767) poniżej = cisza;
    /// 0 = tylko odrzucanie nagrań < 0,5 s.
    #[serde(default = "default_silence_peak")]
    pub silence_peak: u32,
}

fn default_local_server_path() -> String {
    crate::local_engine::DEFAULT_SERVER_PATH.into()
}
fn default_local_model() -> String {
    crate::local_engine::DEFAULT_MODEL.into()
}
fn default_local_threads() -> u32 {
    crate::local_engine::DEFAULT_THREADS
}
fn default_local_port() -> u16 {
    crate::local_engine::DEFAULT_PORT
}
fn default_local_idle_secs() -> u64 {
    crate::local_engine::DEFAULT_IDLE_SECS
}
/// Domyślny trzask startu: ~42 ms (20 ms zaczyna się po ~22 ms), z zapasem.
pub const DEFAULT_LEAD_TRIM_MS: u32 = 120;
/// Górna granica `lead_trim_ms` (więcej zjadałoby mowę).
pub const MAX_LEAD_TRIM_MS: u32 = 1000;
fn default_true() -> bool {
    true
}
fn default_lead_trim_ms() -> u32 {
    DEFAULT_LEAD_TRIM_MS
}

fn default_silence_peak() -> u32 {
    crate::local_engine::DEFAULT_SILENCE_PEAK
}

impl Default for Config {
    fn default() -> Self {
        Self {
            speaches_url: "http://100.64.0.10:8000".into(),
            model: "Systran/faster-whisper-small".into(),
            llm_endpoint: String::new(),
            llm_model: String::new(),
            llm_api_key: None,
            hotkey: "F9".into(),
            prewarm_enabled: true,
            audio_device: None,
            llm_system_prompt: None,
            filler_words: crate::enhance::chain::DEFAULT_FILLER_WORDS
                .iter()
                .map(|w| (*w).to_owned())
                .collect(),
            text_formatting: true,
            replacements: Vec::new(),
            vocabulary: Vec::new(),
            vocabulary_file: None,
            app_bridge_dir: None,
            fidbek: false,
            fidbek_root: None,
            fidbek_okno: false,
            fidbek_zrzut: true,
            fidbek_przelacznik: false,
            fidbek_okno_cmd: None,
            fidbek_tikety_cmd: None,
            fidbek_http_url: None,
            fidbek_token_file: None,
            hotkey_mode: crate::hotkey::HotkeyMode::PushToTalk,
            hotkey_backend: crate::hotkey::BackendPreference::Auto,
            hotkey_max_recording_secs: 120,
            hotkey_max_total_secs: 1800,
            hotkey_debounce_ms: 30,
            recordings_keep: 10,
            recordings_max_mb: 60,
            pad_buttons_file: None,
            paste_mode: Default::default(),
            paste_shortcut: Default::default(),
            language: None,
            speaches_api_key: None,
            feedback: Default::default(),
            overlay: false,
            overlay_herdr_host: None,
            pause_media: false,
            duck_percent: 0,
            overlay_herdr_chrome: None,
            overlay_grid_origin: None,
            overlay_map_settle_ms: None,
            engine: Default::default(),
            local_server_path: default_local_server_path(),
            local_model: default_local_model(),
            local_threads: default_local_threads(),
            local_port: default_local_port(),
            local_idle_secs: default_local_idle_secs(),
            silence_peak: default_silence_peak(),
            korekto_file: None,
            lead_trim_ms: default_lead_trim_ms(),
        }
    }
}

/// Ścieżka pliku configu: `$DIKTILO_CONFIG` albo `~/.config/diktilo/config.toml`.
pub fn config_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os(CONFIG_ENV) {
        return Ok(PathBuf::from(p));
    }
    dirs::config_dir()
        .map(|d| d.join("diktilo").join("config.toml"))
        .ok_or_else(|| Error::Config("brak katalogu konfiguracji".into()))
}

impl Config {
    /// Parsuje TOML; brakujące pola dostają wartości domyślne.
    pub fn from_toml(s: &str) -> Result<Self> {
        toml::from_str(s).map_err(|e| Error::Config(e.to_string()))
    }

    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| Error::Config(e.to_string()))
    }

    /// Tabela TOML z zamaskowanymi (`"***"`) niepustymi polami kończącymi się na `_api_key`.
    /// Maskowanie jest generyczne (po sufiksie), więc obejmuje też przyszłe klucze; używa jej
    /// zarówno `--print-config`, jak i ręczny `Debug` (żeby `{:?}` nie ujawniał kluczy).
    fn masked_table(&self) -> Result<toml::Table> {
        let mut table = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        for (k, v) in table.iter_mut() {
            if k.ends_with("_api_key") && v.as_str().is_some_and(|s| !s.is_empty()) {
                *v = toml::Value::String(MASK.into());
            }
        }
        Ok(table)
    }

    /// Jak [`Config::to_toml`], ale każde niepuste pole kończące się na `_api_key`
    /// jest zamaskowane (`"***"`) — do wydruku (`--print-config`), nie do zapisu.
    pub fn to_toml_masked(&self) -> Result<String> {
        toml::to_string_pretty(&self.masked_table()?).map_err(|e| Error::Config(e.to_string()))
    }

    /// Pary (pole klucza, adres, klucz) wg [`API_KEY_ENDPOINTS`] — wartości wyciągane
    /// generycznie z tabeli TOML (brak/`None` → pusty napis / `None`).
    fn key_bindings(&self) -> Result<Vec<(&'static str, String, Option<String>)>> {
        let t = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        let get = |k: &str| t.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        Ok(API_KEY_ENDPOINTS
            .iter()
            .map(|(key, url)| (*key, get(url).unwrap_or_default(), get(key)))
            .collect())
    }

    /// Klucze API (niepuste), które poszłyby nieszyfrowanym kanałem (`http://`/`ws://`)
    /// do hosta spoza zaufanych zakresów (pętla zwrotna, Tailscale): (pole klucza, pole adresu, adres).
    fn plaintext_secrets(&self) -> Vec<(&'static str, &'static str, String)> {
        self.key_bindings()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, url, key)| {
                key.as_deref().is_some_and(|k| !k.is_empty()) && is_plaintext_untrusted(url)
            })
            .map(|(key, url, _)| (key, endpoint_field(key).unwrap_or("?"), url))
            .collect()
    }

    /// Ostrzeżenia o kluczach API wysyłanych nieszyfrowanym kanałem (`http://`/`ws://`)
    /// do hosta spoza zaufanych zakresów (pętla zwrotna, Tailscale). Nie blokuje wczytania —
    /// zapis z GUI blokuje [`Config::validate`].
    pub fn plaintext_secret_warnings(&self) -> Vec<String> {
        self.plaintext_secrets()
            .into_iter()
            .map(|(_, name, url)| {
                format!(
                    "{name} ({url}) używa nieszyfrowanego http/ws, a klucz API zostanie wysłany \
                     jawnym tekstem — użyj https/wss albo adresu w tailnecie/localhost"
                )
            })
            .collect()
    }

    /// Ostrzeżenie, gdy plik configu jest czytelny dla grupy/innych (`mode & 0o077`)
    /// ORAZ zawiera niepusty klucz API. `None` = wszystko w porządku.
    pub fn loose_permissions_warning(&self, path: &std::path::Path) -> Option<String> {
        use std::os::unix::fs::PermissionsExt;
        let has_secret = toml::Table::try_from(self)
            .ok()?
            .iter()
            .any(|(k, v)| k.ends_with("_api_key") && v.as_str().is_some_and(|s| !s.is_empty()));
        if !has_secret {
            return None;
        }
        let mode = std::fs::metadata(path).ok()?.permissions().mode() & 0o777;
        (mode & 0o077 != 0).then(|| {
            format!(
                "plik configu {} zawiera klucz API, a ma uprawnienia {:o} (czytelny dla innych) — \
                 ustaw `chmod 600 {}`",
                path.display(),
                mode,
                path.display()
            )
        })
    }

    /// Wczytuje plik; gdy nie istnieje — zwraca domyślną konfigurację.
    pub fn load_from(path: &std::path::Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => {
                let cfg = Self::from_toml(&s)?;
                if let Some(w) = cfg.loose_permissions_warning(path) {
                    tracing::warn!("{w}");
                }
                for w in cfg.plaintext_secret_warnings() {
                    tracing::warn!("{w}");
                }
                for e in cfg.exec_field_errors() {
                    tracing::warn!("config {}: {} ({})", path.display(), e.message, e.field);
                }
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn load() -> Result<Self> {
        Self::load_from(&config_path()?)
    }

    /// Kopia z zamaskowanymi (`"***"`) niepustymi polami `*_api_key` — dla GUI (TASK-47).
    pub fn masked(&self) -> Result<Self> {
        self.masked_table()?
            .try_into()
            .map_err(|e: toml::de::Error| Error::Config(e.to_string()))
    }

    /// Błędy pól dla kluczy `*_api_key` odesłanych jako [`MASK`], choć powiązany z nimi adres
    /// ([`API_KEY_ENDPOINTS`]) różni się od zapisanego w `old` (po normalizacji
    /// [`same_endpoint`]). Zapisany klucz NIE może zostać przypięty do nowego adresu
    /// (confused deputy: skompromitowane okno podmienia adres i odsyła `"***"`).
    /// Klucz bez wpisu w tabeli traktujemy jak przy zmienionym adresie.
    pub fn masked_key_rebinds(&self, old: &Config) -> Result<Vec<FieldError>> {
        let new = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        let old = toml::Table::try_from(old).map_err(|e| Error::Config(e.to_string()))?;
        let s = |t: &toml::Table, k: &str| t.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        let mut errs = Vec::new();
        for k in new.keys().filter(|k| k.ends_with("_api_key")) {
            if s(&new, k).as_deref() != Some(MASK) {
                continue;
            }
            if s(&old, k).is_none_or(|v| v.is_empty()) {
                continue; // nie ma czego przenosić — `unmask_from` da pusty klucz
            }
            let same = endpoint_field(k).is_some_and(|u| {
                same_endpoint(
                    &s(&new, u).unwrap_or_default(),
                    &s(&old, u).unwrap_or_default(),
                )
            });
            if !same {
                errs.push(FieldError::new(
                    k.as_str(),
                    "zmieniono adres — wpisz klucz ponownie",
                ));
            }
        }
        Ok(errs)
    }

    /// Pola `*_api_key` równe [`MASK`] (okno odsyła zamaskowaną wartość) przejmują wartość
    /// z `old` — zamaskowany klucz nigdy nie nadpisuje prawdziwego. Klucz jest przenoszony
    /// TYLKO gdy powiązany adres się nie zmienił; inaczej zostaje pusty (por.
    /// [`Config::masked_key_rebinds`], którym `Core::set_config` odrzuca taki zapis).
    pub fn unmask_from(&self, old: &Config) -> Result<Self> {
        let rebinds: Vec<String> = self
            .masked_key_rebinds(old)?
            .into_iter()
            .map(|e| e.field)
            .collect();
        let mut new = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        let old = toml::Table::try_from(old).map_err(|e| Error::Config(e.to_string()))?;
        for (k, v) in new.iter_mut() {
            if k.ends_with("_api_key") && v.as_str() == Some(MASK) {
                match old.get(k) {
                    Some(o) if !rebinds.contains(k) => *v = o.clone(),
                    _ => *v = toml::Value::String(String::new()),
                }
            }
        }
        new.try_into()
            .map_err(|e: toml::de::Error| Error::Config(e.to_string()))
    }

    /// Walidacja pól przed zapisem z GUI (TASK-47). Pusta lista = poprawny config.
    pub fn validate(&self) -> Vec<FieldError> {
        let mut errs = Vec::new();
        let url_ok = |u: &str, schemes: &[&str]| {
            let u = u.trim();
            !u.chars().any(char::is_whitespace)
                && u.split_once("://").is_some_and(|(s, rest)| {
                    schemes.contains(&s.to_ascii_lowercase().as_str()) && !rest.is_empty()
                })
        };
        if !url_ok(&self.speaches_url, &["http", "https"]) {
            errs.push(FieldError::new(
                "speaches_url",
                "adres speaches musi zaczynać się od http:// lub https://",
            ));
        }
        if self.model.trim().is_empty() {
            errs.push(FieldError::new("model", "model nie może być pusty"));
        }
        if !self.llm_endpoint.trim().is_empty() && !url_ok(&self.llm_endpoint, &["http", "https"]) {
            errs.push(FieldError::new(
                "llm_endpoint",
                "adres LLM musi być pusty albo zaczynać się od http:// lub https://",
            ));
        }
        if let Err(e) = crate::hotkey::HotkeySpec::parse(&self.hotkey) {
            errs.push(FieldError::new("hotkey", format!("niepoprawny skrót: {e}")));
        }
        if !(1..=3600).contains(&self.hotkey_max_recording_secs) {
            errs.push(FieldError::new(
                "hotkey_max_recording_secs",
                "limit nagrania: 1–3600 s",
            ));
        }
        if !(1..=14_400).contains(&self.hotkey_max_total_secs) {
            errs.push(FieldError::new(
                "hotkey_max_total_secs",
                "limit całej wypowiedzi: 1–14400 s",
            ));
        }
        if self.recordings_keep > 1000 {
            errs.push(FieldError::new(
                "recordings_keep",
                "liczba zachowanych nagrań: 0–1000",
            ));
        }
        if !(1..=10_000).contains(&self.recordings_max_mb) {
            errs.push(FieldError::new(
                "recordings_max_mb",
                "limit katalogu nagrań: 1–10000 MB",
            ));
        }
        if self.hotkey_debounce_ms > 1000 {
            errs.push(FieldError::new("hotkey_debounce_ms", "debounce: 0–1000 ms"));
        }
        if !crate::modes::valid_language(self.language.as_deref()) {
            errs.push(FieldError::new(
                "language",
                "język: kod ISO (np. „pl”) albo „auto”",
            ));
        }
        errs.extend(self.exec_field_errors());
        errs.extend(self.text_list_errors());
        for (name, key) in [
            ("llm_api_key", &self.llm_api_key),
            ("speaches_api_key", &self.speaches_api_key),
        ] {
            if key
                .as_deref()
                .is_some_and(|k| k.chars().any(char::is_control) || k == MASK)
            {
                errs.push(FieldError::new(name, "niepoprawny klucz API"));
            }
        }
        for (key, _, _) in self.plaintext_secrets() {
            errs.push(FieldError::new(
                key,
                "klucz API poszedłby jawnym tekstem (http/ws) do hosta spoza localhost/tailnetu \
                 — użyj https albo adresu w tailnecie",
            ));
        }
        if self
            .llm_system_prompt
            .as_deref()
            .is_some_and(|p| p.chars().count() > 8000)
        {
            errs.push(FieldError::new(
                "llm_system_prompt",
                "prompt: max 8000 znaków",
            ));
        }
        errs
    }

    /// Błędy pól, które trafiają do `exec`/argv podprocesów albo wskazują pliki (F1, TASK-57):
    /// `local_server_path` (program), `local_model` (`-m`), `pad_buttons_file`, `local_port`,
    /// `audio_device` (`--target`/`-D`/`--device=`). Część [`Config::validate`] (blokada zapisu
    /// z GUI); [`Config::load_from`] wypisuje je tylko jako ostrzeżenia.
    ///
    /// Zasada: pole wskazujące PROGRAM jest chronione ([`PROTECTED_FIELDS`]); wartości danych
    /// trafiające do argv/ścieżek podlegają SEMANTYCZNEJ liście dozwolonych (co wartość znaczy
    /// dla programu docelowego), nie czarnej liście znaków. Przykład: `arecord -D
    /// "tee:null,|polecenie,raw"` uruchamia polecenie przez wtyczkę ALSA, choć nie ma w tym
    /// znaków sterujących ani wiodącego `-`. Pola, których wartość dociera do podprocesu
    /// także z innych źródeł (plik, env), są sprawdzane drugi raz w miejscu wykonania
    /// (`audio::detect_capture_command_in` → [`is_safe_audio_device`]).
    pub fn exec_field_errors(&self) -> Vec<FieldError> {
        let mut errs = Vec::new();
        if let Some(why) = path_problem(&self.local_server_path, true) {
            errs.push(FieldError::new(
                "local_server_path",
                format!("program whisper-server: {why}"),
            ));
        }
        if let Some(why) = path_problem(&self.local_model, false) {
            errs.push(FieldError::new(
                "local_model",
                format!("model whisper: {why}"),
            ));
        }
        if let Some(why) = self
            .pad_buttons_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "pad_buttons_file",
                format!("plik przycisków pada: {why}"),
            ));
        }
        if let Some(why) = self
            .vocabulary_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "vocabulary_file",
                format!("plik słownika: {why}"),
            ));
        }
        if let Some(why) = self
            .korekto_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "korekto_file",
                format!("plik usługi korekto: {why}"),
            ));
        }
        if self.lead_trim_ms > MAX_LEAD_TRIM_MS {
            errs.push(FieldError::new(
                "lead_trim_ms",
                format!("wycinanie początku: 0–{MAX_LEAD_TRIM_MS} ms"),
            ));
        }
        if let Some(why) = self
            .app_bridge_dir
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "app_bridge_dir",
                format!("katalog mostu dla aplikacji: {why}"),
            ));
        }
        if let Some(why) = self
            .fidbek_root
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "fidbek_root",
                format!("korzeń biblioteki dla fidbeku: {why}"),
            ));
        }
        if let Some(cmd) = self.fidbek_okno_cmd.as_deref() {
            if cmd.chars().count() > 512 || cmd.chars().any(char::is_control) {
                errs.push(FieldError::new(
                    "fidbek_okno_cmd",
                    "polecenie okna fidbeku: do 512 znaków, bez znaków sterujących",
                ));
            }
        }
        if let Some(cmd) = self.fidbek_tikety_cmd.as_deref() {
            if cmd.chars().count() > 512 || cmd.chars().any(char::is_control) {
                errs.push(FieldError::new(
                    "fidbek_tikety_cmd",
                    "polecenie aplikacji Tikety: do 512 znaków, bez znaków sterujących",
                ));
            }
        }
        if let Some(url) = self.fidbek_http_url.as_deref().filter(|u| !u.trim().is_empty()) {
            if let Some(why) = http_url_problem(url) {
                errs.push(FieldError::new("fidbek_http_url", format!("adres HTTPS fidbeku: {why}")));
            }
        }
        if let Some(why) = self
            .fidbek_token_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new("fidbek_token_file", format!("plik tokenu fidbeku: {why}")));
        }
        if self.local_port < 1024 || self.local_port == LEGACY_PYTHON_PORT {
            errs.push(FieldError::new(
                "local_port",
                "port lokalny: 1024–65535, inny niż 8177 (stara usługa na Decku)",
            ));
        }
        // Lista dozwolonych, nie czarna lista znaków: ciąg ALSA `tee:…,|polecenie` / `file:…`
        // wykonuje polecenie albo nadpisuje plik w `arecord -D` (patrz `is_safe_audio_device`).
        if self
            .audio_device
            .as_deref()
            .is_some_and(|d| !d.is_empty() && !is_safe_audio_device(d))
        {
            errs.push(FieldError::new("audio_device", AUDIO_DEVICE_MESSAGE));
        }
        errs
    }

    /// Limity rozmiaru list przetwarzania tekstu (`filler_words`, `replacements`) — bez nich
    /// łańcuch zamian (`a` → `a a a a` powtórzone w kilkunastu grupach) rośnie wykładniczo
    /// i wyczerpuje pamięć demona. Część [`Config::validate`].
    fn text_list_errors(&self) -> Vec<FieldError> {
        let mut errs = Vec::new();
        if self.filler_words.len() > MAX_FILLER_WORDS
            || self
                .filler_words
                .iter()
                .any(|w| w.chars().count() > MAX_FILLER_WORD_CHARS)
        {
            errs.push(FieldError::new(
                "filler_words",
                format!(
                    "wypełniacze: max {MAX_FILLER_WORDS} słów, każde max \
                     {MAX_FILLER_WORD_CHARS} znaków"
                ),
            ));
        }
        if self.replacements.len() > MAX_REPLACEMENTS
            || self.replacements.iter().any(|(o, r)| {
                o.chars().count() > MAX_REPLACEMENT_ORIGINAL_CHARS
                    || r.chars().count() > MAX_REPLACEMENT_CHARS
            })
        {
            errs.push(FieldError::new(
                "replacements",
                format!(
                    "zamiany: max {MAX_REPLACEMENTS} pozycji, oryginał max \
                     {MAX_REPLACEMENT_ORIGINAL_CHARS} znaków, zamiennik max \
                     {MAX_REPLACEMENT_CHARS} znaków"
                ),
            ));
        }
        if self.vocabulary.len() > crate::vocabulary::MAX_VOCABULARY
            || self.vocabulary.iter().any(|t| {
                !crate::vocabulary::is_valid_term(t)
                    || t.chars().count() > crate::vocabulary::MAX_VOCABULARY_TERM_CHARS
            })
        {
            errs.push(FieldError::new(
                "vocabulary",
                format!(
                    "słownik: max {} terminów, każdy niepusty, bez znaków sterujących, max {} znaków",
                    crate::vocabulary::MAX_VOCABULARY,
                    crate::vocabulary::MAX_VOCABULARY_TERM_CHARS
                ),
            ));
        }
        errs
    }

    /// Terminy słownika: `vocabulary` z configu + plik `vocabulary_file` (jeśli ustawiony),
    /// bez duplikatów; pierwszeństwo ma config. Brak/nieczytelny plik to nie błąd. Bez
    /// `vocabulary_file` nie ma żadnego odczytu z dysku.
    pub fn vocabulary_terms(&self) -> Vec<String> {
        let from_file = self
            .vocabulary_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(|p| crate::vocabulary::load_file(&expand_home_path(p)))
            .unwrap_or_default();
        crate::vocabulary::merge(&self.vocabulary, from_file)
    }

    /// Plik usługi korekto (`korekto_file`) po rozwinięciu `~`; `None` = brak zdalnego rozpoznawania.
    pub fn korekto_path(&self) -> Option<std::path::PathBuf> {
        self.korekto_file
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(expand_home_path)
    }

    /// Katalog mostu dla aplikacji (`app_bridge_dir`) po rozwinięciu `~`; `None` = wyłączony.
    pub fn app_bridge_path(&self) -> Option<std::path::PathBuf> {
        self.app_bridge_dir
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(expand_home_path)
    }

    /// Plik tokenu fidbeku (`fidbek_token_file`) po rozwinięciu `~`; brak/pusty = `None`.
    pub fn fidbek_token_path(&self) -> Option<std::path::PathBuf> {
        self.fidbek_token_file
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(expand_home_path)
    }

    /// Korzeń biblioteki dla fidbeku (`fidbek_root`) po rozwinięciu `~`; brak/pusty =
    /// [`DEFAULT_FIDBEK_ROOT`].
    pub fn fidbek_root_path(&self) -> std::path::PathBuf {
        let raw = self
            .fidbek_root
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or(DEFAULT_FIDBEK_ROOT);
        expand_home_path(raw)
    }

    /// Błędy dla pól [`PROTECTED_FIELDS`], których wartość różni się od zapisanej w `old`.
    /// Takie pola wskazują program do uruchomienia — zmienia się je wyłącznie ręcznie w pliku
    /// configu, nigdy z GUI (`Core::set_config`), bo skompromitowany WebView mógłby inaczej
    /// uruchomić dowolny plik (F1, TASK-57).
    pub fn protected_changes(&self, old: &Config) -> Result<Vec<FieldError>> {
        let new = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        let old = toml::Table::try_from(old).map_err(|e| Error::Config(e.to_string()))?;
        Ok(PROTECTED_FIELDS
            .iter()
            .filter(|k| new.get(**k) != old.get(**k))
            .map(|k| FieldError::new(*k, PROTECTED_FIELD_MESSAGE))
            .collect())
    }

    /// Zapis atomowy z uprawnieniami `0600` (plik tymczasowy + `rename`).
    pub fn save_to(&self, path: &std::path::Path) -> Result<()> {
        crate::paths::write_atomic_private(path, self.to_toml()?.as_bytes())?;
        Ok(())
    }
}

/// Wartość zamaskowanego klucza API.
pub const MASK: &str = "***";

/// Port `DIKTILO_PORT` starej usługi Python na Decku — `local_port` nie może go zająć.
pub const LEGACY_PYTHON_PORT: u16 = 8177;

/// Pola chronione (F1, TASK-57): wskazują PROGRAM/plik wykonywalny uruchamiany przez demona.
/// Z GUI (`Core::set_config`) nie da się ich zmienić — tylko ręcznie w pliku configu. Pozostałe
/// pola trafiające do argv (`local_model` → `-m`, `audio_device` → `--target`/`-D`/`--device=`,
/// `language` → `-l`, `hotkey`, `paste_*`) to dane, nie programy: podlegają semantycznej liście
/// dozwolonych ([`Config::exec_field_errors`], [`is_safe_audio_device`], `valid_language`,
/// parsowanie skrótu, enumy) — nie czarnej liście znaków. Każde pole [`Config`] musi być
/// w [`PROTECTED_FIELDS`] albo [`GUI_FIELDS`] (test `field_classes_cover_all_config_fields`).
///
/// `vocabulary_file` jest tu z innego powodu niż `local_server_path`: nie uruchamia programu,
/// ale wskazuje plik, którego LINIE trafiają jako „terminy” do promptu LLM (`llm_endpoint`) i
/// transkrypcji (`speaches_url`) — oba adresy zmienia GUI, więc skompromitowane okno mogłoby
/// ustawić `~/.ssh/…` albo sam `config.toml` i wyprowadzić jego treść do własnego serwera.
///
/// `app_bridge_dir` wskazuje katalog, w którym demon tworzy FIFO i do którego zapisuje
/// wyniki dyktowania (`stato.json`) — okno nie może go przekierować ani włączyć.
pub const PROTECTED_FIELDS: &[&str] = &[
    "local_server_path",
    "vocabulary_file",
    "app_bridge_dir",
    "fidbek",
    "fidbek_root",
    "fidbek_okno",
    "fidbek_zrzut",
    "fidbek_przelacznik",
    "fidbek_okno_cmd",
    "fidbek_tikety_cmd",
    "fidbek_http_url",
    "fidbek_token_file",
    "korekto_file",
    "overlay_herdr_host",
];

/// Domyślny korzeń biblioteki wideo dla fidbeku (`fidbek_root`).
pub const DEFAULT_FIDBEK_ROOT: &str = "~/video/YouTube";

/// Pola edytowalne z GUI (z walidacją [`Config::validate`]).
pub const GUI_FIELDS: &[&str] = &[
    "speaches_url",
    "model",
    "llm_endpoint",
    "llm_model",
    "llm_api_key",
    "hotkey",
    "prewarm_enabled",
    "audio_device",
    "llm_system_prompt",
    "filler_words",
    "text_formatting",
    "replacements",
    "vocabulary",
    "hotkey_mode",
    "hotkey_backend",
    "hotkey_max_recording_secs",
    "hotkey_max_total_secs",
    "hotkey_debounce_ms",
    "recordings_keep",
    "recordings_max_mb",
    "pad_buttons_file",
    "paste_mode",
    "paste_shortcut",
    "language",
    "speaches_api_key",
    "feedback",
    "overlay",
    "pause_media",
    "duck_percent",
    "overlay_herdr_chrome",
    "overlay_grid_origin",
    "overlay_map_settle_ms",
    "engine",
    "local_model",
    "local_threads",
    "local_port",
    "local_idle_secs",
    "silence_peak",
    "lead_trim_ms",
];

/// Komunikat błędu przy próbie zmiany pola chronionego z GUI.
pub const PROTECTED_FIELD_MESSAGE: &str =
    "to pole wskazuje program albo plik czytany przez demona — zmień je ręcznie w ~/.config/diktilo/config.toml";

/// Problem ze ścieżką z configu (`None` = poprawna): bez znaków sterujących, bez składnika `..`,
/// bezwzględna (`/…`) albo `~/…`; `bare_name` dopuszcza samą nazwę bez `/` (szukaną w `PATH`).
/// Limity list przetwarzania tekstu (patrz `Config::text_list_errors`).
pub const MAX_FILLER_WORDS: usize = 1000;
pub const MAX_FILLER_WORD_CHARS: usize = 100;
pub const MAX_REPLACEMENTS: usize = 1000;
pub const MAX_REPLACEMENT_ORIGINAL_CHARS: usize = 500;
pub const MAX_REPLACEMENT_CHARS: usize = 2000;

/// Prefiksy ciągów urządzeń ALSA (część przed pierwszym `:`) dopuszczone w `audio_device`.
/// Każdy z nich przyjmuje tylko argumenty typu karta/urządzenie/format — żaden nie ma
/// argumentu pliku, gniazda ani podrzędnego PCM. Wtyczki `tee`, `file` (zapis do pliku albo
/// `|polecenie`), `shm`, `ladspa`, `plug`, `route`, `dmix`, `asym`, `multi`… są odrzucane.
pub const ALSA_DEVICE_PREFIXES: &[&str] = &[
    "hw",
    "plughw",
    "default",
    "sysdefault",
    "front",
    "rear",
    "center_lfe",
    "side",
    "surround40",
    "surround51",
    "surround71",
    "iec958",
    "dsnoop",
    "pulse",
    "pipewire",
    "usbstream",
];

/// Komunikat odrzucenia `audio_device` (walidacja configu i błąd w miejscu wykonania).
pub const AUDIO_DEVICE_MESSAGE: &str =
    "niedozwolona nazwa urządzenia audio — podaj nazwę węzła PipeWire/PulseAudio z \
     `pw-cli ls Node` (znaki A–Z a–z 0–9 . _ @ + -) albo urządzenie ALSA, np. \
     `hw:CARD=PCH,DEV=0`, `plughw:…`, `default`; wtyczki ALSA w rodzaju tee/file/shm są \
     zablokowane (zapisują pliki albo uruchamiają polecenia)";

/// Semantyczna lista dozwolonych dla `audio_device` (wartość trafia do `pw-record --target`,
/// `parec --device=` i `arecord -D`):
/// * bez `:` — nazwa węzła PipeWire/PulseAudio albo prosta nazwa PCM ALSA: tylko
///   `[A-Za-z0-9._@+-]`, 1–256 znaków, nie od `-`;
/// * z `:` — ciąg ALSA: prefiks przed pierwszym `:` z [`ALSA_DEVICE_PREFIXES`] (bez
///   rozróżniania wielkości liter, bez białych znaków), reszta tylko `[A-Za-z0-9._=,:@+-]`
///   (bez `|`, `/`, spacji, cudzysłowów, `$`, `` ` ``, `\`, `~`, `;`, `&`, `<`, `>`, nawiasów).
///
/// Używana w [`Config::exec_field_errors`] (blokada zapisu z GUI) i w
/// `audio::detect_capture_command_in` (przed uruchomieniem podprocesu, niezależnie od źródła).
pub fn is_safe_audio_device(dev: &str) -> bool {
    if dev.is_empty() || dev.len() > 256 || dev.starts_with('-') {
        return false;
    }
    match dev.split_once(':') {
        None => dev
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@+-".contains(&b)),
        Some((prefix, rest)) => {
            ALSA_DEVICE_PREFIXES
                .iter()
                .any(|p| p.eq_ignore_ascii_case(prefix))
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._=,:@+-".contains(&b))
        }
    }
}

/// `~/…` → ścieżka w katalogu domowym; reszta bez zmian (`path_problem` pilnuje formy).
fn expand_home_path(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

/// Adres HTTP(S) fidbeku: `https://…` albo `http://` wyłącznie do pętli zwrotnej; bez białych znaków,
/// bez danych logowania w adresie, do 512 znaków.
fn http_url_problem(u: &str) -> Option<&'static str> {
    if u.chars().count() > 512 || u.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Some("do 512 znaków, bez spacji i znaków sterujących");
    }
    let (https, rest) = match (u.strip_prefix("https://"), u.strip_prefix("http://")) {
        (Some(r), _) => (true, r),
        (None, Some(r)) => (false, r),
        _ => return Some("musi zaczynać się od https://"),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Some("brak hosta albo dane logowania w adresie");
    }
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    if !https && !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return Some("http:// tylko dla pętli zwrotnej (127.0.0.1, localhost); reszta przez https://");
    }
    None
}

fn path_problem(p: &str, bare_name: bool) -> Option<&'static str> {
    if p.trim().is_empty() {
        return Some("nie może być puste");
    }
    if p.chars().any(char::is_control) {
        return Some("bez znaków sterujących");
    }
    if p.split('/').any(|c| c == "..") {
        return Some("ścieżka bez „..”");
    }
    if p.starts_with('/') || (p.starts_with("~/") && p.len() > 2) {
        return None;
    }
    if bare_name && !p.contains('/') && !p.starts_with('-') && p != "~" && p != "." {
        return None;
    }
    Some(if bare_name {
        "nazwa programu (bez „/”, szukana w PATH) albo ścieżka bezwzględna /… lub ~/…"
    } else {
        "ścieżka bezwzględna /… lub ~/…"
    })
}

/// Tabela: pole klucza API → pole adresu, do którego ten klucz jest wysyłany.
/// KAŻDE pole `*_api_key` w [`Config`] musi tu mieć wpis (pilnuje test
/// `api_key_table_covers_all_key_fields`) — od niej zależy blokada przypinania klucza do
/// zmienionego adresu ([`Config::masked_key_rebinds`]) i kontrola http/ws.
pub const API_KEY_ENDPOINTS: &[(&str, &str)] = &[
    ("speaches_api_key", "speaches_url"),
    ("llm_api_key", "llm_endpoint"),
];

/// Pole adresu powiązane z polem klucza (wg [`API_KEY_ENDPOINTS`]).
pub fn endpoint_field(key_field: &str) -> Option<&'static str> {
    API_KEY_ENDPOINTS
        .iter()
        .find(|(k, _)| *k == key_field)
        .map(|(_, u)| *u)
}

/// Postać kanoniczna adresu do porównań: schemat i host małymi literami, port jawny
/// (domyślny dla schematu), użytkownik/hasło, ścieżka bez końcowego `/`, zapytanie.
/// Nieparsowalny adres → przycięty napis bez końcowego `/`.
fn normalize_endpoint(u: &str) -> String {
    let u = u.trim();
    match reqwest::Url::parse(u) {
        Ok(p) => format!(
            "{}://{}:{}@{}:{}{}?{}",
            p.scheme(),
            p.username(),
            p.password().unwrap_or(""),
            p.host_str().unwrap_or(""),
            p.port_or_known_default()
                .map(|n| n.to_string())
                .unwrap_or_default(),
            p.path().trim_end_matches('/'),
            p.query().unwrap_or(""),
        ),
        Err(_) => u.trim_end_matches('/').to_owned(),
    }
}

/// Czy dwa adresy wskazują ten sam punkt końcowy (zob. `normalize_endpoint`)?
pub fn same_endpoint(a: &str, b: &str) -> bool {
    normalize_endpoint(a) == normalize_endpoint(b)
}

/// Ręczny `Debug` bez sekretów: wypisuje maskowaną tabelę (zob. [`Config::masked_table`]).
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.masked_table() {
            Ok(t) => f.debug_map().entries(t.iter()).finish(),
            Err(_) => f.write_str("Config { <nie do wyświetlenia> }"),
        }
    }
}

/// Czy URL jest nieszyfrowany (`http`/`ws`) i wskazuje host spoza zaufanych zakresów
/// (pętla zwrotna, Tailscale CGNAT 100.64.0.0/10, `*.ts.net`)? Adresy bez schematu → `false`.
fn is_plaintext_untrusted(url: &str) -> bool {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "ws") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(h) = hostport.strip_prefix('[') {
        h.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    }
    .to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".ts.net") {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                !(v4.is_loopback()
                    || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1])))
            }
            std::net::IpAddr::V6(v6) => !v6.is_loopback(),
        };
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let c = Config::default();
        assert_eq!(c.speaches_url, "http://100.64.0.10:8000");
        assert_eq!(c.model, "Systran/faster-whisper-small");
        assert_eq!(c.hotkey, "F9");
        assert!(c.prewarm_enabled);
        assert!(c.llm_api_key.is_none() && c.audio_device.is_none());
    }

    #[test]
    fn vocabulary_defaults_and_toml() {
        let d = Config::default();
        assert!(d.vocabulary.is_empty() && d.vocabulary_file.is_none());
        assert!(
            d.vocabulary_terms().is_empty(),
            "bez pliku brak odczytów z dysku"
        );
        let c = Config::from_toml(
            "vocabulary = [\"Herdr\", \"KOReader\"]\nvocabulary_file = \"~/slownik.txt\"\n",
        )
        .unwrap();
        assert_eq!(c.vocabulary, ["Herdr", "KOReader"]);
        assert_eq!(c.vocabulary_file.as_deref(), Some("~/slownik.txt"));
    }

    #[test]
    fn vocabulary_terms_merge_file_without_duplicates() {
        let dir = std::env::temp_dir().join(format!("diktilo-cfgvocab-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("slownik.txt");
        std::fs::write(&f, "# stary słownik\nherdr\nSyncthing\n\nKOReader\n").unwrap();
        let c = Config {
            vocabulary: vec!["Herdr".into(), "KOPad".into()],
            vocabulary_file: Some(f.to_string_lossy().into_owned()),
            ..Config::default()
        };
        // config ma pierwszeństwo i kolejność; „herdr” z pliku to duplikat „Herdr”
        assert_eq!(
            c.vocabulary_terms(),
            ["Herdr", "KOPad", "Syncthing", "KOReader"]
        );
        // brakujący plik nie jest błędem
        let missing = Config {
            vocabulary_file: Some(dir.join("brak.txt").to_string_lossy().into_owned()),
            ..Config::default()
        };
        assert!(missing.vocabulary_terms().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn vocabulary_validation() {
        let errs = |c: Config| {
            c.validate()
                .into_iter()
                .map(|e| e.field)
                .collect::<Vec<_>>()
        };
        assert!(errs(Config::default()).is_empty());
        let ok = Config {
            vocabulary: vec!["Herdr".into()],
            ..Config::default()
        };
        assert!(errs(ok).is_empty());
        for bad in [
            "",
            "zły\ntermin",
            &"x".repeat(crate::vocabulary::MAX_VOCABULARY_TERM_CHARS + 1),
        ] {
            let c = Config {
                vocabulary: vec![bad.to_owned()],
                ..Config::default()
            };
            assert_eq!(errs(c), ["vocabulary"], "{bad:?}");
        }
        let too_many = Config {
            vocabulary: vec!["a".into(); crate::vocabulary::MAX_VOCABULARY + 1],
            ..Config::default()
        };
        assert_eq!(errs(too_many), ["vocabulary"]);
        for p in ["../etc/passwd", "slownik.txt", "~/a/../b"] {
            let c = Config {
                vocabulary_file: Some(p.into()),
                ..Config::default()
            };
            assert_eq!(errs(c), ["vocabulary_file"], "{p}");
        }
        let good = Config {
            vocabulary_file: Some("~/.config/diktilo/slownik.txt".into()),
            ..Config::default()
        };
        assert!(errs(good).is_empty());
    }

    #[test]
    fn partial_toml_uses_defaults() {
        let c = Config::from_toml("hotkey = \"F10\"\nprewarm_enabled = false\n").unwrap();
        assert_eq!(c.hotkey, "F10");
        assert!(!c.prewarm_enabled);
        assert_eq!(c.model, Config::default().model);
    }

    #[test]
    fn roundtrip() {
        let c = Config {
            llm_api_key: Some("k".into()),
            ..Config::default()
        };
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
    }

    #[test]
    fn enhance_fields_default_and_parse() {
        let d = Config::default();
        assert!(d.replacements.is_empty() && d.text_formatting && d.llm_system_prompt.is_none());
        assert!(d.filler_words.iter().any(|w| w == "um"));
        let c = Config::from_toml(
            "replacements = [[\"vps, wiele ps\", \"VPS\"], [\"diktilo\", \"Diktilo\"]]\n\
             filler_words = []\ntext_formatting = false\nllm_system_prompt = \"Popraw.\"\n",
        )
        .unwrap();
        assert_eq!(
            c.replacements,
            vec![
                ("vps, wiele ps".to_string(), "VPS".to_string()),
                ("diktilo".to_string(), "Diktilo".to_string())
            ]
        );
        assert!(c.filler_words.is_empty() && !c.text_formatting);
        assert_eq!(c.llm_system_prompt.as_deref(), Some("Popraw."));
        let r = Config {
            replacements: c.replacements.clone(),
            ..Config::default()
        };
        assert_eq!(Config::from_toml(&r.to_toml().unwrap()).unwrap(), r);
    }

    #[test]
    fn paste_fields_default_and_parse() {
        use crate::paste::{PasteMode, PasteShortcut};
        let d = Config::default();
        assert_eq!(d.paste_mode, PasteMode::Type);
        assert_eq!(d.paste_shortcut, PasteShortcut::CtrlV);
        let c = Config::from_toml("paste_mode = \"ctrl_v\"\npaste_shortcut = \"ctrl_shift_v\"\n")
            .unwrap();
        assert_eq!(c.paste_mode, PasteMode::CtrlV);
        assert_eq!(c.paste_shortcut, PasteShortcut::CtrlShiftV);
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
        assert!(Config::from_toml("paste_mode = \"nonsens\"").is_err());
    }

    #[test]
    fn gamescope_paste_and_feedback_fields() {
        use crate::app::notify::FeedbackMode;
        use crate::paste::PasteMode;
        assert_eq!(Config::default().feedback, FeedbackMode::Notify);
        let c =
            Config::from_toml("paste_mode = \"xdotool_gamescope\"\nfeedback = \"both\"\n").unwrap();
        assert_eq!(c.paste_mode, PasteMode::XdotoolGamescope);
        assert_eq!(c.feedback, FeedbackMode::Both);
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
        assert!(Config::from_toml("feedback = \"krzyk\"").is_err());
    }

    #[test]
    fn pad_fields() {
        use crate::hotkey::BackendPreference;
        let d = Config::default();
        assert_eq!(d.pad_buttons_file, None);
        let c = Config::from_toml("hotkey_backend = \"pad\"\npad_buttons_file = \"~/pad.json\"\n")
            .unwrap();
        assert_eq!(c.hotkey_backend, BackendPreference::Pad);
        assert_eq!(c.pad_buttons_file.as_deref(), Some("~/pad.json"));
    }

    #[test]
    fn local_engine_fields() {
        use crate::local_engine::Engine;
        let d = Config::default();
        assert_eq!(d.engine, Engine::Speaches);
        assert_eq!(
            d.local_server_path,
            "/home/linuxbrew/.linuxbrew/bin/whisper-server"
        );
        assert_eq!(d.local_port, 18080, "nie 8177 starej usługi Python");
        assert_eq!(
            (d.local_threads, d.local_idle_secs, d.silence_peak),
            (6, 300, 600)
        );
        let c = Config::from_toml(
            "engine = \"local\"\nlocal_model = \"/m/ggml-small.bin\"\nlocal_port = 9000\nsilence_peak = 0\n",
        )
        .unwrap();
        assert_eq!(c.engine, Engine::Local);
        assert_eq!(c.local_model, "/m/ggml-small.bin");
        assert_eq!(
            (c.local_port, c.silence_peak, c.local_threads),
            (9000, 0, 6)
        );
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
        assert!(Config::from_toml("engine = \"chmura\"").is_err());
    }

    #[test]
    fn hotkey_fields_default_and_parse() {
        use crate::hotkey::{BackendPreference, HotkeyMode};
        let d = Config::default();
        assert_eq!(d.hotkey_mode, HotkeyMode::PushToTalk);
        assert_eq!(d.hotkey_backend, BackendPreference::Auto);
        assert_eq!(
            (d.hotkey_max_recording_secs, d.hotkey_debounce_ms),
            (120, 30)
        );
        let c = Config::from_toml(
            "hotkey_mode = \"toggle\"\nhotkey_backend = \"evdev\"\n\
             hotkey_max_recording_secs = 30\nhotkey_debounce_ms = 0\n",
        )
        .unwrap();
        assert_eq!(c.hotkey_mode, HotkeyMode::Toggle);
        assert_eq!(c.hotkey_backend, BackendPreference::Evdev);
        assert_eq!((c.hotkey_max_recording_secs, c.hotkey_debounce_ms), (30, 0));
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
        assert!(Config::from_toml("hotkey_mode = \"hold\"\n").is_err());
    }

    /// B9: wydruk maskuje wszystkie `*_api_key`, puste zostają puste.
    #[test]
    fn masked_toml_hides_api_keys_generically() {
        let c = Config {
            llm_api_key: Some("sk-tajny".into()),
            ..Config::default()
        };
        let m = c.to_toml_masked().unwrap();
        assert!(!m.contains("sk-tajny"), "{m}");
        assert!(m.contains("llm_api_key = \"***\""), "{m}");
        assert!(m.contains("speaches_url"), "reszta configu zostaje: {m}");
        // Wynik nadal jest poprawnym TOML-em configu.
        assert!(Config::from_toml(&m).is_ok());
        // Puste/brak → bez maskowania.
        let c = Config {
            llm_api_key: Some(String::new()),
            ..Config::default()
        };
        assert!(c.to_toml_masked().unwrap().contains("llm_api_key = \"\""));
        assert!(!Config::default().to_toml_masked().unwrap().contains("***"));
    }

    /// B9: ostrzeżenie o uprawnieniach tylko gdy plik czytelny dla innych I jest klucz.
    #[test]
    fn warns_on_loose_permissions_only_with_api_key() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("diktilo-cfgperm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let with_key = Config {
            llm_api_key: Some("sk-x".into()),
            ..Config::default()
        };
        std::fs::write(&path, with_key.to_toml().unwrap()).unwrap();
        let set = |m| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
        set(0o644);
        let w = with_key
            .loose_permissions_warning(&path)
            .expect("ostrzeżenie");
        assert!(w.contains("chmod 600") && !w.contains("sk-x"), "{w}");
        set(0o640);
        assert!(with_key.loose_permissions_warning(&path).is_some());
        set(0o600);
        assert!(with_key.loose_permissions_warning(&path).is_none());
        set(0o644);
        assert!(Config::default().loose_permissions_warning(&path).is_none());
        // load_from nadal zwraca config (ostrzeżenie nie jest błędem).
        assert_eq!(Config::load_from(&path).unwrap(), with_key);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B9: `Debug` klienta LLM nie ujawnia klucza API.
    #[test]
    fn llm_client_debug_hides_api_key() {
        let c = Config {
            llm_endpoint: "http://127.0.0.1:1/v1".into(),
            llm_api_key: Some("sk-bardzo-tajny".into()),
            ..Config::default()
        };
        let client = crate::enhance::LlmClient::from_config(&c).unwrap().unwrap();
        let d = format!("{client:?}");
        assert!(!d.contains("sk-bardzo-tajny"), "{d}");
        assert!(d.contains("LlmClient"));
    }

    #[test]
    fn missing_file_gives_default() {
        let p = std::env::temp_dir().join("diktilo-nie-istnieje-xyz/config.toml");
        assert_eq!(Config::load_from(&p).unwrap(), Config::default());
    }

    #[test]
    fn env_overrides_path() {
        // jedyny test dotykający zmiennej środowiskowej
        std::env::set_var(CONFIG_ENV, "/tmp/diktilo-test.toml");
        assert_eq!(
            config_path().unwrap(),
            PathBuf::from("/tmp/diktilo-test.toml")
        );
        std::env::remove_var(CONFIG_ENV);
    }

    /// Review: `{:?}` na `Config` nie może ujawniać kluczy API (ręczny Debug).
    #[test]
    fn debug_does_not_leak_api_keys() {
        let c = Config {
            llm_api_key: Some("sk-tajny-llm".into()),
            speaches_api_key: Some("tajny-speaches".into()),
            ..Config::default()
        };
        let d = format!("{c:?} {c:#?}");
        assert!(
            !d.contains("sk-tajny-llm") && !d.contains("tajny-speaches"),
            "{d}"
        );
        assert!(d.contains("***"), "{d}");
        assert!(d.contains("speaches_url"), "{d}");
    }

    /// P1: każde pole `*_api_key` musi mieć wpis w `API_KEY_ENDPOINTS` (z istniejącym
    /// polem adresu) — dopisanie klucza bez wpisu wywraca ten test.
    #[test]
    fn api_key_table_covers_all_key_fields() {
        let v = serde_json::to_value(Config::default()).unwrap();
        let obj = v.as_object().unwrap();
        let keys: Vec<&String> = obj.keys().filter(|k| k.ends_with("_api_key")).collect();
        assert!(keys.len() >= 2, "{keys:?}");
        for k in keys {
            let url =
                endpoint_field(k).unwrap_or_else(|| panic!("{k} bez wpisu w API_KEY_ENDPOINTS"));
            assert!(obj.contains_key(url), "{k} → {url}: brak takiego pola");
        }
        for (k, u) in API_KEY_ENDPOINTS {
            assert!(obj.contains_key(*k) && obj.contains_key(*u), "{k}/{u}");
        }
    }

    /// F1 (TASK-57): każde pole `Config` jest sklasyfikowane — chronione (program, tylko z pliku)
    /// albo edytowalne z GUI; nowe pole bez klasyfikacji wywraca ten test.
    #[test]
    fn fidbek_http_fields_are_protected_and_validated() {
        for f in ["fidbek_http_url", "fidbek_token_file", "fidbek_tikety_cmd"] {
            assert!(PROTECTED_FIELDS.contains(&f), "{f} musi być chronione (adres, do którego idzie token)");
        }
        for ok in [
            "https://vps.example.ts.net/api/prosba",
            "https://host:8443/api/prosba",
            "http://127.0.0.1:9877/api/prosba",
            "http://localhost:9877/api/prosba",
        ] {
            assert_eq!(http_url_problem(ok), None, "{ok}");
        }
        for bad in [
            "http://vps.example.ts.net/api/prosba",
            "http://100.64.0.10:9877/api/prosba",
            "ftp://x/api",
            "https://",
            "https://user:haslo@host/api/prosba",
            "https://host/a b",
            "host/api/prosba",
            "https://host/\u{7}",
        ] {
            assert!(http_url_problem(bad).is_some(), "{bad}");
        }
        let mut cfg = Config::default();
        cfg.fidbek_http_url = Some("http://example.com/api/prosba".into());
        cfg.fidbek_token_file = Some("token".into());
        let errs = cfg.validate();
        assert!(errs.iter().any(|e| e.field == "fidbek_http_url"));
        assert!(errs.iter().any(|e| e.field == "fidbek_token_file"));
        cfg.fidbek_http_url = Some("https://h.ts.net/api/prosba".into());
        cfg.fidbek_token_file = Some("~/.config/diktilo/fidbek-token".into());
        assert!(cfg.validate().iter().all(|e| e.field != "fidbek_http_url" && e.field != "fidbek_token_file"));
        assert!(cfg.fidbek_token_path().unwrap().ends_with(".config/diktilo/fidbek-token"));
    }

    #[test]
    fn field_classes_cover_all_config_fields() {
        let v = serde_json::to_value(Config::default()).unwrap();
        let obj = v.as_object().unwrap();
        for k in obj.keys() {
            let p = PROTECTED_FIELDS.contains(&k.as_str());
            let g = GUI_FIELDS.contains(&k.as_str());
            assert!(
                p ^ g,
                "{k}: musi być dokładnie w PROTECTED_FIELDS albo GUI_FIELDS"
            );
        }
        for k in PROTECTED_FIELDS.iter().chain(GUI_FIELDS) {
            assert!(obj.contains_key(*k), "{k}: brak takiego pola w Config");
        }
        assert!(PROTECTED_FIELDS.contains(&"local_server_path"));
        // pola wskazujące program — chronione; nazwa z `_path` w configu = program
        for k in obj.keys().filter(|k| k.ends_with("_server_path")) {
            assert!(PROTECTED_FIELDS.contains(&k.as_str()), "{k}");
        }
    }

    #[test]
    fn protected_changes_only_on_difference() {
        let old = Config::default();
        assert!(old.protected_changes(&old).unwrap().is_empty());
        let new = Config {
            local_server_path: "/tmp/x".into(),
            engine: crate::local_engine::Engine::Local,
            ..Config::default()
        };
        let e = new.protected_changes(&old).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].field, "local_server_path");
        assert!(e[0].message.contains("config.toml"));
    }

    #[test]
    fn endpoint_normalization() {
        assert!(same_endpoint(
            "https://OpenRouter.ai/api/v1/",
            "https://openrouter.ai/api/v1"
        ));
        assert!(same_endpoint(
            "https://a.example:443/v1",
            "https://a.example/v1"
        ));
        assert!(same_endpoint(" http://h:8000 ", "http://h:8000/"));
        assert!(!same_endpoint(
            "http://a.example/v1",
            "https://a.example/v1"
        ));
        assert!(!same_endpoint(
            "https://a.example/v1",
            "https://a.example:8443/v1"
        ));
        assert!(!same_endpoint(
            "https://a.example/v1",
            "https://a.example/v2"
        ));
        assert!(!same_endpoint(
            "https://a.example/v1",
            "https://b.example/v1"
        ));
        assert!(!same_endpoint(
            "https://u@a.example/v1",
            "https://a.example/v1"
        ));
        assert!(same_endpoint("", ""));
        assert!(!same_endpoint("", "https://a.example"));
    }

    /// P1: `unmask_from` sam z siebie nie przenosi klucza na zmieniony adres.
    #[test]
    fn unmask_does_not_carry_key_to_changed_endpoint() {
        let old = Config {
            llm_endpoint: "https://openrouter.ai/api/v1".into(),
            llm_api_key: Some("sk-tajny".into()),
            ..Config::default()
        };
        let mut new = old.masked().unwrap();
        assert_eq!(
            new.unmask_from(&old).unwrap().llm_api_key.as_deref(),
            Some("sk-tajny")
        );
        new.llm_endpoint = "https://zly.example/v1".into();
        assert_eq!(new.masked_key_rebinds(&old).unwrap().len(), 1);
        let un = new.unmask_from(&old).unwrap();
        assert!(
            un.llm_api_key.as_deref().is_none_or(str::is_empty),
            "{un:?}"
        );
    }

    /// Review: ostrzeżenie o kluczu wysyłanym jawnym tekstem do niezaufanego hosta.
    #[test]
    fn plaintext_secret_warns_only_for_untrusted_hosts() {
        let mk = |url: &str, key: Option<&str>| Config {
            speaches_url: url.into(),
            speaches_api_key: key.map(Into::into),
            ..Config::default()
        };
        // domyślny adres w tailnecie, loopback, ts.net, https — bez ostrzeżeń
        for u in [
            "http://100.64.0.10:8000",
            "http://127.0.0.1:8000",
            "http://localhost:8000",
            "ws://[::1]:8000",
            "http://host.tail1234.ts.net:8000",
            "https://example.org/v1",
            "wss://example.org",
        ] {
            assert!(
                mk(u, Some("k")).plaintext_secret_warnings().is_empty(),
                "{u}"
            );
        }
        // publiczny host po http/ws z kluczem → ostrzeżenie
        for u in [
            "http://example.org:8000",
            "ws://203.0.113.5",
            "http://192.168.1.10:8000",
            "http://100.128.0.1",
        ] {
            assert_eq!(mk(u, Some("k")).plaintext_secret_warnings().len(), 1, "{u}");
        }
        // bez klucza (albo pusty) — nic do ostrzegania
        assert!(mk("http://example.org", None)
            .plaintext_secret_warnings()
            .is_empty());
        assert!(mk("http://example.org", Some(""))
            .plaintext_secret_warnings()
            .is_empty());
        // llm_endpoint też
        let c = Config {
            llm_endpoint: "http://api.example.org/v1".into(),
            llm_api_key: Some("sk".into()),
            ..Config::default()
        };
        assert_eq!(c.plaintext_secret_warnings().len(), 1);
    }

    #[test]
    fn audio_device_allowlist_is_semantic() {
        for ok in [
            "default",
            "pulse",
            "hw:0,0",
            "Hw:CARD=PCH,DEV=0",
            "plughw:CARD=PCH,DEV=0",
            "front:CARD=x",
            "usbstream:CARD=1",
            "alsa_input.pci-0000_04_00.5-platform-acp5x_mach.0.HiFi__Internal_Mic__source",
            "bluez_input.C8_24_78_7B_12_95.0",
        ] {
            assert!(is_safe_audio_device(ok), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "tee:null,/tmp/x,raw",
            "tee:null,|touch /tmp/x,raw",
            "file:/tmp/x,raw",
            "file:|cmd",
            "TEE:null,|x",
            " tee:null,|x",
            "hw :0",
            "plug:tee:a",
            "shm:a,b",
            "ladspa:a",
            "dmix:a",
            "hw:0,0\n",
            "a|b",
            "hw:CARD=X;rm",
            "$(touch /tmp/x)",
            "`id`",
            "../../etc",
            "hw:a/b",
            "hw:a b",
            "hw:~",
        ] {
            assert!(!is_safe_audio_device(bad), "{bad:?}");
        }
        assert!(!is_safe_audio_device(&"a".repeat(257)));
        // każdy dopuszczony prefiks to zwykła nazwa (bez separatorów)
        for p in ALSA_DEVICE_PREFIXES {
            assert!(is_safe_audio_device(&format!("{p}:CARD=0,DEV=0")), "{p}");
        }
        for p in [
            "tee", "file", "shm", "ladspa", "plug", "route", "dmix", "asym", "multi",
        ] {
            assert!(!is_safe_audio_device(&format!("{p}:x")), "{p}");
        }
    }

    #[test]
    fn text_lists_are_bounded() {
        let errs = |c: Config| {
            c.validate()
                .into_iter()
                .map(|e| e.field)
                .collect::<Vec<_>>()
        };
        assert!(errs(Config::default()).is_empty());
        let c = Config {
            filler_words: vec!["um".into(); MAX_FILLER_WORDS + 1],
            ..Config::default()
        };
        assert_eq!(errs(c), ["filler_words"]);
        let c = Config {
            filler_words: vec!["x".repeat(MAX_FILLER_WORD_CHARS + 1)],
            ..Config::default()
        };
        assert_eq!(errs(c), ["filler_words"]);
        let c = Config {
            replacements: vec![("a".into(), "b".into()); MAX_REPLACEMENTS + 1],
            ..Config::default()
        };
        assert_eq!(errs(c), ["replacements"]);
        let c = Config {
            replacements: vec![("a".into(), "b".repeat(MAX_REPLACEMENT_CHARS + 1))],
            ..Config::default()
        };
        assert_eq!(errs(c), ["replacements"]);
        let c = Config {
            replacements: vec![("a".repeat(MAX_REPLACEMENT_ORIGINAL_CHARS + 1), "b".into())],
            ..Config::default()
        };
        assert_eq!(errs(c), ["replacements"]);
    }
    #[test]
    fn lead_trim_and_korekto_file_are_validated() {
        let ok = Config::default();
        assert_eq!(ok.lead_trim_ms, DEFAULT_LEAD_TRIM_MS);
        assert!(ok.korekto_path().is_none());
        let c = Config {
            lead_trim_ms: MAX_LEAD_TRIM_MS + 1,
            ..Config::default()
        };
        assert!(c.validate().iter().any(|f| f.field == "lead_trim_ms"));
        let c = Config {
            korekto_file: Some("../etc/passwd".into()),
            ..Config::default()
        };
        assert!(c.validate().iter().any(|f| f.field == "korekto_file"));
        let c = Config {
            korekto_file: Some("~/.config/diktilo/korekto.json".into()),
            ..Config::default()
        };
        assert!(c.validate().is_empty());
        assert!(c.korekto_path().unwrap().ends_with(".config/diktilo/korekto.json"));
    }
}
