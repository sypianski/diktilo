//! Fidbek z oknem: most między demonem a oknem `diktilo-okno`.
//!
//! Przy `fidbek_okno = true` skrót (Deck L5+R5, pad L3+R3) nie nagrywa uwagi na przytrzymanie.
//! Demon robi zrzut ekranu (PRZED otwarciem okna, żeby okno nie zasłaniało treści), zapisuje
//! plik „oczekującego fidbeku” w katalogu stanu ([`write_pending`]) i otwiera okno
//! ([`launch`]). Okno widzi plik, pokazuje formularz (pole tekstowe, przełącznik zrzutu) i sam
//! wysyła prośbę przez [`fidbek::send_request`] — tą samą ścieżką co nagranie głosowe, więc
//! format prośby i odpowiedź serwera są identyczne.
//!
//! **Tryb przeglądu** (`fidbek_przelacznik`, TASK-79): krótkie wciśnięcie skrótu nagrywa uwagę bez okna, a dłuższe
//! przytrzymanie otwiera okno z propozycjami tiketów z ostatniej uwagi. Demon prowadzi kolejkę wysłanych uwag
//! ([`review_push`], plik [`REVIEW_FILE`]); przy przytrzymaniu wybiera najnowszą nierozstrzygniętą ([`review_pick`]) i zapisuje
//! plik oczekujący z `tryb = "przeglad"` — okno nie pokazuje wtedy formularza, tylko od razu czeka na propozycje tej uwagi.
//! Odrzucenie przez okno zostawia znacznik ([`review_dismiss`]), więc kolejka ma jednego pisarza (demona).
//!
//! Plik niesie tylko dane do podglądu (id, aplikacja, opis ekranu); ścieżki zrzutu i korzenia
//! biblioteki okno liczy samo (z id i configu), więc skompromitowany plik nie wskaże obcego pliku.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fidbek::{self, Ctx, Reply};
use crate::spawn_util::spawn_retry;

/// Nazwa pliku oczekującego fidbeku w katalogu stanu.
pub const PENDING_FILE: &str = "fidbek-okno.json";
/// Po tylu sekundach od utworzenia plik uchodzi za porzucony (okno go nie pokaże).
pub const PENDING_TTL_SECS: u64 = 600;
/// Domyślne polecenie otwierające okno (desktop; na Decku nadpisuje je `fidbek_okno_cmd`).
pub const DEFAULT_COMMAND: &str = "diktilo-okno";
/// Górny limit pliku oczekującego (ma kilkaset bajtów).
const MAX_PENDING_BYTES: u64 = 64 * 1024;

/// Zawartość pliku oczekującego fidbeku.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub id: String,
    /// Sekundy epoki w chwili skrótu.
    pub t: u64,
    /// Slug aplikacji z okna z fokusem.
    pub app: String,
    /// Opis ekranu (`widok`, `okno`, `tytul_okna`) — idzie do prośby bez zmian.
    pub ekran: Value,
    /// Czy demon zdołał zrobić zrzut (plik leży w katalogu stanu pod [`shot_path`]).
    pub zrzut: bool,
    /// `Some("przeglad")` = okno ma pokazać propozycje uwagi `id` (bez formularza); `None` = formularz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tryb: Option<String>,
}

/// Wartość `Pending::tryb` dla okna przeglądu propozycji.
pub const MODE_REVIEW: &str = "przeglad";

/// Id prośby: `<sekundy>-deck-<hex>` — tylko `[0-9a-z-]`, żeby nie dało się go użyć w ścieżce.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
}

pub fn pending_path(dir: &Path) -> PathBuf {
    dir.join(PENDING_FILE)
}

/// Zrzut ekranu zrobiony przez demona (`fidbek::take_screenshot`).
pub fn shot_path(dir: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| dir.join(format!("zrzut-{id}.png")))
}

/// Zapisuje plik oczekującego fidbeku (atomowo, `0600`).
pub fn write_pending(dir: &Path, ctx: &Ctx) -> std::io::Result<()> {
    let pending = Pending {
        id: ctx.id.clone(),
        t: ctx.t,
        app: ctx.app.clone(),
        ekran: ctx.ekran.clone(),
        zrzut: ctx.shot.is_some(),
        tryb: None,
    };
    let bytes = serde_json::to_vec(&pending).map_err(std::io::Error::other)?;
    crate::paths::ensure_private_dir(dir)?;
    crate::paths::write_atomic_private(&pending_path(dir), &bytes)
}

