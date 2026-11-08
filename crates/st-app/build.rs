//! Windows only: put the application icon (resource 1, which the window also loads) and the version information into
//! the executable. The name and version come from the identity file, never from here.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/logo.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico = manifest.join("../../assets/logo.ico").to_string_lossy().replace('\\', "/");
    let (name, version) = (st_core::identity::APP_NAME, st_core::identity::VERSION);
    let mut nums: Vec<String> = version.split('.').map(|p| p.chars().take_while(char::is_ascii_digit).collect::<String>()).map(|p| if p.is_empty() { "0".into() } else { p }).collect();
    nums.resize(4, "0".into());
    let numeric = nums.join(",");
    let rc = format!(
        "1 ICON \"{ico}\"\n\
         1 VERSIONINFO\n\
         FILEVERSION {numeric}\n\
         PRODUCTVERSION {numeric}\n\
         FILEOS 0x4\n\
         FILETYPE 0x1\n\
         BEGIN\n\
           BLOCK \"StringFileInfo\"\n\
           BEGIN\n\
             BLOCK \"040904B0\"\n\
             BEGIN\n\
               VALUE \"FileDescription\", \"{name}\"\n\
               VALUE \"ProductName\", \"{name}\"\n\
               VALUE \"FileVersion\", \"{version}\"\n\
               VALUE \"ProductVersion\", \"{version}\"\n\
             END\n\
           END\n\
           BLOCK \"VarFileInfo\"\n\
           BEGIN\n\
             VALUE \"Translation\", 0x409, 1200\n\
           END\n\
         END\n"
    );
    let path = out.join("app.rc");
    std::fs::write(&path, rc).expect("write the resource script");
    if let Err(e) = embed_resource::compile(&path, embed_resource::NONE).manifest_optional() {
        println!("cargo:warning=the application icon could not be embedded: {e}");
    }
}
