//! Pauza odtwarzaczy i wyciszanie gier na czas dyktowania (`pause_media = true`).
//!
//! Przy starcie nagrania ([`Media::engage`]):
//! 1. każdy odtwarzacz MPRIS (`org.mpris.MediaPlayer2.*` na magistrali sesji, np. mpv,
//!    przeglądarka) ze stanem `Playing` dostaje `Pause` — po dyktowaniu `Play` dostają tylko
//!    te, które zatrzymaliśmy sami;
//! 2. pozostałe strumienie odtwarzania PipeWire/Pulse (gry, filmy bez MPRIS) są wyciszane
//!    (`duck_percent = 0`) albo ściszane do `duck_percent` %; po dyktowaniu wraca poprzednia
//!    głośność. Własne dźwięki Diktilo (`pw-play`, `paplay`, `aplay`) zostają nietknięte.
//!
//! Zmiany idą przez `busctl` i `pactl` (podprocesy, jak reszta klienta). Stan „co zmieniliśmy”
//! jest zapisywany w katalogu stanu, więc po padnięciu demona w trakcie nagrania
//! ([`restore_leftover`]) następny start przywraca dźwięk, zamiast zostawić grę wyciszoną.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::focus::{CommandRunner, SystemRunner};

const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// Pełna głośność strumienia w jednostkach PulseAudio.
const FULL_VOLUME: u64 = 65536;
/// Własne odtwarzacze dźwięków Diktilo (patrz `app/beep.rs`) — nie wyciszamy ich.
const OWN_PLAYERS: [&str; 4] = ["pw-play", "paplay", "aplay", "pw-cat"];
const STATE_FILE: &str = "media.json";

/// Strumień odtwarzania, który ściszyliśmy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stream {
    pub index: u32,
    /// `application.process.binary` albo `application.name` — chroni przed przywróceniem
    /// cudzego strumienia, gdy numer po restarcie PipeWire wskazuje już coś innego.
    pub who: String,
    /// Głośność sprzed ściszenia (jednostki PulseAudio, pierwszy kanał).
    pub volume: u64,
    pub muted: bool,
    /// `true`, gdy wyciszyliśmy flagą mute (nie ruszaliśmy głośności).
    pub by_mute: bool,
}

/// Co zmieniliśmy na czas nagrania.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub players: Vec<String>,
    pub streams: Vec<Stream>,
}

impl Saved {
    fn is_empty(&self) -> bool {
        self.players.is_empty() && self.streams.is_empty()
    }
}

/// Sterownik pauzy/wyciszania. Jedno `engage` na nagranie, potem `release`.
pub struct Media<'a> {
    runner: &'a dyn CommandRunner,
    duck_percent: u8,
    state_file: Option<PathBuf>,
    saved: Saved,
    engaged: bool,
}

impl<'a> Media<'a> {
    pub fn new(runner: &'a dyn CommandRunner, duck_percent: u8, state_file: Option<PathBuf>) -> Self {
        Self { runner, duck_percent: duck_percent.min(100), state_file, saved: Saved::default(), engaged: false }
    }

    /// Zatrzymuje odtwarzacze i wycisza strumienie. Powtórne wywołanie bez `release` nic nie robi.
    pub fn engage(&mut self) {
        if self.engaged {
            return;
        }
        self.engaged = true;
        self.saved = Saved::default();

        let names = self
            .runner
            .run("busctl", &["--user", "list", "--no-legend"], None)
            .map(|o| parse_players(&o))
            .unwrap_or_default();
        for name in names {
            let status = self.runner.run(
                "busctl",
                &["--user", "get-property", &name, MPRIS_PATH, MPRIS_PLAYER, "PlaybackStatus"],
                None,
            );
            if status.as_deref().is_some_and(is_playing)
                && self.runner.run("busctl", &["--user", "call", &name, MPRIS_PATH, MPRIS_PLAYER, "Pause"], None).is_some()
            {
                self.saved.players.push(name);
            }
        }

        if let Some(json) = self.runner.run("pactl", &["-f", "json", "list", "sink-inputs"], None) {
            for s in parse_streams(&json).into_iter().filter(|s| !s.corked && !is_own(&s.who)) {
                let idx = s.index.to_string();
                let raw = FULL_VOLUME * u64::from(self.duck_percent) / 100;
                let by_mute = self.duck_percent == 0;
                let ok = if by_mute {
                    self.runner.run("pactl", &["set-sink-input-mute", &idx, "1"], None).is_some()
                } else if raw < s.volume {
                    self.runner.run("pactl", &["set-sink-input-volume", &idx, &raw.to_string()], None).is_some()
                } else {
                    false // i tak cichszy, niż prosimy
                };
                if ok {
                    self.saved.streams.push(Stream { index: s.index, who: s.who, volume: s.volume, muted: s.muted, by_mute });
                }
            }
        }
        self.persist();
    }

