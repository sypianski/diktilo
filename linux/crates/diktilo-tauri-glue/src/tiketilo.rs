//! The tiketilo window on the Deck (TASK-13, PC-7 in the tiketilo repo): `diktilo-okno --tiketilo`.
//!
//! This is a separate process of the same binary as Diktilo and Tikety: no daemon (the `diktilo.service` service dictates via `ctl`,
//! `ui = Deck` ⇒ `start plik`, the result as a `result` event), no tray, no feedback observer. Instead of its own page
//! the window loads the **tiketilo service page over the tailnet** (address from the config) and gives it data via `window.tiketilo.*`:
//! the class and title of the window from which the user invoked the shortcut, and the text dictated in the overlay pill (the handoff file,
//! [`diktilo_core::tiketilo`]). This module does not know Tauri — the shell (`src-tauri/src/main.rs`) only executes the JS scripts
//! and asks for decisions from here:
//! - [`init_script`] — the WebView startup script (locally: switch to `tiketilo.html`; remotely: `window.tiketilo.wyjdz`),
//! - [`handoff_script`] / [`dictation_script`] / [`status_script`] — injecting data into the page and the error page,
//! - [`navigation`] — the navigation allow-list (only the address from the config, the local page and the fallback "exit"),
//! - [`spawn_pad_watch`] — a gamepad reader independent of the WebView: B hold = exit, View tap = dictation
//!   (the page does not reach for the microphone and has no IPC beyond exit).

use std::time::{Duration, Instant};

use diktilo_core::hotkey::pad::PadPress;
use diktilo_core::tiketilo::{same_origin, Handoff};
use serde_json::json;

use crate::tikety::{pad_loop, HoldB};

pub use diktilo_core::tiketilo::{ENV, EXIT_URL, FLAG, INSTANCE_DIR};

/// Local page in `ui/`: "Łączę z tiketilo…" (Connecting to tiketilo…) and a readable error with retries (instead of a blank screen).
pub const PAGE: &str = "tiketilo.html";
/// First connection attempt, the interval between attempts and how long to wait for the remote page to load (then we return to the local page).
pub const RETRY_EVERY: Duration = Duration::from_secs(3);
pub const REMOTE_LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the window checks whether the daemon left a new handoff (the window is already running, and the user dictates another note).
pub const HANDOFF_POLL: Duration = Duration::from_millis(500);
/// A View tap shorter than this = dictation; a longer hold is not a tap.
pub const TAP_MAX: Duration = Duration::from_millis(600);
/// evdev code of the View button (`BTN_SELECT`).
pub const BTN_VIEW: u16 = 314;

/// WebView startup script (before the page scripts, outside CSP), executed in EVERY window document:
/// - on the local page (`tauri://`) it sets the layout mode, the app marker and switches from `index.html` to [`PAGE`],
/// - on the remote page (https) it defines `window.tiketilo.wyjdz`: calling the one command with remote permission
///   (`tiketilo_wyjdz`), and when IPC fails — navigation to [`EXIT_URL`], which the shell intercepts ([`navigation`]).
///   The page adds its own hooks to the existing `window.tiketilo`, so `wyjdz` stays.
pub fn init_script(ui: &str) -> String {
    format!(
        r#"(function () {{
  var remote = location.protocol === 'https:' && location.hostname !== 'tauri.localhost';
  if (!remote) {{
    window.__DIKTILO_UI__ = {ui:?};
    window.__DIKTILO_APP__ = "tiketilo";
    if (!/\/{page}$/.test(window.location.pathname)) window.location.replace({page:?});
    return;
  }}
  window.tiketilo = window.tiketilo || {{}};
  window.tiketilo.wyjdz = function () {{
    var viaNavigation = function () {{ try {{ window.location.href = {exit:?}; }} catch (e) {{}} }};
    try {{
      var inv = window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke;
      if (typeof inv !== 'function') {{ viaNavigation(); return; }}
      Promise.resolve(inv('tiketilo_wyjdz')).catch(viaNavigation);
    }} catch (e) {{ viaNavigation(); }}
  }};
}})();"#,
        page = PAGE,
        exit = EXIT_URL,
    )
}

