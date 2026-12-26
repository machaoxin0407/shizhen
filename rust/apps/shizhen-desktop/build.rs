use std::path::PathBuf;

fn main() {
    let mut attrs = tauri_build::Attributes::new();
    #[cfg(windows)]
    {
        // Copy icon to ASCII OUT_DIR so GNU windres handles non-ASCII workspace paths cleanly.
        if let Ok(out_dir) = std::env::var("OUT_DIR") {
            let src = PathBuf::from("icons").join("Shizhen.ico");
            let dst = PathBuf::from(out_dir).join("Shizhen.ico");
            if src.is_file() && std::fs::copy(&src, &dst).is_ok() {
                attrs = attrs.windows_attributes(
                    tauri_build::WindowsAttributes::new().window_icon_path(dst),
                );
            }
        }
    }
    tauri_build::try_build(attrs).expect("failed to run tauri-build");
}
