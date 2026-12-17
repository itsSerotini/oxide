//! Embeds the Oxide app icon in the Windows executable. The `.ico` is generated from
//! `assets/icon/` at build time: the small-size cut for 16–24 px, the full icon above.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/icon/oxide-icon.svg");
    println!("cargo:rerun-if-changed=../../assets/icon/oxide-favicon.svg");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    #[cfg(windows)]
    windows_icon();
}

#[cfg(windows)]
fn windows_icon() {
    use image::codecs::ico::{IcoEncoder, IcoFrame};
    use resvg::{tiny_skia, usvg};

    let icon = std::fs::read("../../assets/icon/oxide-icon.svg").expect("assets/icon/oxide-icon.svg");
    let small = std::fs::read("../../assets/icon/oxide-favicon.svg").expect("assets/icon/oxide-favicon.svg");
    let raster = |svg: &[u8], px: u32| -> Vec<u8> {
        let tree = usvg::Tree::from_data(svg, &usvg::Options::default(), &usvg::Resolvers::default()).expect("valid SVG");
        let s = tree.size();
        let scale = px as f32 / s.width().max(s.height());
        let mut pm = tiny_skia::Pixmap::new(px, px).expect("pixmap");
        resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pm.as_mut());
        // tiny-skia is premultiplied; ICO wants straight alpha.
        pm.pixels()
            .iter()
            .flat_map(|p| {
                let c = p.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect()
    };
    let frames: Vec<IcoFrame> = [16u32, 20, 24, 32, 40, 48, 64, 256]
        .iter()
        .map(|&px| {
            let rgba = raster(if px <= 24 { &small } else { &icon }, px);
            IcoFrame::as_png(&rgba, px, px, image::ExtendedColorType::Rgba8).expect("ico frame")
        })
        .collect();
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("oxide.ico");
    let file = std::fs::File::create(&out).expect("create oxide.ico");
    IcoEncoder::new(file).encode_images(&frames).expect("encode oxide.ico");

    let mut res = winresource::WindowsResource::new();
    res.set_icon(out.to_str().unwrap());
    if let Err(e) = res.compile() {
        // A missing resource compiler shouldn't break the build; the window icon is set at runtime anyway.
        println!("cargo:warning=could not embed the app icon: {e}");
    }
}
