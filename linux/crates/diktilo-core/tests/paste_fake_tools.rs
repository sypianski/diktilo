//! TASK-42: paste tests with fake tools (sh scripts recording argv and stdin).
//! The environment and the tool directory are passed explicitly — the tests do not touch process variables.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use diktilo_core::paste::{PasteMode, PasteShortcut, PasteStep, Paster};

const NASTY: &str = "Zażółć \"gęślą\" 'jaźń' $HOME `x` \\n\nlinia 2\n😀 -- -n *";

struct Fake {
    dir: PathBuf,
}

#[derive(Debug)]
struct Call {
    tool: String,
    argv: Vec<String>,
    stdin: String,
}

impl Fake {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("diktilo-paste-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("calls")).unwrap();
        Fake { dir }
    }

    /// Installs a fake tool that exits with the code `exit_code`.
    fn tool(&self, name: &str, exit_code: i32) {
        let calls = self.dir.join("calls");
        let script = format!(
            "#!/bin/sh\nf=\"{}/$(date +%s%N)-{name}\"\nprintf '%s\\0' \"$@\" > \"$f.argv\"\ncat > \"$f.stdin\"\nexit {exit_code}\n",
            calls.display()
        );
        let p = self.dir.join("bin").join(name);
        std::fs::write(&p, script).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Installs a tool that hangs for 60 s (B6). `exec`, so that `kill`
    /// hits `sleep` rather than leaving an orphaned child.
    fn hanging_tool(&self, name: &str) {
        let p = self.dir.join("bin").join(name);
        std::fs::write(&p, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn paster(&self, env: &[(&str, &str)], mode: PasteMode, sc: PasteShortcut) -> Paster {
        let env: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        Paster::new(mode, sc, env, vec![self.dir.join("bin")])
    }

    fn calls(&self) -> Vec<Call> {
        let mut names: Vec<_> = std::fs::read_dir(self.dir.join("calls"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "argv"))
            .collect();
        names.sort();
        names.iter().map(|p| read_call(p)).collect()
    }
}

fn read_call(argv_path: &Path) -> Call {
    let stem = argv_path.file_stem().unwrap().to_string_lossy().to_string();
    let tool = stem.split_once('-').unwrap().1.to_owned();
    let raw = std::fs::read(argv_path).unwrap();
    let mut argv: Vec<String> = raw
        .split(|b| *b == 0)
        .map(|s| String::from_utf8(s.to_vec()).unwrap())
        .collect();
    argv.pop(); // trailing NUL
    let stdin = std::fs::read_to_string(argv_path.with_extension("stdin")).unwrap();
    Call { tool, argv, stdin }
}

const WL: &[(&str, &str)] = &[("XDG_SESSION_TYPE", "wayland")];
const X11: &[(&str, &str)] = &[("XDG_SESSION_TYPE", "x11"), ("DISPLAY", ":0")];

#[tokio::test]
async fn wayland_clipboard_first_then_wtype_exact_text() {
    let f = Fake::new("wl-type");
    for t in ["wl-copy", "wtype", "ydotool"] {
        f.tool(t, 0);
    }
    let o = f
        .paster(WL, PasteMode::Type, PasteShortcut::CtrlV)
        .paste(NASTY)
        .await
        .unwrap();
    assert!(o.clipboard && o.pasted_with == Some("wtype") && o.failures.is_empty());
    let c = f.calls();
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!(c[0].tool, "wl-copy", "schowek musi być pierwszy");
    assert_eq!(c[0].stdin, NASTY);
    assert_eq!(c[1].tool, "wtype");
    assert_eq!(c[1].argv, vec!["--".to_string(), NASTY.to_string()]);
}

#[tokio::test]
async fn wtype_failure_falls_back_to_ydotool_clipboard_kept() {
    let f = Fake::new("wl-fallback");
    f.tool("wl-copy", 0);
    f.tool("wtype", 1);
    f.tool("ydotool", 0);
    let o = f
        .paster(WL, PasteMode::Type, PasteShortcut::CtrlV)
        .paste(NASTY)
        .await
        .unwrap();
    assert!(o.clipboard);
    assert_eq!(o.pasted_with, Some("ydotool"));
    assert_eq!(o.failures.len(), 1);
    assert_eq!(o.failures[0].tool, Some("wtype"));
    assert_eq!(o.failures[0].step, PasteStep::Paste);
    let c = f.calls();
    assert_eq!(
        c.iter().map(|c| c.tool.as_str()).collect::<Vec<_>>(),
        ["wl-copy", "wtype", "ydotool"]
    );
    assert_eq!(c[2].argv, ["type", "--file", "-"]);
    assert_eq!(c[2].stdin, NASTY);
}

#[tokio::test]
async fn no_paste_tool_gives_clipboard_only_outcome() {
    let f = Fake::new("clip-only-outcome");
    f.tool("wl-copy", 0);
    let o = f
        .paster(WL, PasteMode::Type, PasteShortcut::CtrlV)
        .paste("abc")
        .await
        .unwrap();
    assert!(o.clipboard && o.clipboard_only() && o.pasted_with.is_none());
    assert_eq!(o.failures.len(), 1);
    assert_eq!(o.failures[0].tool, None);
    assert_eq!(o.failures[0].step, PasteStep::Paste);
}

#[tokio::test]
async fn clipboard_only_mode_never_types() {
    let f = Fake::new("mode-clip");
    for t in ["wl-copy", "wtype", "ydotool"] {
        f.tool(t, 0);
    }
    let o = f
        .paster(WL, PasteMode::ClipboardOnly, PasteShortcut::CtrlV)
        .paste("abc")
        .await
        .unwrap();
    assert!(o.clipboard_only() && o.failures.is_empty());
    let c = f.calls();
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].tool, "wl-copy");
}

#[tokio::test]
async fn nothing_available_is_error_not_panic() {
    let f = Fake::new("nothing");
    let err = f
        .paster(WL, PasteMode::Type, PasteShortcut::CtrlV)
        .paste("abc")
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("schowek") && msg.contains("wklejenie"),
        "{msg}"
    );
    assert!(f.calls().is_empty());
}