/// Script handing the tiketilo page the window class and title and the dictated text: waits until the page finishes starting
/// (`window.tiketilo.gotowy`, and for an older page without that marker — 4 s), calls `ustawKlase(class, title)`, and after it
/// finishes `dopiszTekst(text, false)`. The data enters as JSON literals (not concatenated strings), so the dictation content
/// cannot escape the literal.
pub fn handoff_script(h: &Handoff) -> String {
    let lit = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function (klasa, tytul, tekst) {{
  var t0 = Date.now();
  (function go() {{
    var t = window.tiketilo;
    var ready = t && typeof t.ustawKlase === 'function' && typeof t.dopiszTekst === 'function'
      && (t.gotowy === true || Date.now() - t0 > 4000);
    if (!ready) {{ if (Date.now() - t0 < 15000) setTimeout(go, 100); return; }}
    var okno = (klasa || tytul) ? t.ustawKlase(klasa, tytul) : null;
    Promise.resolve(okno).catch(function () {{}}).then(function () {{ if (tekst) t.dopiszTekst(tekst, false); }});
  }})();
}})({}, {}, {});"#,
        lit(&h.klasa),
        lit(&h.tytul),
        lit(&h.tekst),
    )
}

/// Script appending the dictation text to the page in the window (`podglad` (preview) = the utterance in progress, replaced by the next one).
pub fn dictation_script(text: &str, preview: bool) -> String {
    let t = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    format!("if (window.tiketilo && typeof window.tiketilo.dopiszTekst === 'function') window.tiketilo.dopiszTekst({t}, {preview});")
}

/// Script updating the local page [`PAGE`]: `stan` (state) = `laczenie` | `blad`, the attempt number, the reason (a short description) and the host.
pub fn status_script(state: &str, attempt: u32, reason: &str, host: &str) -> String {
    let v = json!({ "stan": state, "proba": attempt, "powod": reason, "host": host });
    format!("if (typeof window.tiketiloStatus === 'function') window.tiketiloStatus({v});")
}

/// Host (with port) from the address — to show on the error page; empty when it is not an address.
pub fn host_of(url: &str) -> String {
    diktilo_core::tiketilo::origin_of(url)
        .and_then(|o| o.split_once("://").map(|(_, h)| h.to_owned()))
        .unwrap_or_default()
}

/// Decision of the tiketilo window navigation allow-list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    /// Allowed: the window's local page or the site from the config.
    Allow,
    /// Navigation to [`EXIT_URL`]: block it and quit the app (the page's fallback exit route without IPC).
    Exit,
    /// Anything else: block.
    Block,
}

/// Whether the window may navigate to `url`: only pages built into the app (`tauri://localhost`, `about:blank`), the site
/// from the config (`allowed`, [`diktilo_core::tiketilo::same_origin`]) and the fallback exit. The rest (other hosts, `file:`,
/// `javascript:`, `data:`, `http:` instead of `https:`) is blocked.
pub fn navigation(url: &str, allowed: &str) -> Nav {
    if url == EXIT_URL {
        return Nav::Exit;
    }
    if url == "about:blank" {
        return Nav::Allow;
    }
    if let Some(rest) = url.strip_prefix("tauri://localhost") {
        if rest.is_empty() || rest.starts_with(['/', '?', '#']) {
            return Nav::Allow;
        }
    }
    if same_origin(allowed, url) {
        return Nav::Allow;
    }
    Nav::Block
}

/// Whether the IPC call came from the page from the config (defence in depth: the capability knows only the default host, and the config may have another).
pub fn remote_caller_allowed(caller_url: &str, allowed: &str) -> bool {
    same_origin(allowed, caller_url)
}

/// Pure View-tap machine: View pressed alone (without other buttons) and released before [`TAP_MAX`], with
/// nothing else pressed in the meantime. A chord with another button (e.g. View + ≡) is not a tap.
#[derive(Debug, Default)]
pub struct ViewTap {
    since: Option<Instant>,
    /// Something else was pressed with View (in any order): a chord.
    used: bool,
}

impl ViewTap {
    /// Feeds the machine a button change; `true` = a View tap has just finished.
    pub fn feed(&mut self, p: &PadPress, now: Instant) -> bool {
        if p.lost {
            *self = Self::default(); // the pad is gone, nobody released View
            return false;
        }
        if p.code == BTN_VIEW {
            if p.pressed {
                self.since = Some(now);
                self.used = p.down.iter().any(|c| *c != BTN_VIEW);
                return false;
            }
            let tap = self.since.take().is_some_and(|t| !self.used && now.saturating_duration_since(t) <= TAP_MAX);
            self.used = false;
            return tap;
        }
        if p.pressed && self.since.is_some() {
            self.used = true;
        }
        false
    }
}

