//! `cargo xtask mipmaps`: Android's launcher icons — one mipmap PNG per density,
//! down-scaled from the app's own icon (`assets/app-icon/gridcraft-1024.png`, itself rendered
//! from `assets/app-icon/gridcraft.svg` by `packaging/icons.sh`) into the entry crate's
//! `apps/gridcraft-android/res/` tree. cargo-apk runs `aapt package -S res` over that tree, which
//! turns these into the APK's `@mipmap/ic_launcher`; aapt rejects a second resource name per
//! directory, so every file must be named exactly `ic_launcher.png`. Each PNG has its
//! ATTRIBUTION.md row, like every asset. The files are committed, so builds and packaging never
//! need this command. After writing each file the command reads it back and checks the PNG header
//! and the dimensions, so a truncated or headerless write fails here rather than at aapt.

use std::path::Path;

use crate::ico::png_size;

/// Each mipmap bucket and its icon size in pixels, as Android's launcher expects.
const DENSITIES: &[(&str, u32)] = &[("mdpi", 48), ("hdpi", 72), ("xhdpi", 96), ("xxhdpi", 144), ("xxxhdpi", 192)];

/// The source icon, square, from which every density is scaled.
pub const SOURCE: &str = "assets/app-icon/gridcraft-1024.png";

/// Render all five densities into `apps/gridcraft-android/res/mipmap-<density>/ic_launcher.png`.
pub fn run(root: &Path) -> Result<(), String> {
    let source = root.join(SOURCE);
    let img = image::open(&source).map_err(|e| format!("read {}: {e}", source.display()))?;
    if img.width() != img.height() {
        return Err(format!("the app icon must be square, got {}x{}", img.width(), img.height()));
    }
    for (density, size) in DENSITIES {
        let dir = root.join(format!("apps/gridcraft-android/res/mipmap-{density}"));
        std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let out = dir.join("ic_launcher.png");
        // Lanczos3: the image crate's high-quality down-scaled filter, keeping the shapes legible
        // at 48 px. The files are committed, so builds and packaging never need this command.
        img.resize(*size, *size, image::imageops::FilterType::Lanczos3).save(&out).map_err(|e| format!("write {}: {e}", out.display()))?;
        verify(&out, *size)?;
        println!("{}: {size} px", out.display());
    }
    Ok(())
}

/// The file just written must be a PNG of exactly `size` px. A check that only looks for the
/// file's existence lets a zero-byte or truncated write through; aapt then rejects the result at
/// build time, far from this command. (P4 review's hardening.)
fn verify(out: &Path, size: u32) -> Result<(), String> {
    let png = std::fs::read(out).map_err(|e| format!("read back {}: {e}", out.display()))?;
    let (w, h) = png_size(&png).map_err(|e| format!("{}: {e}", out.display()))?;
    if (w, h) != (size, size) {
        return Err(format!("{}: wrote {w}x{h}, expected {size}x{size}", out.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ico::png_size;

    /// Every density lands on its exact size, named exactly `ic_launcher.png` (aapt's one-name
    /// rule), from the committed icon. Fails without the rendering.
    #[test]
    fn every_density_renders_at_its_exact_size() {
        let root = crate::root();
        let source = root.join(SOURCE);
        if !source.is_file() {
            return; // no committed icon on this checkout: nothing to render
        }
        // A hermetic scratch root (the P2 review's pattern): the test never rewrites the
        // committed res/ files, and nothing is left behind.
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path();
        std::fs::create_dir_all(tmp.join("assets/app-icon")).unwrap();
        std::fs::copy(&source, tmp.join(SOURCE)).unwrap();
        run(tmp).unwrap();
        for (density, size) in DENSITIES {
            let out = tmp.join(format!("apps/gridcraft-android/res/mipmap-{density}/ic_launcher.png"));
            assert!(out.is_file(), "{density} has no ic_launcher.png");
            let png = std::fs::read(&out).unwrap();
            assert_eq!(png_size(&png).unwrap(), (*size, *size), "{density} must be {size} px square");
        }
    }

    /// The write-back check refuses what it must: a zero-byte file, headerless bytes, and a PNG
    /// of the wrong size are errors, and a correctly sized PNG passes. (P4 review: generation
    /// without verification would let a truncated file through every existence-only check.)
    #[test]
    fn verify_refuses_a_truncated_or_wrong_sized_file() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("ic_launcher.png");
        std::fs::write(&out, b"").unwrap();
        assert!(verify(&out, 48).is_err(), "a zero-byte file is not a PNG");
        std::fs::write(&out, b"not a png, but longer than a header").unwrap();
        assert!(verify(&out, 48).is_err(), "headerless bytes are not a PNG");
        image::DynamicImage::new_rgba8(10, 10).save(&out).unwrap();
        assert!(verify(&out, 48).is_err(), "10 px is not 48 px");
        image::DynamicImage::new_rgba8(48, 48).save(&out).unwrap();
        verify(&out, 48).expect("a 48 px PNG passes");
    }
}
