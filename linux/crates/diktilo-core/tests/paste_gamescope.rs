//! TASK-50: the `xdotool_gamescope` backend on fake tools (xprop, xdotool, xclip):
//! display selection by `GAMESCOPE_FOCUSED_APP`, exact text via stdin, order
//! clipboard → typing, skipping windows from the "do not type" list.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use diktilo_core::paste::{PasteMode, PasteShortcut, Paster};

const NASTY: &str = "Zażółć \"gęślą\" 'jaźń' $HOME `x` \\n\nlinia 2\n😀 -- -n *";

struct Fake {
    dir: PathBuf,
}

#[derive(Debug)]
struct Call {
    tool: String,
    argv: Vec<String>,
    stdin: String,
    display: String,
}

impl Fake {
    /// `xprop_out` = what `xprop -root GAMESCOPE_FOCUSED_APP` prints; `class` = window class.
    fn new(tag: &str, xprop_out: &str, class: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("diktilo-gs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("calls")).unwrap();
        std::fs::write(dir.join("xprop.out"), xprop_out).unwrap();
        std::fs::write(dir.join("class.txt"), class).unwrap();
        let f = Fake { dir };
        f.script(
            "xprop",
            &format!(
                "#!/bin/sh\nprintf '%s' \"$DISPLAY\" > \"{d}/xprop.display\"\ncat \"{d}/xprop.out\"\n",
                d = f.dir.display()
            ),
        );
        f.recorder("xclip");
        f.script(
            "xdotool",
            &format!(
                "#!/bin/sh\nd=\"{d}\"\nif [ \"$1\" = getwindowfocus ]; then printf '%s' \"$DISPLAY\" > \"$d/class.display\"; cat \"$d/class.txt\"; exit 0; fi\n\
                 f=\"$d/calls/$(date +%s%N)-xdotool\"\nprintf '%s\\0' \"$@\" > \"$f.argv\"\nprintf '%s' \"$DISPLAY\" > \"$f.display\"\ncat > \"$f.stdin\"\n",
                d = f.dir.display()
            ),
        );
        f
    }

    fn script(&self, name: &str, body: &str) {
        let p = self.dir.join("bin").join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn recorder(&self, name: &str) {
        self.script(
            name,
            &format!(
                "#!/bin/sh\nf=\"{}/calls/$(date +%s%N)-{name}\"\nprintf '%s\\0' \"$@\" > \"$f.argv\"\nprintf '%s' \"$DISPLAY\" > \"$f.display\"\ncat > \"$f.stdin\"\n",
                self.dir.display()
            ),
        );
    }

    fn paster(&self, extra_env: &[(&str, &str)]) -> Paster {
        let env: HashMap<String, String> = extra_env
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        Paster::new(
            PasteMode::XdotoolGamescope,
            PasteShortcut::CtrlV,
            env,
            vec![self.dir.join("bin")],
        )
    }

    fn calls(&self) -> Vec<Call> {
        let mut names: Vec<_> = std::fs::read_dir(self.dir.join("calls"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "argv"))
            .collect();
        names.sort();
        names
            .iter()
            .map(|p| {
                let stem = p.file_stem().unwrap().to_string_lossy().to_string();
                let raw = std::fs::read(p).unwrap();
                let mut argv: Vec<String> = raw
                    .split(|b| *b == 0)
                    .map(|s| String::from_utf8(s.to_vec()).unwrap())
                    .collect();
                argv.pop();
                Call {
                    tool: stem.split_once('-').unwrap().1.to_owned(),
                    argv,
                    stdin: std::fs::read_to_string(p.with_extension("stdin")).unwrap(),
                    display: std::fs::read_to_string(p.with_extension("display")).unwrap(),
                }
            })
            .collect()
    }
}

#[tokio::test]
async fn game_focus_types_on_display_1_clipboard_first_exact_text() {
    let f = Fake::new(
        "game",
        "GAMESCOPE_FOCUSED_APP(CARDINAL) = 1245620\n",
        "Eldenring.exe\n",
    );
    let o = f.paster(&[]).paste(NASTY).await.unwrap();
    assert!(o.clipboard && o.pasted_with == Some("xdotool"), "{o:?}");
    assert!(o.failures.is_empty(), "{o:?}");
    let c = f.calls();
    assert_eq!(c.len(), 2, "{c:?}");
    assert_eq!(c[0].tool, "xclip", "schowek musi być pierwszy");
    assert_eq!(c[0].stdin, NASTY);
    assert_eq!(c[0].display, ":1");
    assert_eq!(c[1].tool, "xdotool");
    assert_eq!(c[1].display, ":1");
    assert_eq!(
        c[1].argv,
        vec!["type", "--delay", "8", "--file", "-"],
        "tekst nie może trafić do argv"
    );
    assert_eq!(c[1].stdin, NASTY);
    // xprop is always queried on :0, the window class on the chosen display
    assert_eq!(
        std::fs::read_to_string(f.dir.join("xprop.display")).unwrap(),
        ":0"
    );
    assert_eq!(
        std::fs::read_to_string(f.dir.join("class.display")).unwrap(),
        ":1"
    );
}

#[tokio::test]
async fn steam_focus_and_unset_atom_use_display_0() {
    for (tag, out) in [
        ("steam", "GAMESCOPE_FOCUSED_APP(CARDINAL) = 769\n"),
        ("unset", "GAMESCOPE_FOCUSED_APP:  not found.\n"),
    ] {
        let f = Fake::new(tag, out, "steamwebhelper\n");
        let o = f.paster(&[]).paste("-n ala").await.unwrap();
        assert_eq!(o.pasted_with, Some("xdotool"), "{tag}: {o:?}");
        let c = f.calls();
        let t = c.iter().find(|c| c.tool == "xdotool").unwrap();
        assert_eq!(t.display, ":0", "{tag}");
        assert_eq!(
            t.stdin, "-n ala",
            "{tag}: tekst z myślnikiem nie jest opcją"
        );
        assert!(!t.argv.iter().any(|a| a.contains("ala")), "{tag}");
    }
}

#[tokio::test]
async fn no_type_class_is_skipped_but_clipboard_kept() {
    let f = Fake::new("mpv", "GAMESCOPE_FOCUSED_APP(CARDINAL) = 42\n", "mpv\n");
    let o = f.paster(&[]).paste("tekst").await.unwrap();
    assert!(o.clipboard);
    assert_eq!(o.pasted_with, None);
    assert!(o.clipboard_only());
    assert!(
        o.failure_summary().contains("mpv"),
        "{}",
        o.failure_summary()
    );
    assert!(f.calls().iter().all(|c| c.tool != "xdotool"));

    // overriding the list with the DIKTILO_NO_TYPE variable
    let f = Fake::new("mpv2", "GAMESCOPE_FOCUSED_APP(CARDINAL) = 42\n", "mpv\n");
    let o = f
        .paster(&[("DIKTILO_NO_TYPE", "inne")])
        .paste("tekst")
        .await
        .unwrap();
    assert_eq!(o.pasted_with, Some("xdotool"));
}

#[tokio::test]
async fn missing_xdotool_leaves_text_in_clipboard() {
    let f = Fake::new("noxdo", "GAMESCOPE_FOCUSED_APP(CARDINAL) = 42\n", "x\n");
    std::fs::remove_file(f.dir.join("bin/xdotool")).unwrap();
    let o = f.paster(&[]).paste("tekst").await.unwrap();
    assert!(o.clipboard && o.pasted_with.is_none());
    assert!(o.failure_summary().contains("xdotool"));
}