/// Plik kolejki wysłanych uwag (tylko demon go pisze).
pub const REVIEW_FILE: &str = "fidbek-przeglad.json";
/// Uwaga starsza niż to nie trafia do przeglądu.
pub const REVIEW_TTL_SECS: u64 = 24 * 3600;
/// Tyle ostatnich uwag pamięta kolejka.
const REVIEW_KEEP: usize = 20;

/// Wysłana uwaga czekająca na przegląd propozycji.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewEntry {
    pub id: String,
    /// Sekundy epoki wysłania.
    pub t: u64,
    pub app: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ReviewFile {
    #[serde(default)]
    entries: Vec<ReviewEntry>,
}

fn read_review(dir: &Path) -> ReviewFile {
    let path = dir.join(REVIEW_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_file() && m.len() <= MAX_PENDING_BYTES => {}
        _ => return ReviewFile::default(),
    }
    std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Dopisuje wysłaną uwagę do kolejki przeglądu (atomowo, `0600`; zostaje [`REVIEW_KEEP`] ostatnich ważnych).
pub fn review_push(dir: &Path, entry: ReviewEntry, now: u64) -> std::io::Result<()> {
    let mut file = read_review(dir);
    file.entries
        .retain(|e| e.id != entry.id && valid_id(&e.id) && e.t.saturating_add(REVIEW_TTL_SECS) >= now);
    file.entries.push(entry);
    let skip = file.entries.len().saturating_sub(REVIEW_KEEP);
    file.entries.drain(..skip);
    let bytes = serde_json::to_vec(&file).map_err(std::io::Error::other)?;
    crate::paths::ensure_private_dir(dir)?;
    crate::paths::write_atomic_private(&dir.join(REVIEW_FILE), &bytes)
}

fn dismissed_path(dir: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| dir.join(format!("odrzucone-{id}")))
}

/// Oznacza uwagę jako odrzuconą (puste pliki-znaczniki: okno i demon nie piszą wspólnego pliku).
pub fn review_dismiss(dir: &Path, id: &str) -> std::io::Result<()> {
    let path = dismissed_path(dir, id).ok_or_else(|| std::io::Error::other("złe id uwagi"))?;
    crate::paths::ensure_private_dir(dir)?;
    crate::paths::write_atomic_private(&path, b"")
}

/// Znacznik „okno wysłało uwagę `id`” (TASK-90): pusty plik `fidbek-okno-wyslane-<id>` w katalogu stanu. Okno
/// zamyka się zaraz po wysyłce, więc na odpowiedź serwera czeka demon — po tym znaczniku wie, że ma ją pokazać
/// jako krótkie powiadomienie (i potem go skasować). Anulowanie formularza nie zostawia znacznika.
pub fn sent_marker_path(dir: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| dir.join(format!("{SENT_MARKER_PREFIX}{id}")))
}

/// Przedrostek nazwy znacznika [`sent_marker_path`].
pub const SENT_MARKER_PREFIX: &str = "fidbek-okno-wyslane-";

/// Zapisuje znacznik [`sent_marker_path`] (atomowo, `0600`).
pub fn mark_sent(dir: &Path, id: &str) -> std::io::Result<()> {
    let path = sent_marker_path(dir, id).ok_or_else(|| std::io::Error::other("złe id uwagi"))?;
    crate::paths::ensure_private_dir(dir)?;
    crate::paths::write_atomic_private(&path, b"")
}

/// Czy uwaga ma znacznik odrzucenia (`review_dismiss`) — wspólny dla przeglądu w nakładce i aplikacji Tikety.
pub fn is_dismissed(dir: &Path, id: &str) -> bool {
    dismissed_path(dir, id).is_some_and(|p| p.exists())
}

/// Id wszystkich odrzuconych uwag z katalogu stanu (po znacznikach `odrzucone-<id>`), posortowane.
pub fn dismissed_ids(dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_string_lossy().strip_prefix("odrzucone-").map(str::to_owned))
                .filter(|id| valid_id(id))
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids
}