    /// Przywraca głośność strumieni, potem wznawia odtwarzacze zatrzymane przez [`engage`](Self::engage).
    pub fn release(&mut self) {
        if !self.engaged {
            return;
        }
        self.engaged = false;
        let saved = std::mem::take(&mut self.saved);
        apply_restore(self.runner, &saved);
        self.clear_persisted();
    }

    fn persist(&self) {
        let Some(path) = &self.state_file else { return };
        if self.saved.is_empty() {
            return;
        }
        if let (Some(dir), Ok(json)) = (path.parent(), serde_json::to_vec(&self.saved)) {
            if crate::paths::ensure_private_dir(dir).is_ok() {
                if let Err(e) = crate::paths::write_atomic_private(path, &json) {
                    tracing::warn!("media: nie zapisano stanu {}: {e}", path.display());
                }
            }
        }
    }

    fn clear_persisted(&self) {
        if let Some(path) = &self.state_file {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for Media<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

fn apply_restore(runner: &dyn CommandRunner, saved: &Saved) {
    // najpierw głośność — odtwarzacz wznowiony chwilę potem nie wystartuje wyciszony
    let current = runner
        .run("pactl", &["-f", "json", "list", "sink-inputs"], None)
        .map(|j| parse_streams(&j))
        .unwrap_or_default();
    for s in &saved.streams {
        // numer mógł zostać przydzielony komuś innemu (restart PipeWire) — sprawdź, kto to
        if !current.iter().any(|c| c.index == s.index && c.who == s.who) {
            continue;
        }
        let idx = s.index.to_string();
        if s.by_mute {
            if !s.muted {
                runner.run("pactl", &["set-sink-input-mute", &idx, "0"], None);
            }
        } else {
            runner.run("pactl", &["set-sink-input-volume", &idx, &s.volume.to_string()], None);
        }
    }
    for name in &saved.players {
        runner.run("busctl", &["--user", "call", name, MPRIS_PATH, MPRIS_PLAYER, "Play"], None);
    }
}

/// Plik stanu w katalogu stanu GUI (`~/.local/state/diktilo-gui/media.json`).
pub fn state_file() -> Option<PathBuf> {
    crate::paths::state_dir().map(|d| d.join(STATE_FILE))
}

/// Po padnięciu demona w trakcie nagrania: przywraca to, co zostało zapisane w `path`.
pub fn restore_leftover(runner: &dyn CommandRunner, path: &Path) {
    let Ok(raw) = std::fs::read(path) else { return };
    let _ = std::fs::remove_file(path);
    match serde_json::from_slice::<Saved>(&raw) {
        Ok(saved) => {
            tracing::info!(
                "media: przywracam dźwięk po przerwanym nagraniu ({} odtwarzaczy, {} strumieni)",
                saved.players.len(),
                saved.streams.len()
            );
            apply_restore(runner, &saved);
        }
        Err(e) => tracing::warn!("media: nieczytelny stan {}: {e}", path.display()),
    }
}

/// Wątek reagujący na zdarzenia demona: start nagrania → [`Media::engage`], koniec nagrania
/// (rozpoznawanie, gotowe, anulowanie, błąd) i zamknięcie kanału → [`Media::release`].
pub fn spawn(mut rx: tokio::sync::broadcast::Receiver<crate::api::Event>, duck_percent: u8) {
    use crate::api::{Event, RecordingState};
    use tokio::sync::broadcast::error::RecvError;
    let _ = std::thread::Builder::new().name("diktilo-media".into()).spawn(move || {
        let runner = SystemRunner;
        if let Some(path) = state_file() {
            restore_leftover(&runner, &path);
        }
        let mut media = Media::new(&runner, duck_percent, state_file());
        loop {
            match rx.blocking_recv() {
                Ok(Event::State { state: RecordingState::Recording }) => media.engage(),
                Ok(Event::State { .. }) | Ok(Event::Result { .. }) | Ok(Event::Error { .. }) => media.release(),
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// Nazwy odtwarzaczy MPRIS z `busctl --user list --no-legend` (pierwsza kolumna).
pub fn parse_players(list: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in list.lines().filter_map(|l| l.split_whitespace().next()) {
        if name.starts_with(MPRIS_PREFIX) && !name.contains(['\'', '"', '\\']) && !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
    }
    out
}

/// `s "Playing"` z `busctl get-property … PlaybackStatus`.
pub fn is_playing(out: &str) -> bool {
    out.contains("\"Playing\"")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkInput {
    pub index: u32,
    pub who: String,
    pub volume: u64,
    pub muted: bool,
    pub corked: bool,
}

/// Strumienie z `pactl -f json list sink-inputs`.
pub fn parse_streams(json: &str) -> Vec<SinkInput> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|s| {
            let index = u32::try_from(s.get("index")?.as_u64()?).ok()?;
            let props = s.get("properties");
            let prop = |k: &str| props.and_then(|p| p.get(k)).and_then(|v| v.as_str());
            let who = prop("application.process.binary").or(prop("application.name")).unwrap_or("?").to_owned();
            let volume = s
                .get("volume")?
                .as_object()?
                .values()
                .filter_map(|c| c.get("value")?.as_u64())
                .max()
                .unwrap_or(FULL_VOLUME);
            Some(SinkInput {
                index,
                who,
                volume,
                muted: s.get("mute").and_then(|m| m.as_bool()).unwrap_or(false),
                corked: s.get("corked").and_then(|m| m.as_bool()).unwrap_or(false),
            })
        })
        .collect()
}

fn is_own(who: &str) -> bool {
    OWN_PLAYERS.contains(&who)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const LIST: &str = "org.mpris.MediaPlayer2.mpv                 1234 mpv  user :1.5 user@1000.service -  -\n\
org.mpris.MediaPlayer2.mpv.instance-KaFNhexz 1234 mpv  user :1.5 user@1000.service -  -\n\
org.freedesktop.Notifications              999  kded user :1.2 -  -  -\n";

    fn streams_json(game_muted: bool, game_corked: bool) -> String {
        format!(
            r#"[
{{"index":21976,"corked":false,"mute":false,"volume":{{"front-left":{{"value":65536}},"front-right":{{"value":65536}}}},"properties":{{"application.name":"mpv","application.process.binary":"mpv"}}}},
{{"index":30001,"corked":{game_corked},"mute":{game_muted},"volume":{{"mono":{{"value":52000}}}},"properties":{{"application.name":"Hades","application.process.binary":"hades.exe"}}}},
{{"index":30002,"corked":false,"mute":false,"volume":{{"mono":{{"value":65536}}}},"properties":{{"application.name":"pw-play","application.process.binary":"pw-play"}}}}
]"#
        )
    }

    /// Fałszywy system: zapisuje polecenia i odpowiada z tabeli.
    struct Fake {
        log: RefCell<Vec<String>>,
        mpv_playing: bool,
        streams: String,
    }
    impl CommandRunner for Fake {
        fn run(&self, program: &str, args: &[&str], _d: Option<&str>) -> Option<String> {
            let line = format!("{program} {}", args.join(" "));
            self.log.borrow_mut().push(line.clone());
            if line.starts_with("busctl --user list") {
                Some(LIST.into())
            } else if line.contains("get-property") {
                Some(if self.mpv_playing { "s \"Playing\"\n" } else { "s \"Paused\"\n" }.into())
            } else if line.starts_with("pactl -f json") {
                Some(self.streams.clone())
            } else {
                Some(String::new())
            }
        }
    }

    fn fake(mpv_playing: bool) -> Fake {
        Fake { log: RefCell::default(), mpv_playing, streams: streams_json(false, false) }
    }

    fn calls(f: &Fake, needle: &str) -> Vec<String> {
        f.log.borrow().iter().filter(|l| l.contains(needle)).cloned().collect()
    }

    /// Wywołania metody MPRIS (`… Player Pause` / `… Player Play`), bez odczytu `PlaybackStatus`.
    fn mpris(f: &Fake, method: &str) -> usize {
        let tail = format!("Player {method}");
        f.log.borrow().iter().filter(|l| l.ends_with(&tail)).count()
    }

    #[test]
    fn players_and_streams_are_parsed() {
        assert_eq!(parse_players(LIST), vec!["org.mpris.MediaPlayer2.mpv", "org.mpris.MediaPlayer2.mpv.instance-KaFNhexz"]);
        assert!(is_playing("s \"Playing\"") && !is_playing("s \"Paused\""));
        let s = parse_streams(&streams_json(true, false));
        assert_eq!(s.len(), 3);
        assert_eq!((s[1].index, s[1].who.as_str(), s[1].volume, s[1].muted), (30001, "hades.exe", 52000, true));
        assert!(parse_streams("nie json").is_empty());
    }

    #[test]
    fn playing_player_is_paused_and_resumed_game_is_muted_and_restored() {
        let f = fake(true);
        let mut m = Media::new(&f, 0, None);
        m.engage();
        assert_eq!(mpris(&f, "Pause"), 2, "oba nazwy MPRIS tego samego mpv");
        let muted = calls(&f, "set-sink-input-mute");
        assert!(muted.contains(&"pactl set-sink-input-mute 30001 1".to_string()));
        assert!(!muted.iter().any(|l| l.contains("30002")), "własny pw-play zostaje");
        m.release();
        assert!(calls(&f, "set-sink-input-mute 30001 0").len() == 1);
        assert_eq!(mpris(&f, "Play"), 2);
        let log = f.log.borrow();
        let unmute = log.iter().position(|l| l.contains("mute 30001 0")).unwrap();
        let play = log.iter().position(|l| l.ends_with("Player Play")).unwrap();
        assert!(unmute < play, "głośność wraca przed wznowieniem odtwarzacza");
    }

    #[test]
    fn paused_player_is_left_alone_and_not_resumed() {
        let f = fake(false);
        let mut m = Media::new(&f, 0, None);
        m.engage();
        m.release();
        assert_eq!(mpris(&f, "Pause"), 0);
        assert_eq!(mpris(&f, "Play"), 0, "nie wznawiamy tego, czego nie zatrzymaliśmy");
    }

    #[test]
    fn corked_and_already_muted_streams_are_not_touched_twice() {
        let f = Fake { log: RefCell::default(), mpv_playing: false, streams: streams_json(true, true) };
        let mut m = Media::new(&f, 0, None);
        m.engage();
        assert!(!calls(&f, "mute 30001").iter().any(|l| l.ends_with(" 1")), "zatrzymany strumień pomijamy");
        m.release();
        assert!(calls(&f, "mute 30001").is_empty());
    }

    #[test]
    fn duck_percent_lowers_volume_instead_of_muting_and_restores_it() {
        let f = fake(false);
        let mut m = Media::new(&f, 20, None);
        m.engage();
        let set = calls(&f, "set-sink-input-volume 30001");
        assert_eq!(set, vec![format!("pactl set-sink-input-volume 30001 {}", 65536 * 20 / 100)]);
        m.release();
        assert!(calls(&f, "set-sink-input-volume 30001 52000").len() == 1, "wraca oryginalna głośność");
        assert!(calls(&f, "set-sink-input-mute").is_empty());
    }

    #[test]
    fn engage_twice_does_nothing_and_drop_releases() {
        let f = fake(true);
        {
            let mut m = Media::new(&f, 0, None);
            m.engage();
            let n = f.log.borrow().len();
            m.engage();
            assert_eq!(f.log.borrow().len(), n);
        }
        assert_eq!(mpris(&f, "Play"), 2, "Drop przywraca dźwięk");
    }

    #[test]
    fn leftover_state_is_restored_only_for_the_same_stream() {
        let dir = std::env::temp_dir().join(format!("diktilo-media-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("media.json");
        let saved = Saved {
            players: vec!["org.mpris.MediaPlayer2.mpv".into()],
            streams: vec![
                Stream { index: 30001, who: "hades.exe".into(), volume: 52000, muted: false, by_mute: true },
                Stream { index: 21976, who: "cokolwiek-innego".into(), volume: 1, muted: false, by_mute: true },
            ],
        };
        std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        let f = fake(false);
        restore_leftover(&f, &path);
        assert!(!path.exists());
        assert_eq!(calls(&f, "set-sink-input-mute 30001 0").len(), 1);
        assert!(calls(&f, "21976").is_empty(), "inny proces pod tym numerem: nie ruszamy");
        assert_eq!(mpris(&f, "Play"), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn engage_persists_state_and_release_removes_it() {
        let dir = std::env::temp_dir().join(format!("diktilo-media-p-{}", std::process::id()));
        let path = dir.join("media.json");
        let f = fake(true);
        let mut m = Media::new(&f, 0, Some(path.clone()));
        m.engage();
        let saved: Saved = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.streams.len(), 2, "mpv i gra; własny pw-play pominięty");
        assert_eq!(saved.players.len(), 2);
        m.release();
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
