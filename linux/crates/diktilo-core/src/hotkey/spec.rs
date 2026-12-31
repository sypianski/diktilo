//! Parser of a shortcut description from `config.hotkey` ("F9", "Ctrl+Alt+Space", "Super+D", "KEY_F9",
//! "RightCtrl") → the key's evdev code + a set of modifiers, and `preferred_trigger`
//! in the XDG shortcuts specification format ("CTRL+ALT+space") for the portal.
//!
//! Rule: the last component is the key, earlier ones are modifiers (Ctrl/Control,
//! Alt, Shift, Super/Meta/Win/Logo). Case and spaces around `+` are ignored,
//! the `KEY_` prefix is stripped (names as in `linux/input-event-codes.h`).

use std::fmt;

use crate::error::{Error, Result};

/// evdev codes of the modifiers (left, right).
pub const CTRL_CODES: [u16; 2] = [29, 97];
pub const ALT_CODES: [u16; 2] = [56, 100];
pub const SHIFT_CODES: [u16; 2] = [42, 54];
pub const SUPER_CODES: [u16; 2] = [125, 126];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_: bool,
}

impl Modifiers {
    pub fn is_empty(&self) -> bool {
        !(self.ctrl || self.alt || self.shift || self.super_)
    }
}

/// A parsed shortcut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: Modifiers,
    /// evdev code of the main key (`KEY_*`).
    pub key_code: u16,
    /// XKB keysym name of the main key (for `preferred_trigger`).
    pub xkb_name: &'static str,
    /// Canonical name (for logs / the description in the portal).
    pub key_name: &'static str,
}

impl HotkeySpec {
    pub fn parse(s: &str) -> Result<Self> {
        let parts: Vec<&str> = s.split('+').map(str::trim).collect();
        if parts.iter().any(|p| p.is_empty()) {
            return Err(Error::Config(format!(
                "hotkey: pusty człon w „{s}” (przykład: \"Ctrl+Alt+Space\")"
            )));
        }
        let (key_part, mod_parts) = parts.split_last().expect("split zawsze daje ≥1 człon");
        let mut modifiers = Modifiers::default();
        for m in mod_parts {
            let flag = match normalize(m).as_str() {
                "CTRL" | "CONTROL" => &mut modifiers.ctrl,
                "ALT" => &mut modifiers.alt,
                "SHIFT" => &mut modifiers.shift,
                "SUPER" | "META" | "WIN" | "LOGO" => &mut modifiers.super_,
                _ => {
                    return Err(Error::Config(format!(
                        "hotkey: „{m}” nie jest modyfikatorem (Ctrl, Alt, Shift, Super)"
                    )))
                }
            };
            if *flag {
                return Err(Error::Config(format!(
                    "hotkey: powtórzony modyfikator „{m}”"
                )));
            }
            *flag = true;
        }
        let key = lookup_key(key_part).ok_or_else(|| {
            Error::Config(format!(
                "hotkey: nieznany klawisz „{key_part}” (np. F9, Space, A, KEY_F9, RightCtrl)"
            ))
        })?;
        Ok(Self {
            modifiers,
            key_code: key.code,
            xkb_name: key.xkb,
            key_name: key.name,
        })
    }

    /// `preferred_trigger` per the XDG shortcuts specification: modifiers `CTRL`, `ALT`,
    /// `SHIFT`, `LOGO` + the keysym name, joined with `+`.
    pub fn xdg_trigger(&self) -> String {
        let mut out = String::new();
        for (on, name) in [
            (self.modifiers.ctrl, "CTRL"),
            (self.modifiers.alt, "ALT"),
            (self.modifiers.shift, "SHIFT"),
            (self.modifiers.super_, "LOGO"),
        ] {
            if on {
                out.push_str(name);
                out.push('+');
            }
        }
        out.push_str(self.xkb_name);
        out
    }

    /// Whether the evdev code is a modifier (either side).
    pub fn is_modifier_code(code: u16) -> bool {
        CTRL_CODES
            .iter()
            .chain(&ALT_CODES)
            .chain(&SHIFT_CODES)
            .chain(&SUPER_CODES)
            .any(|c| *c == code)
    }
}

impl fmt::Display for HotkeySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [
            (self.modifiers.ctrl, "Ctrl"),
            (self.modifiers.alt, "Alt"),
            (self.modifiers.shift, "Shift"),
            (self.modifiers.super_, "Super"),
        ] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(self.key_name)
    }
}

/// Uppercase, without `KEY_`, without `_`/`-`/spaces ("Page_Up" == "PAGEUP").
fn normalize(s: &str) -> String {
    let up = s.trim().to_ascii_uppercase();
    let up = up.strip_prefix("KEY_").unwrap_or(&up);
    up.chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .collect()
}

struct KeyDef {
    /// Names after [`normalize`] (the first = canonical).
    names: &'static [&'static str],
    name: &'static str,
    code: u16,
    xkb: &'static str,
}

macro_rules! keys {
    ($( [$($n:literal),+] => $code:literal, $xkb:literal; )*) => {
        &[ $( KeyDef { names: &[$($n),+], name: keys!(@first $($n),+), code: $code, xkb: $xkb } ),* ]
    };
    (@first $f:literal $(, $r:literal)*) => { $f };
}

