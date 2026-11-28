//! Okno jako interfejs usługi `diktilo` (TASK-65.1) i stosowanie zmian ustawień w usłudze
//! (TASK-65.4).
//!
//! **Tryb tylko-interfejs** (`DIKTILO_INTERFACE_ONLY=1`, [`interface_only_from_env`]): okno nie
//! startuje demona i nie bierze `daemon.lock` — dyktuje usługa systemd `diktilo.service`
//! (`diktilo run`). Okno trafia w ten tryb także bez flagi, gdy blokada demona jest zajęta
//! (desktop z działającym `diktilo run`) — wtedy pokazuje stan tamtego demona zamiast „Gotowy”.
//!
//! * **Stan usługi** ([`ServicePaths::snapshot`]): `daemon.lock` sprawdzany BEZ brania blokady
//!   ([`probe_lock`]: wpis `FLOCK` w `/proc/locks` po inode pliku, zapasowo pid z pliku żywy
//!   i nazwany `diktilo*`) + most `stato.json` z `app_bridge_dir` (stan nagrania, podgląd, wynik).
//!   Odpytywanie co [`POLL`]; [`StatoFollower`] zamienia zmiany `stato.json` w zwykłe `Event`
//!   rdzenia (`state`/`live_text`/`result`/`error`), a [`ServiceStatus`] idzie zdarzeniem `service`.
//! * **Uruchom usługę**: [`ServiceManager`] — w powłoce [`SystemdUser`]: D-Bus menedżera systemd
//!   użytkownika (`org.freedesktop.systemd1.Manager.StartUnit`/`RestartUnit`), nazwa jednostki na
//!   sztywno ([`SERVICE_UNIT`]), bez powłoki. Z wnętrza distroboksa działa, bo magistrala sesji
//!   (`/run/user/<uid>/bus`) jest wspólna.
//! * **Nagrywaj**: polecenia `start wpisz` / `stop` / `cancel` do FIFO `ctl` mostu ([`send_ctl`];
//!   otwarcie `O_NONBLOCK`, tylko gdy to FIFO — bez czytelnika = `NotRunning`, okno nie wisi).
//! * **Zmiany ustawień** ([`ApplyMachine`], TASK-65.4): po zapisie configu/trybów okno (tylko
//!   w trybie wymuszonym flagą — to usługa systemd) restartuje `diktilo.service`, gdy usługa jest
//!   bezczynna; w trakcie nagrania czeka na jego koniec. Restart odtwarza fidbek, nakładkę i most,
//!   które `run_daemon` tworzy raz przy starcie.

use std::future::Future;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use diktilo_core::api::{Event, RecordingState};
use diktilo_core::error::CommandError;
use diktilo_core::history::HistorySource;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::events::GuiEvent;
use crate::GuiCore;

/// Zmienna środowiskowa trybu tylko-interfejs (`1`/`true`/`yes`/`tak`).
pub const INTERFACE_ONLY_ENV: &str = "DIKTILO_INTERFACE_ONLY";
/// Jedyna jednostka, którą okno uruchamia/restartuje (nigdy nazwa z WebView).
pub const SERVICE_UNIT: &str = "diktilo.service";
/// Tryb zadania systemd dla `StartUnit`/`RestartUnit`.
pub const JOB_MODE: &str = "replace";
pub const SYSTEMD_DEST: &str = "org.freedesktop.systemd1";
pub const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
pub const SYSTEMD_IFACE: &str = "org.freedesktop.systemd1.Manager";
/// Co ile odczytywać stan usługi (≤ 1 s wg TASK-65.1).
pub const POLL: Duration = Duration::from_millis(500);
/// Ile musi minąć od ostatniego zapisu i od wejścia usługi w bezczynność przed restartem
/// (Ustawienia zapisują pole po polu — jeden restart na serię zmian).
pub const QUIET: Duration = Duration::from_millis(1_500);
/// Ile czekać, aż usługa wróci po restarcie.
pub const RESTART_TIMEOUT: Duration = Duration::from_secs(20);
/// Ile czekać, aż uruchomiona usługa weźmie blokadę.
pub const START_TIMEOUT: Duration = Duration::from_secs(15);
/// Jak długo pokazywać „zastosowano”.
pub const APPLIED_HOLD: Duration = Duration::from_secs(8);
const MAX_STATO_BYTES: u64 = 256 * 1024;

/// Tryb tylko-interfejs z podanego odczytu zmiennych (testowalne bez env).
pub fn interface_only_from<F: Fn(&str) -> Option<String>>(get: F) -> bool {
    matches!(
        get(INTERFACE_ONLY_ENV)
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "tak")
    )
}

/// Tryb tylko-interfejs ze środowiska procesu.
pub fn interface_only_from_env() -> bool {
    interface_only_from(|k| std::env::var(k).ok())
}

// ---------------------------------------------------------------------------------------------
// Menedżer usługi (systemd przez D-Bus)

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Uruchamianie/restart usługi — w powłoce [`SystemdUser`], w testach atrapa.
pub trait ServiceManager: Send + Sync {
    fn start(&self) -> BoxFut<'_, Result<(), String>>;
    fn restart(&self) -> BoxFut<'_, Result<(), String>>;
}

/// Akcja na jednostce [`SERVICE_UNIT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitAction {
    Start,
    Restart,
}