/// A thread with gamepad readers (independent of the WebView): a B hold for [`crate::tikety::B_HOLD`] calls `on_exit`
/// (the shell: an immediate `process::exit`), a View tap calls `on_dictate`, and every press of any
/// button calls `on_input` (the idleness guard). Watches until the process ends.
pub fn spawn_pad_watch(
    mut on_exit: impl FnMut() + Send + 'static,
    mut on_dictate: impl FnMut() + Send + 'static,
    mut on_input: impl FnMut() + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("tiketilo-pad".into())
        .spawn(move || {
            let mut hold = HoldB::default();
            let mut tap = ViewTap::default();
            pad_loop(move |press, now| {
                if let Some(p) = press {
                    if p.pressed {
                        on_input();
                    }
                    hold.feed(&p.device, p.code, p.pressed, now);
                    if tap.feed(p, now) {
                        on_dictate();
                    }
                }
                if hold.due(now) {
                    tracing::info!("przytrzymano B — wyjście z okna tiketilo");
                    on_exit();
                    hold = HoldB::default();
                }
                false
            })
        })
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use diktilo_core::hotkey::pad::PadKind;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    const ALLOWED: &str = "https://deck-host.example.ts.net:10011/?ui=deck";

    fn press(code: u16, pressed: bool, down: &[u16], at: Instant) -> PadPress {
        PadPress {
            device: PathBuf::from("/dev/hidraw2"),
            code,
            pressed,
            down: down.iter().copied().collect::<BTreeSet<_>>(),
            at,
            kind: PadKind::Deck,
            lost: false,
        }
    }

    #[test]
    fn disconnected_pad_is_not_a_view_tap() {
        let t0 = Instant::now();
        let mut tap = ViewTap::default();
        assert!(!tap.feed(&press(BTN_VIEW, true, &[BTN_VIEW], t0), t0));
        let lost = PadPress { lost: true, ..press(BTN_VIEW, false, &[], t0) };
        assert!(!tap.feed(&lost, t0 + Duration::from_millis(50)));
        // after reconnecting an ordinary tap works
        assert!(!tap.feed(&press(BTN_VIEW, true, &[BTN_VIEW], t0), t0));
        assert!(tap.feed(&press(BTN_VIEW, false, &[], t0), t0 + Duration::from_millis(50)));
    }

    #[test]
    fn init_script_redirects_local_pages_and_defines_exit_for_the_remote_one() {
        let js = init_script("deck");
        assert!(js.contains(r#"window.__DIKTILO_UI__ = "deck";"#), "{js}");
        assert!(js.contains(r#"window.__DIKTILO_APP__ = "tiketilo";"#), "{js}");
        assert!(js.contains(r#"if (!/\/tiketilo.html$/.test(window.location.pathname)) window.location.replace("tiketilo.html");"#), "{js}");
        assert!(js.contains("location.protocol === 'https:' && location.hostname !== 'tauri.localhost'"), "{js}");
        // remotely: IPC only to one command, and the fallback is navigation to the exit address
        assert!(js.contains("inv('tiketilo_wyjdz')"), "{js}");
        assert!(js.contains(&format!("window.location.href = {EXIT_URL:?}")), "{js}");
        assert!(!js.contains("tikety_"), "zdalna strona nie dostaje innych komend: {js}");
        // layout mode and app marker only on the local page (the remote page has its own ?ui=deck)
        let remote_part = &js[js.find("window.tiketilo = window.tiketilo").unwrap()..];
        assert!(!remote_part.contains("__DIKTILO_APP__"));
    }

    #[test]
    fn handoff_script_embeds_data_only_as_json_literals() {
        let h = Handoff::new("konsole", r#"tytuł "</script>" \ ' ` ${x}"#, "linia 1\nlinia 2 \"cytat\" \\ koniec", 5);
        let js = handoff_script(&h);
        assert!(js.contains(r#""konsole""#), "{js}");
        assert!(js.contains(r#""tytuł \"</script>\" \\ ' ` ${x}""#), "{js}");
        assert!(js.contains(r#""linia 1\nlinia 2 \"cytat\" \\ koniec""#), "{js}");
        // order: first the focused window, then the text; waits for the page to be ready
        let (k, t) = (js.find("t.ustawKlase(klasa, tytul)").unwrap(), js.find("t.dopiszTekst(tekst, false)").unwrap());
        assert!(k < t);
        assert!(js.contains("t.gotowy === true"));
        // empty text and empty class: the page gets empty literals and calls nothing (the script handles it)
        let empty = handoff_script(&Handoff::new("", "", "", 1));
        assert!(empty.contains(r#"("", "", "")"#) || empty.ends_with(r#"})("", "", "");"#), "{empty}");
    }

    #[test]
    fn dictation_and_status_scripts_escape_their_payload() {
        let js = dictation_script("a\"b\nc", true);
        assert_eq!(js, r#"if (window.tiketilo && typeof window.tiketilo.dopiszTekst === 'function') window.tiketilo.dopiszTekst("a\"b\nc", true);"#);
        assert!(dictation_script("x", false).ends_with(r#"dopiszTekst("x", false);"#));
        let st = status_script("blad", 3, "nie można się połączyć", "deck-host.example.ts.net:10011");
        assert!(st.starts_with("if (typeof window.tiketiloStatus === 'function') window.tiketiloStatus({"), "{st}");
        assert!(st.contains(r#""proba":3"#) && st.contains(r#""stan":"blad""#), "{st}");
        assert_eq!(host_of(ALLOWED), "deck-host.example.ts.net:10011");
        assert_eq!(host_of("nie adres"), "");
    }

    #[test]
    fn navigation_allows_only_the_app_the_configured_site_and_the_exit() {
        for ok in [
            "tauri://localhost/tiketilo.html",
            "tauri://localhost/index.html",
            "tauri://localhost",
            "about:blank",
            "https://deck-host.example.ts.net:10011/",
            "https://deck-host.example.ts.net:10011/?ui=deck&klasa=konsole",
        ] {
            assert_eq!(navigation(ok, ALLOWED), Nav::Allow, "{ok}");
        }
        assert_eq!(navigation(EXIT_URL, ALLOWED), Nav::Exit);
        for bad in [
            "https://zly.example/",
            "https://deck-host.example.ts.net:10012/",
            "https://deck-host.example.ts.net/",
            "http://deck-host.example.ts.net:10011/",
            "tauri://localhost.zly.example/",
            "tauri://zly/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>1</script>",
            "diktilo-exit://inne",
            "ftp://deck-host.example.ts.net:10011/",
            "",
        ] {
            assert_eq!(navigation(bad, ALLOWED), Nav::Block, "{bad}");
        }
        // a wrong address in the config opens nothing beyond the app's pages
        assert_eq!(navigation("https://zly.example/", "to nie adres"), Nav::Block);
        assert_eq!(navigation("tauri://localhost/tiketilo.html", "to nie adres"), Nav::Allow);
        assert!(remote_caller_allowed("https://deck-host.example.ts.net:10011/x", ALLOWED));
        assert!(!remote_caller_allowed("tauri://localhost/tiketilo.html", ALLOWED));
        assert!(!remote_caller_allowed("https://zly.example/", ALLOWED));
    }

    #[test]
    fn view_tap_needs_a_short_press_of_view_alone() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut v = ViewTap::default();
        // an ordinary tap
        assert!(!v.feed(&press(BTN_VIEW, true, &[BTN_VIEW], ms(0)), ms(0)));
        assert!(v.feed(&press(BTN_VIEW, false, &[], ms(150)), ms(150)));
        // a hold that is too long
        assert!(!v.feed(&press(BTN_VIEW, true, &[BTN_VIEW], ms(1000)), ms(1000)));
        assert!(!v.feed(&press(BTN_VIEW, false, &[], ms(1000) + TAP_MAX + Duration::from_millis(1)), ms(1000) + TAP_MAX + Duration::from_millis(1)));
        // chord: View + ≡ (in any order) is not a tap
        assert!(!v.feed(&press(BTN_VIEW, true, &[BTN_VIEW], ms(2000)), ms(2000)));
        assert!(!v.feed(&press(315, true, &[BTN_VIEW, 315], ms(2050)), ms(2050)));
        assert!(!v.feed(&press(315, false, &[BTN_VIEW], ms(2100)), ms(2100)));
        assert!(!v.feed(&press(BTN_VIEW, false, &[], ms(2150)), ms(2150)));
        assert!(!v.feed(&press(315, true, &[315], ms(3000)), ms(3000)));
        assert!(!v.feed(&press(BTN_VIEW, true, &[315, BTN_VIEW], ms(3020)), ms(3020)));
        assert!(!v.feed(&press(BTN_VIEW, false, &[315], ms(3100)), ms(3100)));
        assert!(!v.feed(&press(315, false, &[], ms(3200)), ms(3200)));
        // after a chord the next tap works again
        assert!(!v.feed(&press(BTN_VIEW, true, &[BTN_VIEW], ms(4000)), ms(4000)));
        assert!(v.feed(&press(BTN_VIEW, false, &[], ms(4100)), ms(4100)));
        // a release without a press (a lost event) is not a tap
        assert!(!v.feed(&press(BTN_VIEW, false, &[], ms(5000)), ms(5000)));
    }
}
