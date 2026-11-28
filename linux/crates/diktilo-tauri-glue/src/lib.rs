//! Warstwa okna Tauri dla `diktilo-core` — bez zależności od Tauri/WebKit (TASK-55).
//!
//! `src-tauri/` to cienka powłoka: każde `invoke` z WebView trafia do
//! [`GuiCore::dispatch`], a zdarzenia rdzenia przechodzą przez [`events::pump`] i są
//! emitowane pod nazwami, których oczekuje `ui/js/bridge.js` (`state`, `live_text`, `level`,
//! `result`, `error`). Dzięki temu cały kontrakt okna jest testowany na VPS bez okna.
//!
//! - [`commands`]: dyspozytor komend (argumenty serde, odpowiedzi JSON, `CommandError`),
//! - [`events`]: mapowanie `Event` → (nazwa, payload), śledzenie stanu, syntetyczne `idle`,
//! - [`daemon`]: demon push-to-talk w tle okna (jak `diktilo run`, z awaryjnym brakiem skrótu),
//! - [`fidbek_window`]: fidbek z oknem (komendy `fidbek_*`, kiedy pokazać formularz),
//! - [`service`]: okno jako interfejs usługi `diktilo` (stan, start przez systemd, ctl, stosowanie zmian),
//! - [`single_instance`]: jedna instancja okna (blokada + gniazdo uniksowe „pokaż okno”),
//! - [`window`]: geometria panelu nagrywania.

pub mod commands;
pub mod daemon;
pub mod events;
pub mod fidbek_window;
pub mod service;
pub mod single_instance;
pub mod tikety;
pub mod window;

include!("command_names.rs");

pub use commands::{GuiCore, UNSUPPORTED_COMMANDS};
pub use events::{map_event, GuiEvent, EVENT_NAMES};
