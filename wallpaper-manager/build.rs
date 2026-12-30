//! Gives the programs their icon, version and manifest.

use std::path::Path;
use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-changed=resources");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let resources = format!("{}/resources", env!("CARGO_MANIFEST_DIR").replace('\\', "/"));
    let version = env!("CARGO_PKG_VERSION");
    let numbers = version.replace('.', ",");
    let script = format!(
        r#"
1 ICON "{resources}/app.ico"
1 24 "{resources}/app.manifest"

1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
FILEOS 0x4
FILETYPE 0x1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "FileDescription", "Wallpaper Manager"
            VALUE "ProductName", "Wallpaper Manager"
            VALUE "FileVersion", "{version}"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    );
    let path = Path::new(&env::var_os("OUT_DIR").unwrap()).join("app.rc");
    fs::write(&path, script).unwrap();
    embed_resource::compile(&path, embed_resource::NONE).manifest_required().unwrap();
}
