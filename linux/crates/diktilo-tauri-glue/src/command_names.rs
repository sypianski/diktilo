// Single source of truth for the window command names (TASK-55). A dependency-free file — constants only —
// because `src-tauri/build.rs` also includes it (`include!`) to generate the ACL permissions
// `allow-<command>` (tauri_build::AppManifest::commands). Names 1:1 with `ui/js/bridge.js`.

/// Commands handled by the dispatcher ([`crate::GuiCore::dispatch`]).
pub const COMMANDS: &[&str] = &[
    "get_config",
    "set_config",
    "list_modes",
    "add_mode",
    "update_mode",
    "remove_mode",
    "set_default_mode",
    "list_targets",
    "add_target",
    "update_target",
    "remove_target",
    "history_list",
    "history_search",
    "history_count",
    "history_delete",
    "start_recording",
    "stop_recording",
    "cancel_recording",
    "get_state",
    // TASK-80: the window theme on the Deck follows the terminal background (Konsole profile set by sunilo)
    "terminal_theme",
    // TASK-65.1: window as the interface of the diktilo.service service
    "get_service",
    "start_service",
    // feedback with a window: form with a text field and a screenshot toggle
    "fidbek_pending",
    "fidbek_send",
    "fidbek_reply",
    "fidbek_approve",
    "fidbek_dismiss",
    "fidbek_close",
    // TASK-86: Tickets app — reviewing and fixing tickets from feedback (`diktilo-okno --tikety`)
    "tikety_lista",
    "tikety_odswiez",
    "tikety_odpowiedz",
    "tikety_zatwierdz",
    "tikety_popraw",
    "tikety_odrzuc",
    "tikety_anuluj",
    "tikety_zrzut",
    "tikety_puls",
    "tikety_wyjdz",
    // TASK-13: tiketilo window (`diktilo-okno --tiketilo`) — the only command available to the remote page (capability `tiketilo-remote`)
    "tiketilo_wyjdz",
];

/// Commands that may be called EXCLUSIVELY by the remote page of the tiketilo window (capability from `remote.urls`); the local capability
/// `main` does not grant them, and `bridge.js` does not use them.
#[allow(dead_code)] // build.rs includes this file and does not use this list
pub const REMOTE_COMMANDS: &[&str] = &["tiketilo_wyjdz"];
