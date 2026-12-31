//! Tauri window layer for `diktilo-core` — no dependency on Tauri/WebKit (TASK-55).
//!
//! `src-tauri/` is a thin shell: every `invoke` from the WebView goes to
//! [`GuiCore::dispatch`], and core events pass through [`events::pump`] and are
//! emitted under the names `ui/js/bridge.js` expects (`state`, `live_text`, `level`,
//! `result`, `error`). This way the whole window contract is tested on the VPS without a window.
//!
//! - [`commands`]: command dispatcher (serde arguments, JSON responses, `CommandError`),
//! - [`events`]: mapping `Event` → (name, payload), state tracking, synthetic `idle`,
//! - [`daemon`]: push-to-talk daemon in the window's background (like `diktilo run`, with a fallback for a missing shortcut),
//! - [`fidbek_window`]: feedback with a window (`fidbek_*` commands, when to show the form),
//! - [`service`]: the window as the interface of the `diktilo` service (state, start via systemd, ctl, applying changes),
//! - [`single_instance`]: a single window instance (lock + Unix socket "show window"),
//! - [`tikety`], [`tiketilo`]: the Tikety (tickets) app and the tiketilo window (separate processes of the same binary),
//! - [`window`]: geometry of the recording panel.

pub mod commands;
pub mod daemon;
pub mod events;
pub mod fidbek_window;
pub mod service;
pub mod single_instance;
pub mod tikety;
pub mod tiketilo;
pub mod window;

include!("command_names.rs");

pub use commands::{GuiCore, UNSUPPORTED_COMMANDS};
pub use events::{map_event, GuiEvent, EVENT_NAMES};
