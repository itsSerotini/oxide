//! What Windows wants to know of the setup program: that it needs no administrator, and
//! that it takes libraries from Windows' own folder only (it is started from Downloads,
//! where anything may lie beside it).

#[cfg(windows)]
include!("../../assets/icon/ico.rs");

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for f in ["ico.rs", "oxide-icon.svg", "oxide-favicon.svg"] {
        println!("cargo:rerun-if-changed=../../assets/icon/{f}");
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // LOAD_LIBRARY_SEARCH_SYSTEM32, for the libraries it is linked to.
        println!("cargo:rustc-link-arg-bin=oxide-setup=/DEPENDENTLOADFLAG:0x800");
    }
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set("FileDescription", "Oxide Setup").set("ProductName", "Oxide");
        res.set_icon(&oxide_ico("../../assets/icon"));
        res.set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
  </windowsSettings></application>
</assembly>"#,
        );
        if let Err(e) = res.compile() {
            println!("cargo:warning=no resources for the setup program: {e}");
        }
    }
}