/// Najnowsza uwaga do przeglądu: nie wygasła, nie została odrzucona ani zatwierdzona, a serwer nie odpowiedział
/// jej jeszcze samym tiketem (`Done`/`Failed`) — czyli czeka na propozycje albo je ma.
pub fn review_pick(dir: &Path, root: &Path, now: u64) -> Option<ReviewEntry> {
    read_review(dir).entries.into_iter().rev().find(|e| {
        valid_id(&e.id)
            && e.t.saturating_add(REVIEW_TTL_SECS) >= now
            && !dismissed_path(dir, &e.id).is_some_and(|p| p.exists())
            && check_reply(root, &fidbek::approval_id(&e.id)).is_none()
            && matches!(check_reply(root, &e.id), None | Some(Reply::Pending) | Some(Reply::Proposals(_)))
    })
}

/// Zapisuje plik oczekujący trybu przeglądu dla uwagi `entry` (okno pokaże jej propozycje).
pub fn write_review_pending(dir: &Path, entry: &ReviewEntry, now: u64) -> std::io::Result<()> {
    let pending = Pending {
        id: entry.id.clone(),
        t: now,
        app: entry.app.clone(),
        ekran: serde_json::json!({}),
        zrzut: false,
        tryb: Some(MODE_REVIEW.to_string()),
    };
    let bytes = serde_json::to_vec(&pending).map_err(std::io::Error::other)?;
    crate::paths::ensure_private_dir(dir)?;
    crate::paths::write_atomic_private(&pending_path(dir), &bytes)
}

/// Oczekujący fidbek, jeśli jest i nie wygasł (`now` = sekundy epoki). Brak, zły JSON, złe id,
/// zbyt duży plik albo przeterminowanie = `None`.
pub fn read_pending(dir: &Path, now: u64) -> Option<Pending> {
    let path = pending_path(dir);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_PENDING_BYTES {
        return None;
    }
    let pending: Pending = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    (valid_id(&pending.id) && pending.t.saturating_add(PENDING_TTL_SECS) >= now).then_some(pending)
}

/// Kończy fidbek: kasuje plik oczekujący, a lokalny zrzut odkłada do archiwum podglądu ([`archive_shot`]; kopia
/// w folderze Syncthinga jest osobna). Id zrzutu bierze z pliku (jeśli czytelny), więc działa też na przeterminowanym pliku.
pub fn clear_pending(dir: &Path) {
    let path = pending_path(dir);
    if let Some(id) = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Pending>(&b).ok())
        .map(|p| p.id)
    {
        if let Some(shot) = shot_path(dir, &id) {
            archive_shot(&shot, &id);
        }
    }
    let _ = std::fs::remove_file(path);
}

/// Katalog archiwum zrzutów (podgląd w aplikacji Tikety, TASK-86): `<katalog stanu>/zrzuty/`.
pub const SHOT_ARCHIVE_DIR: &str = "zrzuty";
/// Ile zrzutów trzyma archiwum (najnowsze) i jak długo.
pub const SHOT_ARCHIVE_KEEP: usize = 30;
pub const SHOT_ARCHIVE_TTL_SECS: u64 = 7 * 24 * 3600;

/// Zrzut uwagi `id` w archiwum katalogu stanu `dir` (`None` = złe id).
pub fn archived_shot_path(dir: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| dir.join(SHOT_ARCHIVE_DIR).join(format!("{id}.png")))
}

/// Przenosi lokalny zrzut `shot` (zwykle `<katalog stanu>/zrzut-<id>.png`) do `<ten sam katalog>/zrzuty/<id>.png`, żeby
/// aplikacja Tikety mogła go później pokazać (serwer zabiera kopię z folderu Syncthinga). Katalog prywatny, najwyżej
/// [`SHOT_ARCHIVE_KEEP`] najnowszych plików i nie starszych niż [`SHOT_ARCHIVE_TTL_SECS`]. Błąd przeniesienia = zrzut skasowany
/// (jak przed TASK-86), nigdy panika.
pub fn archive_shot(shot: &Path, id: &str) {
    let Some(dir) = shot.parent() else {
        let _ = std::fs::remove_file(shot);
        return;
    };
    let moved = archived_shot_path(dir, id).is_some_and(|dest| {
        dest.parent().is_some_and(|a| crate::paths::ensure_private_dir(a).is_ok()) && std::fs::rename(shot, &dest).is_ok()
    });
    if !moved {
        let _ = std::fs::remove_file(shot);
        return;
    }
    prune_shot_archive(&dir.join(SHOT_ARCHIVE_DIR), std::time::SystemTime::now());
}

