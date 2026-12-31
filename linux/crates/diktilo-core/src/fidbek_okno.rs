//! Feedback with a window: the bridge between the daemon and the `diktilo-okno` window.
//!
//! With `fidbek_okno = true` the shortcut (Deck L5+R5, pad L3+R3) does not record a note on hold.
//! The daemon takes a screenshot (BEFORE opening the window, so the window does not cover the content), writes
//! a "pending feedback" file in the state directory ([`write_pending`]) and opens the window
//! ([`launch`]). The window sees the file, shows a form (text field, screenshot toggle) and itself
//! sends the request via [`fidbek::send_request`] — the same path as a voice recording, so the
//! request format and the server's reply are identical.
//!
//! **Review mode** (`fidbek_przelacznik`, TASK-79): a short press of the shortcut records a note without a window, while a longer
//! hold opens a window with ticket proposals from the last note. The daemon keeps a queue of sent notes
//! ([`review_push`], file [`REVIEW_FILE`]); on hold it picks the newest unresolved one ([`review_pick`]) and writes
//! the pending file with `tryb = "przeglad"` — the window then shows no form, but waits straight away for the proposals for that note.
//! A dismissal by the window leaves a marker ([`review_dismiss`]), so the queue has a single writer (the daemon).
//!
//! The file carries only data for the preview (id, app, screen description); the paths of the screenshot and of the library
//! root are computed by the window itself (from the id and config), so a compromised file cannot point at a foreign file.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fidbek::{self, Ctx, Reply};
use crate::spawn_util::spawn_retry;

/// Name of the pending feedback file in the state directory.
pub const PENDING_FILE: &str = "fidbek-okno.json";
/// After this many seconds since creation the file counts as abandoned (the window will not show it).
pub const PENDING_TTL_SECS: u64 = 600;
/// Default command that opens the window (desktop; on the Deck `fidbek_okno_cmd` overrides it).
pub const DEFAULT_COMMAND: &str = "diktilo-okno";
/// Upper size limit of the pending file (it is a few hundred bytes).
const MAX_PENDING_BYTES: u64 = 64 * 1024;

/// Contents of the pending feedback file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub id: String,
        /// Epoch seconds at the moment of the shortcut.
    pub t: u64,
        /// App slug from the focused window.
    pub app: String,
        /// Screen description (`widok`, `okno`, `tytul_okna`) — goes into the request unchanged.
    pub ekran: Value,
        /// Whether the daemon managed to take a screenshot (the file is in the state directory under [`shot_path`]).
    pub zrzut: bool,
        /// `Some("przeglad")` = the window is to show the proposals for note `id` (no form); `None` = form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tryb: Option<String>,
}

/// Value of `Pending::tryb` for the proposal review window.
pub const MODE_REVIEW: &str = "przeglad";

/// Request id: `<seconds>-deck-<hex>` — only `[0-9a-z-]`, so that it cannot be used in a path.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
}

pub fn pending_path(dir: &Path) -> PathBuf {
    dir.join(PENDING_FILE)
}

/// Screenshot taken by the daemon (`fidbek::take_screenshot`).
pub fn shot_path(dir: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| dir.join(format!("zrzut-{id}.png")))
}

/// Writes the pending feedback file (atomically, `0600`).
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

/// File of the queue of sent notes (only the daemon writes it).
pub const REVIEW_FILE: &str = "fidbek-przeglad.json";
/// A note older than this does not go to review.
pub const REVIEW_TTL_SECS: u64 = 24 * 3600;
/// The queue remembers this many of the latest notes.
const REVIEW_KEEP: usize = 20;

/// A sent note waiting for a review of proposals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewEntry {
    pub id: String,
        /// Epoch seconds of sending.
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

/// Appends a sent note to the review queue (atomically, `0600`; the last [`REVIEW_KEEP`] valid ones are kept).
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

/// Marks a note as dismissed (empty marker files: the window and the daemon do not write a shared file).
pub fn review_dismiss(dir: &Path, id: &str) -> std::io::Result<()> {
    let path = dismissed_path(dir, id).ok_or_else(|| std::io::Error::other("złe id uwagi"))?;
    crate::paths::ensure_private_dir(dir)?;
    crate::paths::write_atomic_private(&path, b"")
}

/// Marker "the window sent note `id`" (TASK-90): an empty file `fidbek-okno-wyslane-<id>` in the state directory. The window
/// closes right after sending, so the daemon waits for the server's reply — from this marker it knows it should show it
/// as a short notification (and then delete it). Cancelling the form leaves no marker.
pub fn sent_marker_path(dir: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| dir.join(format!("{SENT_MARKER_PREFIX}{id}")))
}

/// Prefix of the marker name [`sent_marker_path`].
pub const SENT_MARKER_PREFIX: &str = "fidbek-okno-wyslane-";