#[tokio::test]
async fn clipboard_failure_does_not_block_typing() {
    let f = Fake::new("clip-fail");
    f.tool("wl-copy", 1);
    f.tool("wtype", 0);
    let o = f
        .paster(WL, PasteMode::Type, PasteShortcut::CtrlV)
        .paste("abc")
        .await
        .unwrap();
    assert!(!o.clipboard && o.pasted_with == Some("wtype"));
    assert_eq!(o.failures[0].step, PasteStep::Clipboard);
}

#[tokio::test]
async fn x11_xclip_then_xdotool_type_via_stdin() {
    let f = Fake::new("x11-type");
    for t in ["xclip", "xsel", "xdotool", "wl-copy", "wtype"] {
        f.tool(t, 0);
    }
    let o = f
        .paster(X11, PasteMode::Type, PasteShortcut::CtrlV)
        .paste(NASTY)
        .await
        .unwrap();
    assert!(o.clipboard && o.pasted_with == Some("xdotool"));
    let c = f.calls();
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!(c[0].tool, "xclip");
    assert_eq!(c[0].argv, ["-selection", "clipboard"]);
    assert_eq!(c[0].stdin, NASTY);
    assert_eq!(c[1].tool, "xdotool");
    assert_eq!(c[1].argv, ["type", "--clearmodifiers", "--file", "-"]);
    assert_eq!(c[1].stdin, NASTY);
}

#[tokio::test]
async fn x11_xsel_fallback_and_ctrl_shift_v() {
    let f = Fake::new("x11-xsel");
    f.tool("xclip", 1);
    f.tool("xsel", 0);
    f.tool("xdotool", 0);
    let o = f
        .paster(X11, PasteMode::CtrlV, PasteShortcut::CtrlShiftV)
        .paste("abc")
        .await
        .unwrap();
    assert_eq!(o.clipboard_tool, Some("xsel"));
    let c = f.calls();
    assert_eq!(
        c.iter().map(|c| c.tool.as_str()).collect::<Vec<_>>(),
        ["xclip", "xsel", "xdotool"]
    );
    assert_eq!(c[1].argv, ["-ib"]);
    assert_eq!(c[2].argv, ["key", "--clearmodifiers", "ctrl+shift+v"]);
}

#[tokio::test]
async fn wayland_ctrl_v_uses_wtype_keys_and_ydotool_codes() {
    let f = Fake::new("wl-ctrlv");
    f.tool("wl-copy", 0);
    f.tool("wtype", 0);
    f.paster(WL, PasteMode::CtrlV, PasteShortcut::CtrlV)
        .paste("abc")
        .await
        .unwrap();
    assert_eq!(f.calls()[1].argv, ["-M", "ctrl", "-k", "v", "-m", "ctrl"]);

    let f = Fake::new("wl-ctrlv-ydo");
    f.tool("wl-copy", 0);
    f.tool("ydotool", 0);
    f.paster(WL, PasteMode::CtrlV, PasteShortcut::CtrlV)
        .paste("abc")
        .await
        .unwrap();
    assert_eq!(f.calls()[1].argv, ["key", "29:1", "47:1", "47:0", "29:0"]);
}