/// Sprząta archiwum: zostawia [`SHOT_ARCHIVE_KEEP`] najnowszych `*.png` nie starszych niż TTL.
pub fn prune_shot_archive(archive: &Path, now: std::time::SystemTime) {
    let Ok(rd) = std::fs::read_dir(archive) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "png"))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (i, (mtime, p)) in files.into_iter().enumerate() {
        let old = now.duration_since(mtime).map(|d| d.as_secs() > SHOT_ARCHIVE_TTL_SECS).unwrap_or(false);
        if i >= SHOT_ARCHIVE_KEEP || old {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Kontekst prośby z pliku oczekującego. `with_shot` = czy user zostawił przełącznik na „tak”;
/// zrzut jest dołączany tylko wtedy, gdy demon go zrobił i plik nadal leży w katalogu stanu.
pub fn ctx_for_send(dir: &Path, pending: &Pending, with_shot: bool) -> Ctx {
    let shot = shot_path(dir, &pending.id)
        .filter(|p| with_shot && pending.zrzut && p.is_file());
    Ctx {
        id: pending.id.clone(),
        app: pending.app.clone(),
        t: pending.t,
        ekran: pending.ekran.clone(),
        shot,
    }
}

/// Jednorazowy odczyt odpowiedzi serwera (bez czekania). `None` = pliku jeszcze nie ma albo jest
/// niepełny (Syncthing dopisuje); `Some(Reply::Pending)` = serwer przyjął, pracuje.
pub fn check_reply(root: &Path, id: &str) -> Option<Reply> {
    if !valid_id(id) {
        return None;
    }
    let text = std::fs::read_to_string(fidbek::reply_path(root, id)).ok()?;
    fidbek::parse_reply(&text).ok()
}

/// Polecenie otwarcia okna jako argv (bez powłoki): `fidbek_okno_cmd` albo [`DEFAULT_COMMAND`].
pub fn window_argv(cmd: Option<&str>) -> Vec<String> {
    let raw = cmd.map(str::trim).filter(|c| !c.is_empty()).unwrap_or(DEFAULT_COMMAND);
    raw.split_whitespace().map(str::to_owned).collect()
}

/// Uruchamia okno (odłączone: stdio puste, dziecko odbierane w tle, żeby nie zostać zombie).
pub fn launch(argv: &[String]) -> std::io::Result<()> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| std::io::Error::other("puste polecenie okna fidbeku"))?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = spawn_retry(&mut cmd)?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("diktilo-fidbek-okno-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn ctx(dir: &Path, id: &str, t: u64, with_file: bool) -> Ctx {
        let shot = with_file.then(|| {
            let p = shot_path(dir, id).unwrap();
            std::fs::write(&p, b"png").unwrap();
            p
        });
        Ctx {
            id: id.into(),
            app: "steamdeck".into(),
            t,
            ekran: json!({"widok": "Konsole", "okno": "konsole"}),
            shot,
        }
    }

    fn entry(id: &str, t: u64) -> ReviewEntry {
        ReviewEntry { id: id.into(), t, app: "steamdeck".into() }
    }

    fn put_reply(root: &Path, id: &str, body: &str) {
        let p = fidbek::reply_path(root, id);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn dismissed_markers_are_listed_and_checked() {
        let d = tmp("dismissed");
        assert!(!is_dismissed(&d, "100-deck-aa"));
        assert!(dismissed_ids(&d).is_empty());
        review_dismiss(&d, "100-deck-aa").unwrap();
        review_dismiss(&d, "050-deck-bb").unwrap();
        std::fs::write(d.join("odrzucone-ZLE ID"), b"").unwrap();
        assert!(is_dismissed(&d, "100-deck-aa"));
        assert!(!is_dismissed(&d, "../x"), "złe id nigdy nie jest odrzucone");
        assert_eq!(dismissed_ids(&d), vec!["050-deck-bb".to_string(), "100-deck-aa".to_string()]);
    }

    #[test]
    fn sent_marker_is_private_empty_and_rejects_bad_ids() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("sent");
        mark_sent(&d, "100-deck-aa").unwrap();
        let p = sent_marker_path(&d, "100-deck-aa").unwrap();
        assert_eq!(p.file_name().unwrap(), "fidbek-okno-wyslane-100-deck-aa");
        assert_eq!(std::fs::read(&p).unwrap(), b"");
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(sent_marker_path(&d, "../x").is_none());
        assert!(mark_sent(&d, "../x").is_err());
    }

    #[test]
    fn review_queue_picks_newest_unresolved_and_skips_dismissed_and_finished() {
        let d = tmp("rev");
        let root = tmp("rev-root");
        for (i, id) in ["100-deck-aa", "200-deck-bb", "300-deck-cc"].iter().enumerate() {
            review_push(&d, entry(id, 100 * (i as u64 + 1)), 400).unwrap();
        }
        // brak odpowiedzi = czeka na propozycje: najnowsza
        assert_eq!(review_pick(&d, &root, 400).unwrap().id, "300-deck-cc");
        review_dismiss(&d, "300-deck-cc").unwrap();
        assert_eq!(review_pick(&d, &root, 400).unwrap().id, "200-deck-bb", "odrzucona znika z kolejki");
        put_reply(&root, "200-deck-bb", r#"{"stan":"gotowe","opis":"TASK-1 — x"}"#);
        assert_eq!(review_pick(&d, &root, 400).unwrap().id, "100-deck-aa", "tiket już założony (Done) nie wraca do przeglądu");
        put_reply(&root, &fidbek::approval_id("100-deck-aa"), r#"{"stan":"gotowe","opis":"TASK-2 — y"}"#);
        assert!(review_pick(&d, &root, 400).is_none(), "zatwierdzona zniknęła");
    }

    #[test]
    fn review_queue_expires_and_keeps_only_the_last_entries() {
        let d = tmp("rev-ttl");
        let root = tmp("rev-ttl-root");
        review_push(&d, entry("100-deck-aa", 100), 100).unwrap();
        assert!(review_pick(&d, &root, 100 + REVIEW_TTL_SECS).is_some());
        assert!(review_pick(&d, &root, 100 + REVIEW_TTL_SECS + 1).is_none());
        for i in 0..30u64 {
            review_push(&d, entry(&format!("{}-deck-aa", 1000 + i), 1000 + i), 1100).unwrap();
        }
        assert_eq!(read_review(&d).entries.len(), REVIEW_KEEP);
        assert_eq!(review_pick(&d, &root, 1100).unwrap().id, "1029-deck-aa");
        assert!(review_dismiss(&d, "../x").is_err(), "złe id nie tworzy pliku");
    }

    #[test]
    fn review_pending_carries_the_mode_and_form_pending_does_not() {
        let d = tmp("rev-pend");
        write_review_pending(&d, &entry("100-deck-aa", 100), 105).unwrap();
        let p = read_pending(&d, 110).unwrap();
        assert_eq!(p.tryb.as_deref(), Some(MODE_REVIEW));
        assert!(!p.zrzut);
        write_pending(&d, &ctx(&d, "200-deck-bb", 200, false)).unwrap();
        assert_eq!(read_pending(&d, 205).unwrap().tryb, None);
        let raw = std::fs::read_to_string(pending_path(&d)).unwrap();
        assert!(!raw.contains("tryb"), "formularz nie zapisuje pola tryb (zgodność ze starym oknem)");
    }

    #[test]
    fn id_allows_only_safe_chars() {
        assert!(valid_id("1794144247-deck-8c0251"));
        assert!(!valid_id(""));
        assert!(!valid_id("../x"));
        assert!(!valid_id("A-b"));
        assert!(!valid_id("a/b"));
        assert!(!valid_id(&"a".repeat(65)));
        assert!(shot_path(Path::new("/s"), "../etc").is_none());
    }

    #[test]
    fn pending_roundtrip_with_ttl() {
        let d = tmp("rt");
        let c = ctx(&d, "100-deck-aa", 100, true);
        write_pending(&d, &c).unwrap();
        let p = read_pending(&d, 100 + 5).unwrap();
        assert_eq!(p.id, "100-deck-aa");
        assert_eq!(p.app, "steamdeck");
        assert!(p.zrzut);
        assert_eq!(p.ekran["okno"], "konsole");
        assert!(read_pending(&d, 100 + PENDING_TTL_SECS).is_some());
        assert!(read_pending(&d, 100 + PENDING_TTL_SECS + 1).is_none());
    }

    #[test]
    fn pending_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("perm");
        write_pending(&d, &ctx(&d, "1-deck-aa", 1, false)).unwrap();
        let mode = std::fs::metadata(pending_path(&d)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn corrupt_or_hostile_pending_is_ignored() {
        let d = tmp("bad");
        assert!(read_pending(&d, 1).is_none());
        std::fs::write(pending_path(&d), b"{nie json").unwrap();
        assert!(read_pending(&d, 1).is_none());
        std::fs::write(
            pending_path(&d),
            br#"{"id":"../../etc/passwd","t":1,"app":"x","ekran":{},"zrzut":true}"#,
        )
        .unwrap();
        assert!(read_pending(&d, 1).is_none());
        std::fs::write(pending_path(&d), vec![b' '; (MAX_PENDING_BYTES + 1) as usize]).unwrap();
        assert!(read_pending(&d, 1).is_none());
    }

    #[test]
    fn shot_attached_only_when_wanted_and_present() {
        let d = tmp("shot");
        write_pending(&d, &ctx(&d, "5-deck-bb", 5, true)).unwrap();
        let p = read_pending(&d, 6).unwrap();
        assert!(ctx_for_send(&d, &p, true).shot.is_some());
        assert!(ctx_for_send(&d, &p, false).shot.is_none());
        std::fs::remove_file(shot_path(&d, "5-deck-bb").unwrap()).unwrap();
        assert!(ctx_for_send(&d, &p, true).shot.is_none());
    }

    #[test]
    fn clear_removes_pending_and_archives_shot() {
        let d = tmp("clear");
        write_pending(&d, &ctx(&d, "7-deck-cc", 7, true)).unwrap();
        clear_pending(&d);
        assert!(!pending_path(&d).exists());
        assert!(!shot_path(&d, "7-deck-cc").unwrap().exists());
        // TASK-86: zrzut czeka w archiwum na podgląd w aplikacji Tikety
        assert!(archived_shot_path(&d, "7-deck-cc").unwrap().is_file());
        clear_pending(&d); // drugi raz: bez paniki
    }

    #[test]
    fn shot_archive_keeps_newest_and_drops_old() {
        let d = tmp("archive");
        let arch = d.join(SHOT_ARCHIVE_DIR);
        std::fs::create_dir_all(&arch).unwrap();
        let now = std::time::SystemTime::now();
        for i in 0..(SHOT_ARCHIVE_KEEP + 3) {
            let p = arch.join(format!("{i}-deck-aa.png"));
            std::fs::write(&p, b"PNG").unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(now - std::time::Duration::from_secs(i as u64 * 60)).unwrap();
        }
        std::fs::write(arch.join("notatka.txt"), b"x").unwrap();
        prune_shot_archive(&arch, now);
        assert!(arch.join("0-deck-aa.png").exists());
        assert!(arch.join(format!("{}-deck-aa.png", SHOT_ARCHIVE_KEEP - 1)).exists());
        assert!(!arch.join(format!("{}-deck-aa.png", SHOT_ARCHIVE_KEEP)).exists());
        assert!(arch.join("notatka.txt").exists(), "tylko *.png");
        // starsze niż TTL znikają, nawet gdy jest ich mało
        prune_shot_archive(&arch, now + std::time::Duration::from_secs(SHOT_ARCHIVE_TTL_SECS + 3600));
        assert!(!arch.join("0-deck-aa.png").exists());
        assert!(archived_shot_path(&d, "../x").is_none());
    }

    #[test]
    fn reply_states() {
        let d = tmp("reply");
        let id = "9-deck-dd";
        assert!(check_reply(&d, id).is_none());
        let path = fidbek::reply_path(&d, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"stan":"w_toku"}"#).unwrap();
        assert_eq!(check_reply(&d, id), Some(Reply::Pending));
        std::fs::write(&path, r#"{"stan":"gotowe","opis":"TASK-12 — Tytuł"}"#).unwrap();
        assert_eq!(check_reply(&d, id), Some(Reply::Done("TASK-12 — Tytuł".into())));
        std::fs::write(&path, r#"{"stan":"gotowe""#).unwrap(); // niepełny plik
        assert!(check_reply(&d, id).is_none());
        assert!(check_reply(&d, "../x").is_none());
    }

    #[test]
    fn window_command_is_argv_not_shell() {
        assert_eq!(window_argv(None), vec!["diktilo-okno"]);
        assert_eq!(window_argv(Some("  ")), vec!["diktilo-okno"]);
        assert_eq!(
            window_argv(Some("steam steam://rungameid/42")),
            vec!["steam", "steam://rungameid/42"]
        );
        assert!(launch(&[]).is_err());
    }
}
