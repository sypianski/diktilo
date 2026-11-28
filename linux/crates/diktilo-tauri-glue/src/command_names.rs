// Jedno źródło prawdy nazw komend okna (TASK-55). Plik bez zależności — same stałe —
// bo dołącza go też `src-tauri/build.rs` (`include!`) do wygenerowania uprawnień ACL
// `allow-<komenda>` (tauri_build::AppManifest::commands). Nazwy 1:1 z `ui/js/bridge.js`.

/// Komendy obsługiwane przez dyspozytor ([`crate::GuiCore::dispatch`]).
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
    // TASK-80: motyw okna na Decku idzie za tłem terminala (profil Konsole ustawiany przez sunilo)
    "terminal_theme",
    // TASK-65.1: okno jako interfejs usługi diktilo.service
    "get_service",
    "start_service",
    // fidbek z oknem: formularz z polem tekstowym i przełącznikiem zrzutu
    "fidbek_pending",
    "fidbek_send",
    "fidbek_reply",
    "fidbek_approve",
    "fidbek_dismiss",
    "fidbek_close",
    // TASK-86: aplikacja Tikety — przegląd i poprawianie tiketów z fidbeku (`diktilo-okno --tikety`)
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
];