/// Writes the marker [`sent_marker_path`] (atomically, `0600`).
pub fn mark_sent(dir: &Path, id: &str) -> std::io::Result<()> {
    let path = sent_marker_path(dir, id).ok_or_else(|| std::io::Error::other("złe id uwagi"))?;
    crate::paths::ensure_private_dir(dir)?;
    crate::paths::write_atomic_private(&path, b"")
}

/// Whether a note has a dismissal marker (`review_dismiss`) — shared by the review in the overlay and the Tikety app.
pub fn is_dismissed(dir: &Path, id: &str) -> bool {
    dismissed_path(dir, id).is_some_and(|p| p.exists())
}

/// Ids of all dismissed notes from the state directory (by `odrzucone-<id>` markers), sorted.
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

/// The newest note for review: not expired, not dismissed or approved, and the server has not yet answered
/// it with a ticket itself (`Done`/`Failed`) — that is, it is waiting for proposals or has them.
pub fn review_pick(dir: &Path, root: &Path, now: u64) -> Option<ReviewEntry> {
    read_review(dir).entries.into_iter().rev().find(|e| {
        valid_id(&e.id)
            && e.t.saturating_add(REVIEW_TTL_SECS) >= now
            && !dismissed_path(dir, &e.id).is_some_and(|p| p.exists())
            && check_reply(root, &fidbek::approval_id(&e.id)).is_none()
            && matches!(check_reply(root, &e.id), None | Some(Reply::Pending) | Some(Reply::Proposals(_)))
    })
}

/// Writes the pending file of review mode for note `entry` (the window will show its proposals).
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

/// The pending feedback, if it exists and has not expired (`now` = epoch seconds). Missing, bad JSON, bad id,
/// too large a file or expiry = `None`.
pub fn read_pending(dir: &Path, now: u64) -> Option<Pending> {
    let path = pending_path(dir);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_PENDING_BYTES {
        return None;
    }
    let pending: Pending = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    (valid_id(&pending.id) && pending.t.saturating_add(PENDING_TTL_SECS) >= now).then_some(pending)
}

/// Ends the feedback: deletes the pending file and moves the local screenshot to the preview archive ([`archive_shot`]; the copy
/// in the Syncthing folder is separate). Takes the screenshot id from the file (if readable), so it also works on an expired file.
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

/// Screenshot archive directory (preview in the Tikety app, TASK-86): `<state directory>/zrzuty/`.
pub const SHOT_ARCHIVE_DIR: &str = "zrzuty";
/// How many screenshots the archive keeps (the newest) and for how long.
pub const SHOT_ARCHIVE_KEEP: usize = 30;
pub const SHOT_ARCHIVE_TTL_SECS: u64 = 7 * 24 * 3600;

/// Screenshot of note `id` in the archive of state directory `dir` (`None` = bad id).
pub fn archived_shot_path(dir: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| dir.join(SHOT_ARCHIVE_DIR).join(format!("{id}.png")))
}

/// Moves the local screenshot `shot` (usually `<state directory>/zrzut-<id>.png`) to `<same directory>/zrzuty/<id>.png`, so that
/// the Tikety app can show it later (the server takes the copy from the Syncthing folder). The directory is private, at most
/// [`SHOT_ARCHIVE_KEEP`] newest files and none older than [`SHOT_ARCHIVE_TTL_SECS`]. A move error = the screenshot is deleted
/// (as before TASK-86), never a panic.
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

/// Cleans up the archive: keeps the [`SHOT_ARCHIVE_KEEP`] newest `*.png` no older than the TTL.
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

/// Request context from the pending file. `with_shot` = whether the user left the toggle on "yes";
/// the screenshot is attached only if the daemon took it and the file is still in the state directory.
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

/// A one-off read of the server's reply (without waiting). `None` = the file does not exist yet or is
/// incomplete (Syncthing is still writing); `Some(Reply::Pending)` = the server accepted, working on it.
pub fn check_reply(root: &Path, id: &str) -> Option<Reply> {
    if !valid_id(id) {
        return None;
    }
    let text = std::fs::read_to_string(fidbek::reply_path(root, id)).ok()?;
    fidbek::parse_reply(&text).ok()
}

/// The window-opening command as argv (no shell): `fidbek_okno_cmd` or [`DEFAULT_COMMAND`].
pub fn window_argv(cmd: Option<&str>) -> Vec<String> {
    let raw = cmd.map(str::trim).filter(|c| !c.is_empty()).unwrap_or(DEFAULT_COMMAND);
    raw.split_whitespace().map(str::to_owned).collect()
}

/// Launches the window (detached: empty stdio, the child reaped in the background so it does not become a zombie).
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
        // no reply = waiting for proposals: the newest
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
                // TASK-86: the screenshot waits in the archive for the preview in the Tikety app
        assert!(archived_shot_path(&d, "7-deck-cc").unwrap().is_file());
        clear_pending(&d); // a second time: no panic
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
                // older than the TTL disappear even when there are few of them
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
        std::fs::write(&path, r#"{"stan":"gotowe""#).unwrap(); // incomplete file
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