impl UnitAction {
    /// Metoda `org.freedesktop.systemd1.Manager`.
    pub fn method(self) -> &'static str {
        match self {
            Self::Start => "StartUnit",
            Self::Restart => "RestartUnit",
        }
    }

    /// Argumenty metody: (jednostka, tryb zadania) — jednostka zawsze [`SERVICE_UNIT`].
    pub fn args(self) -> (&'static str, &'static str) {
        (SERVICE_UNIT, JOB_MODE)
    }
}

/// Menedżer systemd użytkownika na magistrali sesji.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemdUser;

async fn systemd_call(action: UnitAction) -> Result<(), String> {
    use zbus::proxy::CacheProperties;
    use zbus::zvariant::OwnedObjectPath;
    let conn = zbus::Connection::session()
        .await
        .map_err(|e| format!("magistrala sesji D-Bus niedostępna: {e}"))?;
    let proxy = zbus::proxy::Builder::<zbus::Proxy>::new(&conn)
        .destination(SYSTEMD_DEST)
        .and_then(|b| b.path(SYSTEMD_PATH))
        .and_then(|b| b.interface(SYSTEMD_IFACE))
        .map_err(|e| format!("systemd: {e}"))?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| format!("systemd: {e}"))?;
    let _job: OwnedObjectPath = proxy
        .call(action.method(), &action.args())
        .await
        .map_err(|e| format!("systemd {} {SERVICE_UNIT}: {e}", action.method()))?;
    tracing::info!(
        method = action.method(),
        unit = SERVICE_UNIT,
        "okno: zlecono systemd"
    );
    Ok(())
}

impl ServiceManager for SystemdUser {
    fn start(&self) -> BoxFut<'_, Result<(), String>> {
        Box::pin(systemd_call(UnitAction::Start))
    }
    fn restart(&self) -> BoxFut<'_, Result<(), String>> {
        Box::pin(systemd_call(UnitAction::Restart))
    }
}

// ---------------------------------------------------------------------------------------------
// Sonda blokady i most

/// Wynik sprawdzenia `daemon.lock` (bez brania blokady).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockProbe {
    Free,
    Held { pid: Option<u32> },
}

fn dev_major(dev: u64) -> u64 {
    ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff)
}

fn dev_minor(dev: u64) -> u64 {
    (dev & 0xff) | ((dev >> 12) & !0xff)
}

/// Pid właściciela blokady `flock` na pliku (`dev`, `ino`) wg treści `/proc/locks`
/// (`1: FLOCK  ADVISORY  WRITE 1234 08:02:131 0 EOF`; czekający `->` pomijani). Urządzenie
/// może się nie zgadzać (btrfs, kontener) — wtedy wystarczy pid z pliku blokady.
pub fn flock_holder(text: &str, dev: u64, ino: u64, file_pid: Option<u32>) -> Option<u32> {
    for line in text.lines() {
        if line.contains("->") {
            continue;
        }
        let f: Vec<&str> = line.split_whitespace().collect();
        let Some(i) = f.iter().position(|t| *t == "FLOCK") else {
            continue;
        };
        let (Some(pid), Some(id)) = (f.get(i + 3), f.get(i + 4)) else {
            continue;
        };
        let mut parts = id.split(':');
        let (Some(maj), Some(min), Some(inode)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if inode.parse::<u64>().ok() != Some(ino) {
            continue;
        }
        let pid = pid.parse::<u32>().ok();
        let same_dev = u64::from_str_radix(maj, 16).ok() == Some(dev_major(dev))
            && u64::from_str_radix(min, 16).ok() == Some(dev_minor(dev));
        if same_dev || (pid.is_some() && pid == file_pid) {
            return Some(pid.unwrap_or(0));
        }
    }
    None
}

fn proc_is_diktilo(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|c| c.trim().starts_with("diktilo"))
        .unwrap_or(false)
}

/// Czy ktoś trzyma `daemon.lock` — bez `flock` (okno nigdy nie bierze blokady usługi).
pub fn probe_lock(path: &Path) -> LockProbe {
    let locks = std::fs::read_to_string("/proc/locks").ok();
    probe_lock_with(path, locks.as_deref(), proc_is_diktilo)
}

/// [`probe_lock`] z jawnym `/proc/locks` i sprawdzeniem procesu (testy).
pub fn probe_lock_with(
    path: &Path,
    proc_locks: Option<&str>,
    alive_diktilo: impl Fn(u32) -> bool,
) -> LockProbe {
    let Ok(meta) = std::fs::metadata(path) else {
        return LockProbe::Free;
    };
    let file_pid: Option<u32> = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok());
    if let Some(text) = proc_locks {
        if let Some(pid) = flock_holder(text, meta.dev(), meta.ino(), file_pid) {
            return LockProbe::Held {
                pid: Some(pid).filter(|p| *p > 0).or(file_pid),
            };
        }
    }
    // zapasowo (np. /proc/locks bez wpisów z innej przestrzeni pid): pid z pliku żyje i to diktilo
    match file_pid {
        Some(p) if p != std::process::id() && alive_diktilo(p) => LockProbe::Held { pid: Some(p) },
        _ => LockProbe::Free,
    }
}

/// Odczyt `stato.json` mostu (pola jak [`diktilo_core::stato::Stato`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct StatoView {
    pub stan: String,
    pub id: u64,
    pub cel: String,
    pub sekundy: u64,
    pub podglad: String,
    pub tekst: String,
    pub blad: String,
}

