use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");

    let mut windows_attrs = tauri_build::WindowsAttributes::new();
    let src_icon = PathBuf::from("icons/icon.ico");

    // MinGW windres mishandles non-ASCII parent paths (e.g. "Área de Trabalho"),
    // so stage the .ico into ASCII OUT_DIR when building.
    if src_icon.exists() {
        if let Ok(out_dir) = env::var("OUT_DIR") {
            let staged_icon = PathBuf::from(out_dir).join("icon.ico");
            if fs::copy(&src_icon, &staged_icon).is_ok() {
                windows_attrs = windows_attrs.window_icon_path(staged_icon);
            }
        }
    }

    let attrs = tauri_build::Attributes::new().windows_attributes(windows_attrs);
    tauri_build::try_build(attrs).expect("failed to run tauri-build");
}
