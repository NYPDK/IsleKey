use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(embed_usmapgen)");
    println!("cargo:rerun-if-changed=assets/islekey.svg");
    println!("cargo:rerun-if-changed=tools/usmapgen.exe");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    if Path::new("tools/usmapgen.exe").is_file() {
        println!("cargo:rustc-cfg=embed_usmapgen");
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let ico_path = out_dir.join("islekey.ico");
    write_ico_from_svg(Path::new("assets/islekey.svg"), &ico_path);

    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().expect("valid UTF-8 ico path"));
    res.set("ProductName", "IsleKey");
    res.set("FileDescription", "IsleKey");

    if !cfg!(target_os = "windows") {
        res.set_windres_path("x86_64-w64-mingw32-windres");
        res.set_ar_path("x86_64-w64-mingw32-ar");
    }

    res.compile().expect("failed to compile Windows resources");
}

fn write_ico_from_svg(svg_path: &Path, ico_path: &Path) {
    let svg_data = fs::read(svg_path).expect("failed to read assets/islekey.svg");
    let tree = resvg::usvg::Tree::from_data(&svg_data, &resvg::usvg::Options::default())
        .expect("failed to parse assets/islekey.svg");

    let sizes: &[u32] = &[16, 32, 48, 256];
    let mut pngs = Vec::with_capacity(sizes.len());

    for &size in sizes {
        let mut pix = resvg::tiny_skia::Pixmap::new(size, size).expect("pixmap alloc failed");
        let sx = size as f32 / tree.size().width();
        let sy = size as f32 / tree.size().height();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(sx, sy),
            &mut pix.as_mut(),
        );
        pngs.push((size, pix.encode_png().expect("png encode failed")));
    }

    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&(pngs.len() as u16).to_le_bytes());

    let mut offset = 6 + (pngs.len() as u32) * 16;
    for (size, png) in &pngs {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        ico.push(dim);
        ico.push(dim);
        ico.push(0);
        ico.push(0);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }

    for (_, png) in &pngs {
        ico.extend_from_slice(png);
    }

    fs::write(ico_path, ico).expect("failed to write islekey.ico");
}
