#![forbid(unsafe_code)]

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winres::WindowsResource::new();
        res.set(
            "FileDescription",
            "Fast, lightweight cross-platform screen capture CLI and MCP server in pure Rust",
        );
        res.set("ProductName", "rgc-cli");
        res.set("OriginalFilename", "rgc-cli.exe");
        res.set("LegalCopyright", "Copyright (c) 2026 vusiif");
        res.set_manifest(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#,
        );
        if let Err(e) = res.compile() {
            panic!("Failed to compile Windows PerMonitorV2 resource manifest: {e}");
        }
    }
}