/// Table of names → `linux/input-event-codes.h` codes + XKB keysyms.
static KEYS: &[KeyDef] = keys! {
    ["ESC", "ESCAPE"] => 1, "Escape";
    ["1"] => 2, "1"; ["2"] => 3, "2"; ["3"] => 4, "3"; ["4"] => 5, "4"; ["5"] => 6, "5";
    ["6"] => 7, "6"; ["7"] => 8, "7"; ["8"] => 9, "8"; ["9"] => 10, "9"; ["0"] => 11, "0";
    ["MINUS"] => 12, "minus"; ["EQUAL"] => 13, "equal";
    ["BACKSPACE"] => 14, "BackSpace"; ["TAB"] => 15, "Tab";
    ["Q"] => 16, "q"; ["W"] => 17, "w"; ["E"] => 18, "e"; ["R"] => 19, "r"; ["T"] => 20, "t";
    ["Y"] => 21, "y"; ["U"] => 22, "u"; ["I"] => 23, "i"; ["O"] => 24, "o"; ["P"] => 25, "p";
    ["LEFTBRACE"] => 26, "bracketleft"; ["RIGHTBRACE"] => 27, "bracketright";
    ["ENTER", "RETURN"] => 28, "Return";
    ["LEFTCTRL"] => 29, "Control_L";
    ["A"] => 30, "a"; ["S"] => 31, "s"; ["D"] => 32, "d"; ["F"] => 33, "f"; ["G"] => 34, "g";
    ["H"] => 35, "h"; ["J"] => 36, "j"; ["K"] => 37, "k"; ["L"] => 38, "l";
    ["SEMICOLON"] => 39, "semicolon"; ["APOSTROPHE"] => 40, "apostrophe"; ["GRAVE"] => 41, "grave";
    ["LEFTSHIFT"] => 42, "Shift_L"; ["BACKSLASH"] => 43, "backslash";
    ["Z"] => 44, "z"; ["X"] => 45, "x"; ["C"] => 46, "c"; ["V"] => 47, "v"; ["B"] => 48, "b";
    ["N"] => 49, "n"; ["M"] => 50, "m";
    ["COMMA"] => 51, "comma"; ["DOT", "PERIOD"] => 52, "period"; ["SLASH"] => 53, "slash";
    ["RIGHTSHIFT"] => 54, "Shift_R"; ["LEFTALT"] => 56, "Alt_L"; ["SPACE"] => 57, "space";
    ["CAPSLOCK"] => 58, "Caps_Lock";
    ["F1"] => 59, "F1"; ["F2"] => 60, "F2"; ["F3"] => 61, "F3"; ["F4"] => 62, "F4";
    ["F5"] => 63, "F5"; ["F6"] => 64, "F6"; ["F7"] => 65, "F7"; ["F8"] => 66, "F8";
    ["F9"] => 67, "F9"; ["F10"] => 68, "F10";
    ["NUMLOCK"] => 69, "Num_Lock"; ["SCROLLLOCK"] => 70, "Scroll_Lock";
    ["F11"] => 87, "F11"; ["F12"] => 88, "F12";
    ["RIGHTCTRL"] => 97, "Control_R"; ["SYSRQ", "PRINT", "PRINTSCREEN"] => 99, "Print";
    ["RIGHTALT", "ALTGR"] => 100, "Alt_R";
    ["HOME"] => 102, "Home"; ["UP"] => 103, "Up"; ["PAGEUP", "PRIOR"] => 104, "Page_Up";
    ["LEFT"] => 105, "Left"; ["RIGHT"] => 106, "Right"; ["END"] => 107, "End";
    ["DOWN"] => 108, "Down"; ["PAGEDOWN", "NEXT"] => 109, "Page_Down";
    ["INSERT"] => 110, "Insert"; ["DELETE", "DEL"] => 111, "Delete";
    ["PAUSE"] => 119, "Pause";
    ["LEFTMETA", "LEFTSUPER"] => 125, "Super_L"; ["RIGHTMETA", "RIGHTSUPER"] => 126, "Super_R";
    ["COMPOSE", "MENU"] => 127, "Menu";
    ["F13"] => 183, "F13"; ["F14"] => 184, "F14"; ["F15"] => 185, "F15"; ["F16"] => 186, "F16";
    ["F17"] => 187, "F17"; ["F18"] => 188, "F18"; ["F19"] => 189, "F19"; ["F20"] => 190, "F20";
    ["F21"] => 191, "F21"; ["F22"] => 192, "F22"; ["F23"] => 193, "F23"; ["F24"] => 194, "F24";
};

fn lookup_key(s: &str) -> Option<&'static KeyDef> {
    let n = normalize(s);
    KEYS.iter().find(|k| k.names.contains(&n.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_unique_names_and_codes() {
        let mut names = std::collections::HashSet::new();
        let mut codes = std::collections::HashSet::new();
        for k in KEYS {
            assert!(codes.insert(k.code), "kod {} powtórzony", k.code);
            for n in k.names {
                assert!(names.insert(*n), "nazwa {n} powtórzona");
            }
        }
    }
}
