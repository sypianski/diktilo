// ACL permissions for the window commands: `allow-<command>` generated from the SAME list that
// the dispatcher uses (`diktilo-tauri-glue/src/command_names.rs`). With an app manifest Tauri
// checks the ACL for app commands too — a command with no entry in capabilities/ is rejected.
include!("../crates/diktilo-tauri-glue/src/command_names.rs");

fn main() {
    println!("cargo:rerun-if-changed=../crates/diktilo-tauri-glue/src/command_names.rs");
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("tauri-build: błąd konfiguracji okna");
}
