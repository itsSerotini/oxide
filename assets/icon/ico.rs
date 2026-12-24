// Oxide's icon for Windows, made from the drawings beside this file: the small-size cut for
// 16-24 px, the full icon above. Included by the build scripts of the programs that carry it.

/// Writes the `.ico` and returns where. `assets`: this folder, as the build script sees it.
fn oxide_ico(assets: &str) -> String {
    use image::codecs::ico::{IcoEncoder, IcoFrame};
    use resvg::{tiny_skia, usvg};

    let read = |name: &str| std::fs::read(format!("{assets}/{name}")).unwrap_or_else(|e| panic!("{assets}/{name}: {e}"));
    let (icon, small) = (read("oxide-icon.svg"), read("oxide-favicon.svg"));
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
    out.to_str().expect("a path that can be written down").to_string()
}
