//! Embeds the Oxide app icon in the Windows executable. The `.ico` is generated from
//! `assets/icon/` at build time: the small-size cut for 16–24 px, the full icon above.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/icon/ico.rs");
    println!("cargo:rerun-if-changed=../../assets/icon/oxide-icon.svg");
    println!("cargo:rerun-if-changed=../../assets/icon/oxide-favicon.svg");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    #[cfg(windows)]
    windows_icon();
}

#[cfg(windows)]
include!("../../assets/icon/ico.rs");

#[cfg(windows)]
fn windows_icon() {
    let mut res = winresource::WindowsResource::new();
    // (Windows shows these names, as in the list of browsers.)
    res.set("FileDescription", "Oxide").set("ProductName", "Oxide");
    res.set_icon(&oxide_ico("../../assets/icon"));
    if let Err(e) = res.compile() {
        // A missing resource compiler shouldn't break the build; the window icon is set at runtime anyway.
        println!("cargo:warning=could not embed the app icon: {e}");
    }
}