#[tokio::test]
async fn long_text_passes_through_intact() {
    let f = Fake::new("long");
    f.tool("wl-copy", 0);
    f.tool("wtype", 0);
    let text = "Zażółć gęślą jaźń 😀\n".repeat(12_000); // ~300 KB
    let o = f
        .paster(WL, PasteMode::Type, PasteShortcut::CtrlV)
        .paste(&text)
        .await
        .unwrap();
    assert!(o.clipboard && o.pasted_with == Some("wtype"));
    let c = f.calls();
    assert_eq!(c[0].stdin, text);
    let typed: String = c[1..].iter().map(|c| c.argv[1].as_str()).collect();
    assert!(c.len() > 2, "wtype powinien dostać kilka kawałków");
    assert_eq!(typed, text);
}

/// B6 + TASK-101: a hung typing tool must not block pasting forever — after the limit it is killed and the clipboard
/// stays set. It may have typed a part of the text, so no other tool types the whole text again.
#[tokio::test]
async fn hanging_wtype_times_out_clipboard_kept_ydotool_not_tried() {
    let f = Fake::new("hang");
    f.tool("wl-copy", 0);
    f.hanging_tool("wtype");
    f.tool("ydotool", 0);
    let t0 = std::time::Instant::now();
    let o = f
        .paster(WL, PasteMode::Type, PasteShortcut::CtrlV)
        .with_timeout(std::time::Duration::from_millis(300))
        .paste(NASTY)
        .await
        .unwrap();
    assert!(t0.elapsed() < std::time::Duration::from_secs(10), "trwało {:?}", t0.elapsed());
    assert!(o.clipboard && o.partial && o.pasted_with.is_none(), "{o:?}");
    assert_eq!(o.failures.len(), 1, "{:?}", o.failures);
    assert_eq!(o.failures[0].tool, Some("wtype"));
    assert!(o.failures[0].error.contains("timeout"), "{:?}", o.failures);
    let c = f.calls();
    assert_eq!(c.iter().map(|c| c.tool.as_str()).collect::<Vec<_>>(), ["wl-copy"]);
}

/// TASK-101: a tool that types slower than the base limit finishes a long text.
#[tokio::test]
async fn long_text_gets_more_time_than_the_base_limit() {
    let f = Fake::new("slow");
    f.tool("xclip", 0);
    let p = f.dir.join("bin/xdotool");
    std::fs::write(&p, "#!/bin/sh\ncat > /dev/null\nsleep 1\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    let paster = f
        .paster(X11, PasteMode::Type, PasteShortcut::CtrlV)
        .with_timeout(std::time::Duration::from_millis(200));
    let o = paster.paste(&"a".repeat(1_000)).await.unwrap();
    assert_eq!(o.pasted_with, Some("xdotool"), "{o:?}");
    let o = paster.paste("krótki").await.unwrap();
    assert!(o.pasted_with.is_none() && o.partial, "{o:?}");
}

/// TASK-101: `wtype` gets a long text in pieces; when a later piece fails, the beginning is already in the window.
#[tokio::test]
async fn failure_after_the_first_piece_does_not_start_over_with_another_tool() {
    let f = Fake::new("piece");
    f.tool("wl-copy", 0);
    f.tool("ydotool", 0);
    let p = f.dir.join("bin/wtype");
    let mark = f.dir.join("first");
    std::fs::write(&p, format!("#!/bin/sh\n[ -e '{0}' ] && exit 1\n: > '{0}'\n", mark.display())).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    let o = f
        .paster(WL, PasteMode::Type, PasteShortcut::CtrlV)
        .paste(&"a".repeat(100_000))
        .await
        .unwrap();
    assert!(o.clipboard && o.partial && o.pasted_with.is_none(), "{o:?}");
    assert!(f.calls().iter().all(|c| c.tool != "ydotool"));
}

/// B6: when the only paste tool hangs, the result is `Ok` with the clipboard alone
/// (ClipboardOnly-like), not a hang.
#[tokio::test]
async fn hanging_only_paste_tool_yields_clipboard_outcome() {
    let f = Fake::new("hang-only");
    f.tool("wl-copy", 0);
    f.hanging_tool("wtype");
    let o = f
        .paster(WL, PasteMode::Type, PasteShortcut::CtrlV)
        .with_timeout(std::time::Duration::from_millis(400))
        .paste("x")
        .await
        .unwrap();
    assert!(o.clipboard && o.pasted_with.is_none());
    assert!(o.failures.iter().any(|x| x.error.contains("timeout")));
}
