use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let logo = root.join("assets/koi-logo.png");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico_path = out_dir.join("koi.ico");

    if logo.exists() {
        // Build a 256x256 PNG-compressed ICO entry from the supplied Koi logo.
        if let Ok(img) = image::open(&logo) {
            let resized = img.resize_exact(256, 256, image::imageops::FilterType::Lanczos3);
            let mut png = Cursor::new(Vec::new());
            let _ = resized.write_to(&mut png, image::ImageFormat::Png);
            let png_bytes = png.into_inner();
            let len = png_bytes.len() as u32;
            let mut ico = Vec::with_capacity(22 + png_bytes.len());
            // ICONDIR
            ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
            ico.extend_from_slice(&1u16.to_le_bytes()); // type = icon
            ico.extend_from_slice(&1u16.to_le_bytes()); // count = 1
            // ICONDIRENTRY (256 is encoded as 0)
            ico.push(0);
            ico.push(0);
            ico.push(0); // color count
            ico.push(0); // reserved
            ico.extend_from_slice(&1u16.to_le_bytes()); // planes
            ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
            ico.extend_from_slice(&len.to_le_bytes());
            ico.extend_from_slice(&22u32.to_le_bytes()); // offset
            ico.extend_from_slice(&png_bytes);
            let _ = fs::write(&ico_path, &ico);

            #[cfg(windows)]
            {
                let mut res = winres::WindowsResource::new();
                res.set_icon(ico_path.to_str().unwrap());
                res.set("ProductName", "Koi Client");
                res.set("FileDescription", "Koi Client - Minecraft Launcher");
                res.set("CompanyName", "Koi Client");
                res.set("OriginalFilename", "Koi Client.exe");
                res.set("LegalTrademarks", "Koi Client");
                res.set("FileVersion", "1.0.0.0");
                res.set("ProductVersion", "1.0.0.0");
                let _ = res.compile();
            }
        }
    }

    // Setup embeds payload/koi-payload.zip. Create a valid empty zip as a
    // placeholder so a fresh checkout always compiles; CI/packaging overwrites
    // it with the real platform binaries before building koi-setup.
    let payload_dir = root.join("payload");
    let payload = payload_dir.join("koi-payload.zip");
    if !payload.exists() {
        let _ = fs::create_dir_all(&payload_dir);
        // Empty ZIP end-of-central-directory record.
        let _ = fs::write(&payload, [
            0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
    }

    println!("cargo:rerun-if-changed=assets/koi-logo.png");
    println!("cargo:rerun-if-changed=payload/koi-payload.zip");
}
