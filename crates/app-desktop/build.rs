use std::{env, fs, path::PathBuf};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-env-changed=LOCAL_DISPLAY_WINDOWS_PREVIEW");
    println!("cargo:rerun-if-env-changed=LOCAL_DISPLAY_UPDATE_MANIFEST_URL");
    println!("cargo:rerun-if-env-changed=LOCAL_DISPLAY_UPDATE_SIGNATURE_URL");
    println!("cargo:rerun-if-env-changed=LOCAL_DISPLAY_UPDATE_PUBLIC_KEY");
    let preview = env::var("LOCAL_DISPLAY_WINDOWS_PREVIEW").ok().map(|value| {
        value
            .parse::<u16>()
            .expect("invalid Windows preview number")
    });
    let major = env!("CARGO_PKG_VERSION_MAJOR");
    let minor = env!("CARGO_PKG_VERSION_MINOR");
    let patch = env!("CARGO_PKG_VERSION_PATCH");
    let version = env!("CARGO_PKG_VERSION");
    let (revision, display_version, flags) = match preview {
        Some(number) => (number, format!("{version}-preview.{number}"), 2),
        None => (0, format!("{version}-dev"), 8),
    };
    let path = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("version.rc");
    fs::write(
        &path,
        format!(
            r#"1 VERSIONINFO
FILEVERSION {major},{minor},{patch},{revision}
PRODUCTVERSION {major},{minor},{patch},{revision}
FILEFLAGSMASK 0x3fL
FILEFLAGS {flags}L
FILEOS 0x40004L
FILETYPE 0x1L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "FileDescription", "Local Display\0"
            VALUE "FileVersion", "{display_version}\0"
            VALUE "OriginalFilename", "display-desktop.exe\0"
            VALUE "ProductName", "Local Display\0"
            VALUE "ProductVersion", "{display_version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
        ),
    )
    .expect("write Windows version resource");
    embed_resource::compile_for(&path, ["display-desktop"], embed_resource::NONE)
        .manifest_required()
        .expect("compile Windows version resource");
}