impl StatoView {
    /// Nagrywa albo rozpoznaje — restart przerwałby dyktowanie. Nieznany stan też (ostrożnie).
    pub fn busy(&self) -> bool {
        !matches!(self.stan.as_str(), "bezczynny" | "gotowe" | "blad")
    }

    pub fn state(&self) -> RecordingState {
        match self.stan.as_str() {
            "nagrywam" => RecordingState::Recording,
            "rozpoznaje" => RecordingState::Processing,
            "gotowe" => RecordingState::Done,
            "blad" => RecordingState::Error,
            _ => RecordingState::Idle,
        }
    }
}

/// `stato.json` z katalogu mostu (zwykły plik ≤ 256 KiB; brak/niepoprawny = `None`).
pub fn read_stato(dir: &Path) -> Option<StatoView> {
    let path = dir.join(diktilo_core::stato::STATO_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_STATO_BYTES {
        return None;
    }
    let mut s = String::new();
    std::fs::File::open(&path)
        .ok()?
        .take(MAX_STATO_BYTES)
        .read_to_string(&mut s)
        .ok()?;
    serde_json::from_str(&s).ok()
}

/// Czy `<dir>/ctl` jest kolejką FIFO.
pub fn ctl_available(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join(diktilo_core::stato::CTL_FILE))
        .map(|m| m.file_type().is_fifo())
        .unwrap_or(false)
}

/// Polecenie do FIFO `ctl` mostu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctl {
    /// `start wpisz` — tekst trafia do okna z fokusem (desktop).
    Start,
    /// `start plik` — bez wklejania, wynik tylko w `stato.json`/oknie (Deck: fokus ma samo okno).
    StartFile,
    Stop,
    Cancel,
}

impl Ctl {
    pub fn line(self) -> &'static str {
        match self {
            Self::Start => "start wpisz\n",
            Self::StartFile => "start plik\n",
            Self::Stop => "stop\n",
            Self::Cancel => "cancel\n",
        }
    }
}

/// Kto pisze do `ctl`: nazwa programu, tryb (`tikety` albo zwykłe okno) i PID — bez spacji.
fn ctl_source() -> String {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "okno".into());
    let tikety = std::env::args().skip(1).any(|a| a == "--tikety")
        || std::env::var("DIKTILO_TIKETY").is_ok_and(|v| v == "1");
    format!("z={exe}:{}:{}", if tikety { "tikety" } else { "glowne" }, std::process::id())
}

/// Wysyła polecenie do `<dir>/ctl`: tylko FIFO, otwarcie nieblokujące (brak czytelnika =
/// usługa nie słucha → [`CommandError::NotRunning`]).
pub fn send_ctl(dir: &Path, cmd: Ctl) -> Result<(), CommandError> {
    let path = dir.join(diktilo_core::stato::CTL_FILE);
    if !ctl_available(dir) {
        return Err(CommandError::NotRunning);
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ENXIO) => CommandError::NotRunning,
            _ => CommandError::Failed(format!("kolejka ctl usługi: {e}")),
        })?;
    // linia < PIPE_BUF — zapis atomowy; znacznik źródła (`z=…`) trafia do dziennika usługi
    // (TASK-86: ustalanie, kto zleca nagranie), a parser po stronie usługi ignoruje dalsze słowa
    let line = cmd.line().trim_end().to_string() + " " + &ctl_source() + "\n";
    f.write_all(line.as_bytes())
        .map_err(|e| CommandError::Failed(format!("kolejka ctl usługi: {e}")))
}

/// Gdzie okno szuka usługi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServicePaths {
    /// `<state_dir>/daemon.lock` usługi.
    pub lock: PathBuf,
    /// `app_bridge_dir` z configu (most `stato.json` + `ctl`); `None` = most wyłączony.
    pub bridge_dir: Option<PathBuf>,
}

/// Jeden odczyt stanu usługi.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub running: bool,
    pub pid: Option<u32>,
    /// `stato.json` (tylko gdy usługa działa — po jej końcu plik bywa nieaktualny).
    pub stato: Option<StatoView>,
    /// FIFO `ctl` istnieje.
    pub control: bool,
}

impl ServicePaths {
    pub fn snapshot(&self) -> Snapshot {
        let (running, pid) = match probe_lock(&self.lock) {
            LockProbe::Held { pid } => (true, pid),
            LockProbe::Free => (false, None),
        };
        let stato = self
            .bridge_dir
            .as_deref()
            .filter(|_| running)
            .and_then(read_stato);
        let control = running && self.bridge_dir.as_deref().is_some_and(ctl_available);
        Snapshot {
            running,
            pid,
            stato,
            control,
        }
    }
}

impl Snapshot {
    /// Usługa działa, most jest i nic nie jest nagrywane ani rozpoznawane.
    pub fn idle_for_restart(&self) -> bool {
        self.running && self.stato.as_ref().is_some_and(|s| !s.busy())
    }

    pub fn activity(&self) -> Activity {
        if !self.running {
            return Activity::Stopped;
        }
        match self.stato.as_ref().map(StatoView::state) {
            Some(RecordingState::Recording) => Activity::Recording,
            Some(RecordingState::Processing) => Activity::Processing,
            Some(RecordingState::Done) => Activity::Done,
            Some(RecordingState::Error) => Activity::Error,
            _ => Activity::Idle,
        }
    }
}

