// Uprawnienia ACL dla komend okna: `allow-<komenda>` generowane z TEJ SAMEJ listy, której
// używa dyspozytor (`diktilo-tauri-glue/src/command_names.rs`). Z manifestem aplikacji Tauri
// sprawdza ACL także dla komend aplikacji — komenda bez wpisu w capabilities/ jest odrzucana.
include!("../crates/diktilo-tauri-glue/src/command_names.rs");

fn main() {
    println!("cargo:rerun-if-changed=../crates/diktilo-tauri-glue/src/command_names.rs");
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("tauri-build: błąd konfiguracji okna");
}
