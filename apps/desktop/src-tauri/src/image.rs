//! Pure image helpers for the agent's own-screen screenshots (ADR-020).
//!
//! Lifted from `node-runtime::screenshot` when the engine crates were
//! removed: BGRA → RGB → downscale → JPEG. The frame-tap machinery
//! around them (GPU readback, NV12 conversion, ShotSlot) died with the
//! engine; the local screenshot tool (`agent::localdesktop`) is the
//! remaining consumer. The helpers themselves are unchanged.

/// Convert a tight BGRA buffer to tight RGB (alpha dropped — the desktop
/// capture has no meaningful alpha).
pub fn bgra_to_rgb(bgra: &[u8]) -> Vec<u8> {
    let (px, _) = bgra.as_chunks::<4>();
    let mut rgb = Vec::with_capacity(px.len() * 3);
    for p in px {
        rgb.extend_from_slice(&[p[2], p[1], p[0]]);
    }
    rgb
}

/// Largest dimensions with `max_edge` as the long edge, preserving aspect
/// ratio (never upscaling). Screenshots stay in the source aspect so
/// normalized coordinate mapping is uniform across both axes.
pub fn scale_dims(w: u32, h: u32, max_edge: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= max_edge {
        return (w, h);
    }
    let (sw, sh) = (
        (u64::from(w) * u64::from(max_edge) / u64::from(long)) as u32,
        (u64::from(h) * u64::from(max_edge) / u64::from(long)) as u32,
    );
    (sw.max(1), sh.max(1))
}

/// Bilinear downscale of a tight RGB buffer (also fine for upscale-safe
/// same-size paths; callers only use it when `scale_dims` shrank).
/// Fixed-point (8 fractional bits) so a 1080p desktop screenshot resizes
/// in a few milliseconds on the agent loop.
pub fn resize_rgb_bilinear(src: &[u8], w: u32, h: u32, sw: u32, sh: u32) -> Vec<u8> {
    const FRAC: u32 = 8;
    const SCALE: u32 = 1 << FRAC;
    const MASK: u32 = SCALE - 1;
    let (w, h, sw, sh) = (w as usize, h as usize, sw as usize, sh as usize);
    let mut out = vec![0u8; sw * sh * 3];
    // Fixed-point source position per output pixel, center-biased (+0.5).
    let step_x = (w as u64 * SCALE as u64 / sw as u64) as u32;
    let step_y = (h as u64 * SCALE as u64 / sh as u64) as u32;
    for dy in 0..sh {
        let pos_y = (dy as u32 * step_y + (SCALE >> 1)).min((h - 1) as u32 * SCALE);
        let y0 = (pos_y >> FRAC) as usize;
        let y1 = (y0 + 1).min(h - 1);
        let fy = pos_y & MASK;
        for dx in 0..sw {
            let pos_x = (dx as u32 * step_x + (SCALE >> 1)).min((w - 1) as u32 * SCALE);
            let x0 = (pos_x >> FRAC) as usize;
            let x1 = (x0 + 1).min(w - 1);
            let fx = pos_x & MASK;
            let (w00, w01, w10, w11) = (
                (SCALE - fx) * (SCALE - fy),
                fx * (SCALE - fy),
                (SCALE - fx) * fy,
                fx * fy,
            );
            let (p00, p01, p10, p11) = (
                (y0 * w + x0) * 3,
                (y0 * w + x1) * 3,
                (y1 * w + x0) * 3,
                (y1 * w + x1) * 3,
            );
            let out_px = (dy * sw + dx) * 3;
            for c in 0..3 {
                let v = src[p00 + c] as u32 * w00
                    + src[p01 + c] as u32 * w01
                    + src[p10 + c] as u32 * w10
                    + src[p11 + c] as u32 * w11;
                out[out_px + c] = ((v + ((SCALE * SCALE) >> 1)) >> (2 * FRAC)) as u8;
            }
        }
    }
    out
}

/// Encode tight RGB as JPEG (baseline).
pub fn encode_jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> Result<Vec<u8>, String> {
    use image::codecs::jpeg::JpegEncoder;
    let mut out = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut out, quality);
    enc.encode(rgb, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_drops_alpha_in_order() {
        let bgra = [10, 20, 30, 99, 40, 50, 60, 99];
        assert_eq!(bgra_to_rgb(&bgra), vec![30, 20, 10, 60, 50, 40]);
    }

    #[test]
    fn scale_dims_preserves_aspect_and_never_upscales() {
        assert_eq!(scale_dims(1920, 1080, 1600), (1600, 900));
        assert_eq!(scale_dims(1080, 1920, 1600), (900, 1600));
        assert_eq!(scale_dims(800, 600, 1600), (800, 600));
        assert_eq!(scale_dims(1600, 900, 1600), (1600, 900));
    }

    #[test]
    fn bilinear_averages_a_2x2_block() {
        let src = [
            0u8, 0, 0, 100, 100, 100, 0, 0, 0, 100, 100, 100, // two black / two white
        ];
        let out = resize_rgb_bilinear(&src, 2, 2, 1, 1);
        assert_eq!(out, vec![50, 50, 50]);
    }

    #[test]
    fn jpeg_output_has_jpeg_magic() {
        let rgb = vec![0u8; 16 * 16 * 3];
        let jpeg = encode_jpeg(&rgb, 16, 16, 80).expect("encode");
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert!(jpeg.len() > 100);
    }

    /// Timing reference for the agent loop's local cost (ADR-004, RD-016):
    /// resize + JPEG of one 1080p frame, no GPU. Run in release:
    /// `cargo test -p remote-desktop-app --lib image --release -- --ignored --nocapture`
    #[test]
    #[ignore = "timing reference only (no assertions)"]
    fn timing_reference_1080p_resize_and_encode() {
        let (w, h) = (1920u32, 1088u32);
        let mut rgb = vec![0u8; w as usize * h as usize * 3];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let p = (y * w as usize + x) * 3;
                rgb[p] = (x % 256) as u8;
                rgb[p + 1] = (y % 256) as u8;
                rgb[p + 2] = ((x ^ y) % 256) as u8;
            }
        }
        let (sw, sh) = scale_dims(w, h, 1600);
        let started = std::time::Instant::now();
        let resized = resize_rgb_bilinear(&rgb, w, h, sw, sh);
        let jpeg = encode_jpeg(&resized, sw, sh, 80).expect("encode");
        eprintln!(
            "resize {}x{} -> {}x{} + jpeg(q80, {} bytes): {:?}",
            w,
            h,
            sw,
            sh,
            jpeg.len(),
            started.elapsed()
        );
    }
}