/// Co robi usługa (pole `activity` zdarzenia `service`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Stopped,
    Idle,
    Recording,
    Processing,
    Done,
    Error,
}

// ---------------------------------------------------------------------------------------------
// stato.json → zdarzenia rdzenia

/// Zamienia kolejne odczyty `stato.json` na `Event` (dla `events::pump` i ekranów okna).
#[derive(Debug, Default)]
pub struct StatoFollower {
    last: Option<(RecordingState, u64)>,
    podglad: String,
    reported_result: Option<u64>,
    reported_error: Option<(u64, String)>,
}

impl StatoFollower {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&mut self, snap: &Snapshot) -> Vec<Event> {
        let (state, id) = match &snap.stato {
            Some(s) if snap.running => (s.state(), s.id),
            _ => (RecordingState::Idle, 0),
        };
        let mut out = Vec::new();
        let Some(last) = self.last else {
            // pierwszy odczyt: wynik/błąd poprzedniego nagrania to nie nowe zdarzenie
            let st = match state {
                RecordingState::Done | RecordingState::Error => RecordingState::Idle,
                s => s,
            };
            self.last = Some((st, id));
            self.reported_result = Some(id);
            self.reported_error = snap.stato.as_ref().map(|s| (id, s.blad.clone()));
            if st != RecordingState::Idle {
                out.push(Event::State { state: st });
            }
            return out;
        };
        let stato = snap.stato.as_ref().filter(|_| snap.running);
        if let Some(s) = stato {
            if state == RecordingState::Done
                && !s.tekst.is_empty()
                && self.reported_result != Some(id)
            {
                self.reported_result = Some(id);
                out.push(Event::Result {
                    job: id,
                    raw_text: s.tekst.clone(),
                    text: s.tekst.clone(),
                    source: HistorySource::Realtime,
                    duration_secs: s.sekundy as f64,
                    language: None,
                    time: diktilo_core::util::rfc3339_utc(SystemTime::now()),
                });
            }
            if state == RecordingState::Error
                && !s.blad.is_empty()
                && self.reported_error.as_ref() != Some(&(id, s.blad.clone()))
            {
                self.reported_error = Some((id, s.blad.clone()));
                out.push(Event::Error {
                    message: s.blad.clone(),
                });
            }
        }
        if (state, id) != last {
            if state == RecordingState::Recording && id != last.1 {
                self.podglad.clear();
            }
            self.last = Some((state, id));
            out.push(Event::State { state });
        }
        if let Some(s) = stato {
            if state == RecordingState::Recording && s.podglad != self.podglad {
                self.podglad = s.podglad.clone();
                if !s.podglad.is_empty() {
                    out.push(Event::LiveText {
                        text: s.podglad.clone(),
                    });
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Stosowanie zmian ustawień (TASK-65.4)

/// Stan zastosowania zmian (pole `apply` zdarzenia `service`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyStatus {
    /// Brak niezastosowanych zmian.
    None,
    /// Zmiana zapisana, restart czeka na bezczynność usługi (koniec nagrania) i ciszę zapisów.
    Waiting,
    /// Restart zlecony, czekamy, aż usługa wróci.
    Applying,
    /// Usługa działa z nowymi ustawieniami (albo nie działała — wczyta je przy starcie).
    Applied,
    Failed,
    /// Okno nie restartuje tego demona samo (desktop / brak mostu) — trzeba ręcznie.
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    None,
    Waiting,
    Applying {
        old_pid: Option<u32>,
        since: Instant,
        saw_down: bool,
    },
    Applied {
        at: Instant,
    },
    Failed,
    Manual,
}

/// Czysta maszyna „kiedy restartować usługę po zapisie” (bez okna i bez D-Bus; czas z zewnątrz).
#[derive(Debug, Clone)]
pub struct ApplyMachine {
    auto: bool,
    quiet: Duration,
    phase: Phase,
    last_save: Option<Instant>,
    idle_since: Option<Instant>,
    again: bool,
    message: Option<String>,
}

/// Decyzja maszyny.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyAction {
    /// Sprawdź stan jeszcze raz ([`ApplyMachine::confirm`]) i zrestartuj usługę.
    Restart,
}

impl ApplyMachine {
    /// `auto` = okno samo restartuje usługę (tryb wymuszony flagą); `quiet` = [`QUIET`].
    pub fn new(auto: bool, quiet: Duration) -> Self {
        Self {
            auto,
            quiet,
            phase: Phase::None,
            last_save: None,
            idle_since: None,
            again: false,
            message: None,
        }
    }

    /// Zapisano config / tryby.
    pub fn saved(&mut self, now: Instant) {
        self.last_save = Some(now);
        if !self.auto {
            self.phase = Phase::Manual;
            self.message =
                Some("zmiany zadziałają po ponownym uruchomieniu demona dyktowania".into());
            return;
        }
        match self.phase {
            Phase::Applying { .. } => self.again = true,
            _ => {
                self.phase = Phase::Waiting;
                self.message = None;
            }
        }
    }

    /// Kolejny odczyt stanu usługi.
    pub fn observe(&mut self, now: Instant, snap: &Snapshot) -> Option<ApplyAction> {
        if snap.idle_for_restart() {
            self.idle_since.get_or_insert(now);
        } else {
            self.idle_since = None;
        }
        let quiet = |t: Option<Instant>, q: Duration| t.is_some_and(|t| now >= t + q);
        match self.phase {
            Phase::Waiting => {
                if !snap.running {
                    self.phase = Phase::Applied { at: now };
                    self.message = Some("usługa nie działa — wczyta zmiany przy starcie".into());
                } else if snap.stato.is_none() {
                    self.phase = Phase::Manual;
                    self.message = Some(
                        "bez mostu (app_bridge_dir) okno nie wie, czy trwa nagranie — zrestartuj usługę ręcznie"
                            .into(),
                    );
                } else if quiet(self.idle_since, self.quiet) && quiet(self.last_save, self.quiet) {
                    return Some(ApplyAction::Restart);
                }
            }
            Phase::Applying {
                old_pid,
                since,
                saw_down,
            } => {
                let new_pid = snap.pid.is_some() && old_pid.is_some() && snap.pid != old_pid;
                if snap.running && (saw_down || new_pid) {
                    self.message = None;
                    if std::mem::take(&mut self.again) {
                        self.phase = Phase::Waiting;
                    } else {
                        self.phase = Phase::Applied { at: now };
                    }
                } else if now >= since + RESTART_TIMEOUT {
                    self.phase = Phase::Failed;
                    self.message = Some("usługa nie wróciła po restarcie".into());
                } else if !snap.running {
                    self.phase = Phase::Applying {
                        old_pid,
                        since,
                        saw_down: true,
                    };
                }
            }
            Phase::Applied { at } if now >= at + APPLIED_HOLD => {
                self.phase = Phase::None;
                self.message = None;
            }
            _ => {}
        }
        None
    }

    /// Świeży odczyt tuż przed restartem: `true` = restartuj teraz (usługa dalej bezczynna).
    /// Gdy w międzyczasie zaczęło się nagranie — nie restartuje i czeka dalej.
    pub fn confirm(&mut self, now: Instant, fresh: &Snapshot) -> bool {
        if self.phase != Phase::Waiting {
            return false;
        }
        if !fresh.idle_for_restart() {
            self.idle_since = None;
            return false;
        }
        self.phase = Phase::Applying {
            old_pid: fresh.pid,
            since: now,
            saw_down: false,
        };
        true
    }

    /// Restart nie poszedł (błąd D-Bus).
    pub fn restart_failed(&mut self, msg: String) {
        self.phase = Phase::Failed;
        self.again = false;
        self.message = Some(msg);
    }

    pub fn status(&self) -> ApplyStatus {
        match self.phase {
            Phase::None => ApplyStatus::None,
            Phase::Waiting => ApplyStatus::Waiting,
            Phase::Applying { .. } => ApplyStatus::Applying,
            Phase::Applied { .. } => ApplyStatus::Applied,
            Phase::Failed => ApplyStatus::Failed,
            Phase::Manual => ApplyStatus::Manual,
        }
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

// ---------------------------------------------------------------------------------------------
// Stan dla okna

/// Payload zdarzenia `service` i odpowiedź `get_service`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceStatus {
    /// Okno jest interfejsem usługi (bez własnego demona).
    pub interface: bool,
    /// Tryb tylko-interfejs włączony flagą (usługa systemd).
    pub forced: bool,
    pub running: bool,
    /// Zlecono start, usługa jeszcze nie wzięła blokady.
    pub starting: bool,
    pub pid: Option<u32>,
    pub activity: Activity,
    /// Most `stato.json` włączony w configu.
    pub bridge: bool,
    /// Przyciski nagrywania działają (FIFO `ctl`).
    pub control: bool,
    pub message: Option<String>,
    pub apply: ApplyStatus,
    pub apply_message: Option<String>,
}

impl ServiceStatus {
    /// Okno z własnym demonem (desktop, jak przed TASK-65.1) — pasek stanu usługi ukryty.
    pub fn own_daemon() -> Self {
        Self {
            interface: false,
            forced: false,
            running: true,
            starting: false,
            pid: Some(std::process::id()),
            activity: Activity::Idle,
            bridge: false,
            control: false,
            message: None,
            apply: ApplyStatus::None,
            apply_message: None,
        }
    }

    pub fn to_event(&self) -> GuiEvent {
        GuiEvent {
            name: "service",
            payload: serde_json::to_value(self).unwrap_or_default(),
        }
    }
}

struct LinkState {
    follower: StatoFollower,
    apply: ApplyMachine,
    starting_since: Option<Instant>,
    message: Option<String>,
    snap: Snapshot,
    last_sent: Option<ServiceStatus>,
}

/// Polecenie startu nagrania z okna wg układu: Deck → `start plik` (okno ma fokus, nic się nie
/// wkleja, wynik widać w oknie), desktop → `start wpisz`.
pub fn start_ctl(ui: crate::window::UiMode) -> Ctl {
    match ui {
        crate::window::UiMode::Deck => Ctl::StartFile,
        crate::window::UiMode::Desktop => Ctl::Start,
    }
}

/// Połączenie okna z usługą: stan, start, sterowanie nagraniem, stosowanie zmian.
pub struct ServiceLink {
    forced: bool,
    /// Polecenie przycisku Nagrywaj ([`start_ctl`]).
    start_cmd: Ctl,
    paths: ServicePaths,
    manager: Arc<dyn ServiceManager>,
    poll: Duration,
    inner: Mutex<LinkState>,
    wake: tokio::sync::Notify,
}

impl ServiceLink {
    /// `forced` = tryb tylko-interfejs z flagi (wtedy okno samo restartuje usługę po zapisie).
    pub fn new(forced: bool, paths: ServicePaths, manager: Arc<dyn ServiceManager>) -> Self {
        Self::with_timing(forced, paths, manager, POLL, QUIET)
    }

    /// Jak [`Self::new`] z własnymi czasami (testy).
    pub fn with_timing(
        forced: bool,
        paths: ServicePaths,
        manager: Arc<dyn ServiceManager>,
        poll: Duration,
        quiet: Duration,
    ) -> Self {
        Self {
            forced,
            start_cmd: Ctl::Start,
            paths,
            manager,
            poll,
            inner: Mutex::new(LinkState {
                follower: StatoFollower::new(),
                apply: ApplyMachine::new(forced, quiet),
                starting_since: None,
                message: None,
                snap: Snapshot::default(),
                last_sent: None,
            }),
            wake: tokio::sync::Notify::new(),
        }
    }

    /// Układ okna decyduje o celu nagrania z przycisku ([`start_ctl`]).
    pub fn with_ui(mut self, ui: crate::window::UiMode) -> Self {
        self.start_cmd = start_ctl(ui);
        self
    }

    /// Polecenie, które wysyła przycisk Nagrywaj.
    pub fn start_cmd(&self) -> Ctl {
        self.start_cmd
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn paths(&self) -> &ServicePaths {
        &self.paths
    }

    fn compute(&self, st: &LinkState) -> ServiceStatus {
        let snap = &st.snap;
        ServiceStatus {
            interface: true,
            forced: self.forced,
            running: snap.running,
            starting: st.starting_since.is_some() && !snap.running,
            pid: snap.pid,
            activity: snap.activity(),
            bridge: self.paths.bridge_dir.is_some(),
            control: snap.control,
            message: st.message.clone(),
            apply: st.apply.status(),
            apply_message: st.apply.message().map(str::to_owned),
        }
    }

    /// Bieżący stan (ostatni odczyt).
    pub fn status(&self) -> ServiceStatus {
        let st = self.lock();
        self.compute(&st)
    }

    /// Przycisk „Uruchom usługę”.
    pub async fn start(&self) -> Result<(), CommandError> {
        let res = self.manager.start().await;
        {
            let mut st = self.lock();
            match &res {
                Ok(()) => {
                    st.starting_since = Some(Instant::now());
                    st.message = None;
                }
                Err(e) => st.message = Some(e.clone()),
            }
        }
        self.wake.notify_one();
        res.map_err(CommandError::Failed)
    }

    /// Nagrywaj / Zakończ / Anuluj → FIFO `ctl` mostu.
    pub fn control(&self, cmd: Ctl) -> Result<(), CommandError> {
        let dir = self
            .paths
            .bridge_dir
            .as_deref()
            .ok_or(CommandError::NotRunning)?;
        let res = send_ctl(dir, cmd);
        self.wake.notify_one();
        res
    }

    /// Zapisano ustawienia (config, tryby, cele).
    pub fn config_saved(&self) {
        self.lock().apply.saved(Instant::now());
        self.wake.notify_one();
    }

    /// Jeden krok: odczyt stanu, zdarzenia ze `stato.json`, ewentualny restart. Zwraca zdarzenia
    /// rdzenia do wstrzyknięcia i nowy stan, jeśli się zmienił.
    pub async fn step(&self, now: Instant) -> (Vec<Event>, Option<ServiceStatus>) {
        let snap = self.paths.snapshot();
        let (events, action) = {
            let mut st = self.lock();
            let events = st.follower.observe(&snap);
            if snap.running {
                st.starting_since = None;
            } else if st.starting_since.is_some_and(|t| now >= t + START_TIMEOUT) {
                st.starting_since = None;
                st.message =
                    Some("usługa nie wystartowała — sprawdź: journalctl --user -u diktilo".into());
            }
            let action = st.apply.observe(now, &snap);
            st.snap = snap;
            (events, action)
        };
        if action == Some(ApplyAction::Restart) {
            // wyścig: nagranie mogło ruszyć od poprzedniego odczytu — sprawdź tuż przed restartem
            let fresh = self.paths.snapshot();
            let go = self.lock().apply.confirm(now, &fresh);
            if go {
                tracing::info!("okno: restart {SERVICE_UNIT} — zastosowanie zmian ustawień");
                if let Err(e) = self.manager.restart().await {
                    tracing::warn!("restart {SERVICE_UNIT}: {e}");
                    self.lock().apply.restart_failed(e);
                }
            }
        }
        let mut st = self.lock();
        let status = self.compute(&st);
        if st.last_sent.as_ref() == Some(&status) {
            (events, None)
        } else {
            st.last_sent = Some(status.clone());
            (events, Some(status))
        }
    }
}

/// Pętla stanu usługi do `shutdown`: zdarzenia ze `stato.json` idą kanałem rdzenia (pompa okna
/// emituje je jak z własnego demona), stan usługi — do `sink` jako `service`.
pub async fn watch<S, F>(gui: Arc<GuiCore>, link: Arc<ServiceLink>, shutdown: S, mut sink: F)
where
    S: Future<Output = ()>,
    F: FnMut(GuiEvent),
{
    tokio::pin!(shutdown);
    let core = gui.core().clone();
    let events = core.event_sender();
    let state = core.state_sender();
    tracing::info!(lock = %link.paths.lock.display(), bridge = ?link.paths.bridge_dir, forced = link.forced, "okno: tryb interfejsu usługi");
    loop {
        let (evs, status) = link.step(Instant::now()).await;
        for e in evs {
            if let Event::State { state: s } = &e {
                state.send_replace(*s);
            }
            let _ = events.send(e);
        }
        if let Some(s) = status {
            sink(s.to_event());
        }
        tokio::select! {
            _ = &mut shutdown => return,
            _ = tokio::time::sleep(link.poll) => {}
            _ = link.wake.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stato(stan: &str, id: u64) -> StatoView {
        StatoView {
            stan: stan.into(),
            id,
            ..Default::default()
        }
    }

    fn snap(running: bool, pid: Option<u32>, st: Option<StatoView>) -> Snapshot {
        Snapshot {
            running,
            pid,
            stato: st,
            control: running,
        }
    }

    const Q: Duration = Duration::from_millis(1_500);

    #[test]
    fn record_button_target_follows_ui_mode() {
        use crate::window::UiMode;
        assert_eq!(start_ctl(UiMode::Deck), Ctl::StartFile);
        assert_eq!(start_ctl(UiMode::Desktop), Ctl::Start);
        assert_eq!(Ctl::StartFile.line(), "start plik\n");
        assert_eq!(Ctl::Start.line(), "start wpisz\n");
        let paths = ServicePaths {
            lock: PathBuf::from("/nie/ma/daemon.lock"),
            bridge_dir: None,
        };
        let link =
            ServiceLink::new(true, paths.clone(), Arc::new(SystemdUser)).with_ui(UiMode::Deck);
        assert_eq!(link.start_cmd(), Ctl::StartFile);
        let link = ServiceLink::new(true, paths, Arc::new(SystemdUser)).with_ui(UiMode::Desktop);
        assert_eq!(link.start_cmd(), Ctl::Start);
    }

    #[test]
    fn interface_flag_values() {
        let f = |v: Option<&str>| interface_only_from(|_| v.map(str::to_owned));
        assert!(f(Some("1")) && f(Some("true")) && f(Some(" TAK ")));
        assert!(!f(None) && !f(Some("0")) && !f(Some("")));
    }

    #[test]
    fn unit_name_and_methods_are_fixed() {
        assert_eq!(UnitAction::Start.method(), "StartUnit");
        assert_eq!(UnitAction::Restart.method(), "RestartUnit");
        assert_eq!(UnitAction::Start.args(), ("diktilo.service", "replace"));
        assert_eq!(UnitAction::Restart.args(), ("diktilo.service", "replace"));
    }

    #[test]
    fn flock_holder_parses_proc_locks() {
        let dev = (8u64 << 8) | 2; // 08:02
        let text = "1: POSIX  ADVISORY  WRITE 99 08:02:131 0 EOF\n\
                    2: FLOCK  ADVISORY  WRITE 1234 08:02:131 0 EOF\n\
                    2: -> FLOCK  ADVISORY  WRITE 777 08:02:131 0 EOF\n";
        assert_eq!(flock_holder(text, dev, 131, None), Some(1234));
        assert_eq!(flock_holder(text, dev, 132, None), None);
        // inne urządzenie (btrfs/kontener): wystarczy zgodny pid z pliku blokady
        assert_eq!(flock_holder(text, 0, 131, None), None);
        assert_eq!(flock_holder(text, 0, 131, Some(1234)), Some(1234));
    }

    #[test]
    fn follower_maps_a_dictation_cycle() {
        let mut f = StatoFollower::new();
        // start okna przy starym wyniku: bez wyniku i bez stanu done
        let mut old = stato("gotowe", 3);
        old.tekst = "stare".into();
        assert!(f.observe(&snap(true, Some(1), Some(old))).is_empty());
        let mut rec = stato("nagrywam", 4);
        assert_eq!(
            f.observe(&snap(true, Some(1), Some(rec.clone()))),
            vec![Event::State {
                state: RecordingState::Recording
            }]
        );
        rec.podglad = "ala ma".into();
        assert_eq!(
            f.observe(&snap(true, Some(1), Some(rec.clone()))),
            vec![Event::LiveText {
                text: "ala ma".into()
            }]
        );
        assert!(f.observe(&snap(true, Some(1), Some(rec))).is_empty());
        let mut done = stato("gotowe", 4);
        done.tekst = "Ala ma kota.".into();
        let evs = f.observe(&snap(true, Some(1), Some(done.clone())));
        assert!(matches!(&evs[0], Event::Result { text, job: 4, .. } if text == "Ala ma kota."));
        assert_eq!(
            evs[1],
            Event::State {
                state: RecordingState::Done
            }
        );
        assert!(f.observe(&snap(true, Some(1), Some(done))).is_empty());
        // usługa padła → idle
        assert_eq!(
            f.observe(&snap(false, None, None)),
            vec![Event::State {
                state: RecordingState::Idle
            }]
        );
    }

    #[test]
    fn follower_reports_error_once() {
        let mut f = StatoFollower::new();
        f.observe(&snap(true, Some(1), Some(stato("bezczynny", 1))));
        let mut e = stato("blad", 1);
        e.blad = "serwer nie odpowiada".into();
        let evs = f.observe(&snap(true, Some(1), Some(e.clone())));
        assert_eq!(evs.len(), 2);
        assert!(matches!(&evs[0], Event::Error { message } if message == "serwer nie odpowiada"));
        assert!(f.observe(&snap(true, Some(1), Some(e))).is_empty());
    }

    #[test]
    fn apply_waits_for_idle_and_quiet() {
        let t0 = Instant::now();
        let mut m = ApplyMachine::new(true, Q);
        let idle = snap(true, Some(10), Some(stato("bezczynny", 1)));
        let rec = snap(true, Some(10), Some(stato("nagrywam", 2)));
        assert_eq!(m.status(), ApplyStatus::None);
        m.saved(t0);
        assert_eq!(m.status(), ApplyStatus::Waiting);
        // nagranie trwa: żadnego restartu, ile by nie czekać
        for s in 0..60 {
            assert_eq!(m.observe(t0 + Duration::from_secs(s), &rec), None);
        }
        assert_eq!(m.status(), ApplyStatus::Waiting);
        // koniec nagrania: restart dopiero po QUIET bezczynności
        let t1 = t0 + Duration::from_secs(61);
        assert_eq!(m.observe(t1, &idle), None);
        assert_eq!(m.observe(t1 + Duration::from_millis(1_000), &idle), None);
        assert_eq!(m.observe(t1 + Q, &idle), Some(ApplyAction::Restart));
        assert!(m.confirm(t1 + Q, &idle));
        assert_eq!(m.status(), ApplyStatus::Applying);
        // usługa wraca z nowym pid → zastosowano
        let back = snap(true, Some(11), Some(stato("bezczynny", 0)));
        assert_eq!(m.observe(t1 + Q + Duration::from_secs(1), &back), None);
        assert_eq!(m.status(), ApplyStatus::Applied);
        m.observe(t1 + Q + Duration::from_secs(1) + APPLIED_HOLD, &back);
        assert_eq!(m.status(), ApplyStatus::None);
    }

    #[test]
    fn apply_debounces_saves() {
        let t0 = Instant::now();
        let mut m = ApplyMachine::new(true, Q);
        let idle = snap(true, Some(10), Some(stato("bezczynny", 1)));
        m.observe(t0, &idle);
        m.saved(t0);
        m.saved(t0 + Duration::from_millis(1_000));
        assert_eq!(m.observe(t0 + Duration::from_millis(1_600), &idle), None);
        assert_eq!(
            m.observe(t0 + Duration::from_millis(2_500), &idle),
            Some(ApplyAction::Restart)
        );
    }

    #[test]
    fn apply_race_recording_started_before_restart() {
        let t0 = Instant::now();
        let mut m = ApplyMachine::new(true, Q);
        let idle = snap(true, Some(10), Some(stato("bezczynny", 1)));
        let rec = snap(true, Some(10), Some(stato("nagrywam", 2)));
        m.observe(t0, &idle);
        m.saved(t0);
        assert_eq!(m.observe(t0 + Q, &idle), Some(ApplyAction::Restart));
        // świeży odczyt tuż przed restartem: nagranie ruszyło → bez restartu
        assert!(!m.confirm(t0 + Q, &rec));
        assert_eq!(m.status(), ApplyStatus::Waiting);
        // i nie od razu po powrocie do bezczynności
        assert_eq!(m.observe(t0 + Q * 2, &idle), None);
        assert_eq!(m.observe(t0 + Q * 3, &idle), Some(ApplyAction::Restart));
    }

    #[test]
    fn apply_edge_cases() {
        let t0 = Instant::now();
        // usługa nie działa → wczyta przy starcie
        let mut m = ApplyMachine::new(true, Q);
        m.saved(t0);
        m.observe(t0, &snap(false, None, None));
        assert_eq!(m.status(), ApplyStatus::Applied);
        // bez mostu nie wiadomo, czy trwa nagranie → ręcznie
        let mut m = ApplyMachine::new(true, Q);
        m.saved(t0);
        m.observe(t0, &snap(true, Some(1), None));
        assert_eq!(m.status(), ApplyStatus::Manual);
        // desktop (cudzy demon) → ręcznie
        let mut m = ApplyMachine::new(false, Q);
        m.saved(t0);
        assert_eq!(m.status(), ApplyStatus::Manual);
        // zapis w trakcie restartu → drugi restart; usługa nie wraca → błąd
        let idle = snap(true, Some(10), Some(stato("bezczynny", 1)));
        let mut m = ApplyMachine::new(true, Q);
        m.observe(t0, &idle);
        m.saved(t0);
        assert_eq!(m.observe(t0 + Q, &idle), Some(ApplyAction::Restart));
        assert!(m.confirm(t0 + Q, &idle));
        m.saved(t0 + Q);
        m.observe(
            t0 + Q + Duration::from_millis(100),
            &snap(false, None, None),
        );
        m.observe(t0 + Q + Duration::from_millis(900), &idle); // ten sam pid, ale był „down”
        assert_eq!(m.status(), ApplyStatus::Waiting);
        assert_eq!(m.observe(t0 + Q * 3, &idle), Some(ApplyAction::Restart));
        assert!(m.confirm(t0 + Q * 3, &idle));
        m.observe(t0 + Q * 3 + RESTART_TIMEOUT, &idle);
        assert_eq!(m.status(), ApplyStatus::Failed);
    }
}
