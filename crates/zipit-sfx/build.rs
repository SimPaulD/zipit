//! Adds the dialog, the icon, and what Windows wants to know about the program.

use tauri_winres::WindowsResource;

/// Asks for no administrator rights, allows long names, and looks sharp and current.
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
    <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
  </windowsSettings></application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
    <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
  </application></compatibility>
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
</assembly>"#;

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=dialog.rc");
    println!("cargo:rerun-if-changed=../zipit-app/icons/icon.ico");
    // Windows would look for some libraries beside the program first, where there may be
    // anything. This is about those needed for the start, `main` about the others.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    licences()?;
    WindowsResource::new()
        .set_language(0x409)
        .set_icon("../zipit-app/icons/icon.ico")
        .set_manifest(MANIFEST)
        .set("ProductName", "zipit")
        .set("FileDescription", "Self-extracting archive made with zipit")
        .set("LegalCopyright", "Copyright (c) 2026 the zipit authors")
        .append_rc_content(&std::fs::read_to_string("dialog.rc")?)
        .compile()
}

/// Packs the licences that the program shows. `scripts/build-release.ps1` sets ZIPIT_NOTICES to
/// a list of those of the libraries, because making it takes another tool.
fn licences() -> std::io::Result<()> {
    println!("cargo::rerun-if-changed=../../LICENSE");
    println!("cargo::rerun-if-env-changed=ZIPIT_NOTICES");
    let mut text = std::fs::read_to_string("../../LICENSE")?;
    text.push('\n');
    match std::env::var_os("ZIPIT_NOTICES") {
        Some(list) => {
            println!("cargo::rerun-if-changed={}", list.display());
            text += &std::fs::read_to_string(list)?;
        }
        None => {
            text += "This build is only for tests. The licences of the libraries are missing.\n"
        }
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let packed = zstd::bulk::compress(text.replace("\r\n", "\n").as_bytes(), 19)?;
    std::fs::write(out.join("licences.zst"), packed)
}
