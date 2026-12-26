use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    // The UI assets are embedded with include_dir!, so Cargo only needs to rebuild when they change.
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=resources/watchtower.ico");
    println!("cargo:rerun-if-changed=resources/WebView2Loader.dll");

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());

    // WebView2Loader.dll must sit next to the executable (Windows loads it before main).
    // Keep a copy in resources/ and place it in the Cargo profile directory on every build.
    // OUT_DIR = <target>/<profile>/build/<pkg>-<hash>/out
    if let Some(profile_dir) = out_dir.ancestors().nth(3) {
        let dll = Path::new("resources").join("WebView2Loader.dll");
        if dll.exists() {
            let _ = std::fs::copy(&dll, profile_dir.join("WebView2Loader.dll"));
        }
    }

    // Embed the WatchTower icon and product details into the .exe.
    #[cfg(windows)]
    embed_resources(&out_dir);
}

#[cfg(windows)]
fn embed_resources(out_dir: &Path) {
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env != "gnu" {
        let mut res = winres::WindowsResource::new();
        res.set_icon("resources/watchtower.ico");
        res.set("ProductName", "WatchTower");
        res.set("FileDescription", "WatchTower");
        res.set("CompanyName", "WatchTower");
        res.set("LegalCopyright", "GPL-3.0-or-later");
        res.set_language(0x0409);
        if let Err(e) = res.compile() {
            println!("cargo:warning=Windows resource compile failed: {e}");
        }
        return;
    }

    // GNU toolchains: run windres with relative file names from OUT_DIR. (winres passes
    // absolute paths to windres, which breaks its preprocessor when the project lives in a
    // folder whose name contains a space, such as "rust version".)
    const RC: &str = r#"1 VERSIONINFO
FILEOS 0x40004
FILETYPE 0x1
FILEFLAGSMASK 0x3f
FILESUBTYPE 0x0
FILEFLAGS 0x0
FILEVERSION 4,3,0,0
PRODUCTVERSION 4,3,0,0
BEGIN
BLOCK "StringFileInfo"
BEGIN
BLOCK "040904b0"
BEGIN
VALUE "FileVersion", "4.3.0"
VALUE "ProductName", "WatchTower"
VALUE "FileDescription", "WatchTower"
VALUE "ProductVersion", "4.3.0"
VALUE "LegalCopyright", "GPL-3.0-or-later"
VALUE "CompanyName", "WatchTower"
END
END
BLOCK "VarFileInfo"
BEGIN
VALUE "Translation", 0x409, 0x04b0
END
END
1 ICON "watchtower.ico"
"#;

    let icon = Path::new("resources").join("watchtower.ico");
    if std::fs::write(out_dir.join("watchtower.rc"), RC).is_err()
        || std::fs::copy(&icon, out_dir.join("watchtower.ico")).is_err()
    {
        println!("cargo:warning=could not stage Windows resource files");
        return;
    }
    let windres = Command::new("windres")
        .current_dir(out_dir)
        .args(["watchtower.rc", "watchtower.res.o"])
        .status();
    let windres_ok = matches!(&windres, Ok(s) if s.success());
    if !windres_ok {
        println!("cargo:warning=windres could not compile the Windows resource file");
        return;
    }
    // Link the compiled resource object directly: an unreferenced archive member would be
    // dropped by the linker, taking the icon and version info with it.
    println!(
        "cargo:rustc-link-arg={}",
        out_dir.join("watchtower.res.o").display()
    );
}
