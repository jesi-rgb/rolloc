//! JPEG export commands.
//!
//! Two export paths:
//!
//! ## `export_jpeg` (legacy / non-RAW fallback)
//! Receives rendered RGBA8 pixels from the WebGPU pipeline (via IPC as raw bytes),
//! encodes them as a full-quality JPEG, and writes the result to the given path.
//!
//! ## `export_native` (new — native-resolution RAW export)
//! Decodes a RAW file at full sensor resolution, processes the image through the
//! complete colour pipeline in f32 precision (matching the GPU shaders), and writes
//! a high-quality JPEG.  No GPU texture size limits, no 8-bit quantization until
//! the final JPEG encode.  Eliminates banding/artifacts from GPU readback.
//!
//! This command MUST NOT be called with a path inside the roll's source directory
//! (originals are read-only per the architecture). The frontend is responsible for
//! providing a user-chosen save path from the native dialog.

use std::io::Cursor;
use std::path::Path;

use image::{DynamicImage, ImageBuffer, Rgb, Rgba};
use serde::Deserialize;

use crate::negative::types::NegativeAnalysis;
use crate::process::{self, EffectiveEdit, TransformParams};
use crate::raw::{apply_orientation, read_exif_orientation};

use rayon::prelude::*;

// ─── EXIF metadata ────────────────────────────────────────────────────────────

/// User-provided roll metadata to embed in exported JPEGs via EXIF tags.
/// All fields are optional — missing or null values are silently skipped.
#[derive(Debug, Deserialize, Default)]
pub struct ExifMetadata {
    /// Film camera body (e.g. "Nikon FM2"). Written to EXIF `Model`.
    pub camera:     Option<String>,
    /// Lens used (e.g. "Nikkor 50mm f/1.4"). Written to EXIF `LensModel`.
    pub lens:       Option<String>,
    /// Film stock display name (e.g. "Kodak Portra 400"). Written to `ImageDescription`.
    pub film_stock: Option<String>,
    /// Nominal ISO/ASA box speed. Written to EXIF `ISO`. Skipped when 0 or absent.
    pub iso:        Option<u32>,
    /// Unix milliseconds when the scan file was created (`frame.capturedAt`).
    /// Converted to `"YYYY:MM:DD HH:MM:SS"` and written to `CreateDate`
    /// (EXIF `DateTimeDigitized`) — the semantically correct tag for the
    /// digitization timestamp of analog content.
    /// `DateTimeOriginal` is intentionally not written: we don't know when the
    /// analog frame was actually exposed.
    pub scanned_at: Option<i64>,
}

/// Inject EXIF metadata into an already-written JPEG file at `path`.
///
/// Uses `little_exif` to build a fresh EXIF block with only the user-provided
/// fields. No source EXIF is read or carried over — all scanner metadata
/// (shutter speed, aperture, etc.) is from the digital scanning camera and
/// therefore semantically incorrect for an analog film frame.
///
/// Failures are logged but do not propagate: a missing EXIF block must never
/// cause the export to fail.
fn inject_exif(path: &str, meta: &ExifMetadata) {
    use little_exif::metadata::Metadata;
    use little_exif::exif_tag::ExifTag;

    let mut exif = Metadata::new();

    // Software tag — always written so the file is identifiable.
    exif.set_tag(ExifTag::Software("Rolloc".to_string()));

    if let Some(camera) = meta.camera.as_deref().filter(|s| !s.is_empty()) {
        exif.set_tag(ExifTag::Model(camera.to_string()));
    }

    if let Some(lens) = meta.lens.as_deref().filter(|s| !s.is_empty()) {
        exif.set_tag(ExifTag::LensModel(lens.to_string()));
    }

    if let Some(iso) = meta.iso.filter(|&v| v > 0) {
        // ISO is an INT16U field; clamp to u16 range just in case.
        exif.set_tag(ExifTag::ISO(vec![(iso.min(65535)) as u16]));
    }

    if let Some(ms) = meta.scanned_at {
        // Convert unix milliseconds to EXIF datetime string "YYYY:MM:DD HH:MM:SS".
        let secs = ms / 1000;
        let dt = unix_secs_to_exif_datetime(secs);
        // CreateDate = DateTimeDigitized — when the analog content was digitized.
        // Kept (in addition to the XMP ScanDate below) so photo managers that
        // sort by capture/digitized date still order scans correctly.
        exif.set_tag(ExifTag::CreateDate(dt));
    }

    if let Err(e) = exif.write_to_file(Path::new(path)) {
        eprintln!("WARN inject_exif: failed to write EXIF to {path}: {e}");
    }

    // ── Custom XMP block for human-friendly labels ───────────────────────────
    // Standard EXIF has no "Film Stock" or "Scan Date" tag, and the labels of
    // existing tags (ImageDescription, CreateDate) are fixed by the spec. We
    // therefore expose these two fields under a custom XMP namespace so tools
    // like exiftool display them as "Film Stock" and "Scan Date".
    let film_stock = meta.film_stock.as_deref().filter(|s| !s.is_empty());
    let scan_date  = meta
        .scanned_at
        .map(|ms| unix_secs_to_iso8601(ms / 1000));
    if film_stock.is_some() || scan_date.is_some() {
        if let Err(e) = inject_xmp(path, film_stock, scan_date.as_deref()) {
            eprintln!("WARN inject_exif: failed to write XMP to {path}: {e}");
        }
    }
}

/// Build a custom XMP packet and insert it as an APP1 segment into the JPEG at
/// `path`. Uses a `rolloc` namespace so properties surface with friendly labels
/// (e.g. `rolloc:FilmStock` → "Film Stock", `rolloc:ScanDate` → "Scan Date").
///
/// The segment is inserted immediately after the SOI marker, ahead of any
/// existing APP0/APP1 segments. JPEG readers accept APP segments in any order,
/// and a separate XMP APP1 coexists fine with the EXIF APP1 little_exif wrote.
fn inject_xmp(
    path: &str,
    film_stock: Option<&str>,
    scan_date_iso: Option<&str>,
) -> Result<(), String> {
    // XMP APP1 signature (NUL-terminated namespace URI).
    const XMP_SIG: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

    // Build the property lines.
    let mut props = String::new();
    if let Some(film) = film_stock {
        props.push_str(&format!(
            "    <rolloc:FilmStock>{}</rolloc:FilmStock>\n",
            xml_escape(film)
        ));
    }
    if let Some(date) = scan_date_iso {
        props.push_str(&format!(
            "    <rolloc:ScanDate>{}</rolloc:ScanDate>\n",
            xml_escape(date)
        ));
    }

    let packet = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
         <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
         <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
         <rdf:Description rdf:about=\"\" xmlns:rolloc=\"http://rolloc.app/ns/1.0/\">\n\
         {props}\
         </rdf:Description>\n\
         </rdf:RDF>\n\
         </x:xmpmeta>\n\
         <?xpacket end=\"w\"?>"
    );

    let payload_len = XMP_SIG.len() + packet.len();
    // APP1 length field is 2 bytes and counts itself + payload; cap at u16.
    if payload_len + 2 > u16::MAX as usize {
        return Err("XMP packet too large for a single APP1 segment".to_string());
    }
    let seg_len = (payload_len + 2) as u16;

    // Assemble the APP1 segment: FF E1 <len_hi> <len_lo> <sig> <packet>.
    let mut segment = Vec::with_capacity(payload_len + 4);
    segment.push(0xFF);
    segment.push(0xE1);
    segment.extend_from_slice(&seg_len.to_be_bytes());
    segment.extend_from_slice(XMP_SIG);
    segment.extend_from_slice(packet.as_bytes());

    // Read the existing JPEG, validate the SOI marker, and splice the segment in.
    let jpeg = std::fs::read(path).map_err(|e| format!("read failed: {e}"))?;
    if jpeg.len() < 2 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return Err("not a JPEG (missing SOI marker)".to_string());
    }

    let mut out = Vec::with_capacity(jpeg.len() + segment.len());
    out.extend_from_slice(&jpeg[0..2]); // SOI
    out.extend_from_slice(&segment);    // our XMP APP1
    out.extend_from_slice(&jpeg[2..]);  // rest of the original file

    std::fs::write(path, out).map_err(|e| format!("write failed: {e}"))?;
    Ok(())
}

/// Minimal XML text escaping for XMP string values.
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Convert a Unix timestamp (seconds) to ISO 8601 `"YYYY-MM-DDTHH:MM:SS"` —
/// the conventional XMP date format.
fn unix_secs_to_iso8601(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = unix_secs_to_ymdhms(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}")
}

/// Decompose a Unix timestamp (seconds) into `(year, month, day, hour, min, sec)`
/// in UTC, using only `std` (no chrono dependency).
fn unix_secs_to_ymdhms(secs: i64) -> (u64, u64, u64, u64, u64, u64) {
    // Days from Unix epoch to each month start (non-leap year)
    const DAYS_IN_MONTH: [u64; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

    let secs = secs.max(0) as u64;
    let time_of_day = secs % 86400;
    let total_days  = secs / 86400;

    let hour = time_of_day / 3600;
    let min  = (time_of_day % 3600) / 60;
    let sec  = time_of_day % 60;

    // Gregorian calendar calculation from day count.
    let mut year = 1970u64;
    let mut days = total_days;
    loop {
        let days_in_year = if is_leap(year) { 366 } else { 365 };
        if days < days_in_year { break; }
        days -= days_in_year;
        year += 1;
    }

    let mut month = 1u64;
    for (m, &d) in DAYS_IN_MONTH.iter().enumerate() {
        let dim = if m == 1 && is_leap(year) { 29 } else { d };
        if days < dim { break; }
        days -= dim;
        month += 1;
    }
    let day = days + 1;

    (year, month, day, hour, min, sec)
}

/// Convert a Unix timestamp (seconds) to the EXIF datetime format
/// `"YYYY:MM:DD HH:MM:SS"`.
fn unix_secs_to_exif_datetime(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = unix_secs_to_ymdhms(secs);
    format!("{y:04}:{mo:02}:{d:02} {h:02}:{mi:02}:{s:02}")
}

#[inline]
fn is_leap(year: u64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}



/// Encode an RGBA8 pixel buffer as JPEG and write it to `path`.
///
/// - `pixels`  — flat RGBA8 buffer (4 bytes per pixel, row-major).
/// - `width`   — image width in pixels.
/// - `height`  — image height in pixels.
/// - `path`    — absolute destination path (e.g. `/Users/…/export.jpg`).
/// - `quality` — JPEG quality 1–100. Pass 95 for "full quality" exports.
#[tauri::command]
pub async fn export_jpeg(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    path: String,
    quality: u8,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        inner_export(pixels, width, height, &path, quality)
    })
    .await
    .map_err(|e| format!("task panicked: {:?}", e))?
}

// ─── Core logic ───────────────────────────────────────────────────────────────

fn inner_export(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    path: &str,
    quality: u8,
) -> Result<(), String> {
    // Validate dimensions match buffer length.
    let expected = (width as usize) * (height as usize) * 4;
    if pixels.len() != expected {
        return Err(format!(
            "pixel buffer length {} does not match {}×{}×4 = {}",
            pixels.len(),
            width,
            height,
            expected
        ));
    }

    // Wrap into an ImageBuffer<Rgba<u8>, _> — zero-copy (borrows the Vec).
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_raw(width, height, pixels)
            .ok_or_else(|| "failed to create ImageBuffer from pixel data".to_string())?;

    // Drop alpha — JPEG does not support transparency.
    let rgb = DynamicImage::ImageRgba8(img).to_rgb8();

    // Encode to JPEG into an in-memory buffer first, then write atomically.
    let quality = quality.clamp(1, 100);
    let mut buf = Cursor::new(Vec::with_capacity(
        (width as usize) * (height as usize) / 4,
    ));
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
    DynamicImage::ImageRgb8(rgb)
        .write_with_encoder(encoder)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;

    // Ensure parent directory exists.
    if let Some(parent) = Path::new(path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create parent directory: {e}"))?;
    }

    // Write the JPEG bytes to disk.
    std::fs::write(path, buf.into_inner())
        .map_err(|e| format!("failed to write file: {e}"))?;

    Ok(())
}

// ─── Native export (full-res, f32 pipeline, no GPU) ───────────────────────────

// ─── Transform + Crop helpers ─────────────────────────────────────────────────

use crate::process::CropQuad;

/// Compute the 8 projective homography coefficients mapping the unit square
/// (0,0)-(1,1) to the given crop quad. For non-parallelogram quads this maps
/// straight lines in the output to straight lines in the source, giving true
/// perspective correction. For rectangles/parallelograms the denominator is 1
/// and the result is equivalent to the previous bilinear sampling.
///
/// Output order [a,b,c,d,e,f,g,h] so that for an output position (u,v):
///     W     = g*u + h*v + 1
///     src.x = (a*u + b*v + c) / W
///     src.y = (d*u + e*v + f) / W
///
/// Mirrors `computeCropHomography` in `src/lib/image/pipeline.ts` to guarantee
/// identical GPU/CPU results.
fn compute_crop_homography(crop: &CropQuad) -> [f32; 8] {
    let x0 = crop.tl.x;
    let y0 = crop.tl.y;
    let x1 = crop.tr.x;
    let y1 = crop.tr.y;
    let x2 = crop.bl.x;
    let y2 = crop.bl.y;
    let x3 = crop.br.x;
    let y3 = crop.br.y;

    // Solve for the projective map from the unit square (0,0)-(1,1) to the quad.
    // Mapping: src = ((a*u+b*v+c)/(g*u+h*v+1), (d*u+e*v+f)/(g*u+h*v+1)).
    // System for the perspective coefficients g and h:
    //   g*(x1-x3) + h*(x2-x3) = x0-x1-x2+x3
    //   g*(y1-y3) + h*(y2-y3) = y0-y1-y2+y3
    let a = x1 - x3;
    let b = x2 - x3;
    let rx = x0 - x1 - x2 + x3;
    let c = y1 - y3;
    let d = y2 - y3;
    let ry = y0 - y1 - y2 + y3;

    let det = a * d - b * c;
    let (g, h) = if det.abs() > 1e-10 {
        (
            (rx * d - b * ry) / det,
            (a * ry - rx * c) / det,
        )
    } else {
        (0.0, 0.0)
    };

    [
        (g + 1.0) * x1 - x0, // a
        (h + 1.0) * x2 - x0, // b
        x0,                  // c
        (g + 1.0) * y1 - y0, // d
        (h + 1.0) * y2 - y0, // e
        y0,                  // f
        g,                   // g
        h,                   // h
    ]
}

/// Evaluate the crop homography at output uv ∈ [0,1]², returning source coords
/// in the same normalized space as the crop quad.
fn apply_crop_homography(hmg: &[f32; 8], u: f32, v: f32) -> (f32, f32) {
    let w = hmg[6] * u + hmg[7] * v + 1.0;
    let x = (hmg[0] * u + hmg[1] * v + hmg[2]) / w;
    let y = (hmg[3] * u + hmg[4] * v + hmg[5]) / w;
    (x, y)
}

#[cfg(test)]
mod homography_tests {
    use super::{apply_crop_homography, compute_crop_homography, CropQuad};
    use crate::process::Point2D;

    fn approx_eq(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn maps_unit_square_corners_to_quad() {
        let crop = CropQuad {
            tl: Point2D { x: 0.1, y: 0.1 },
            tr: Point2D { x: 0.9, y: 0.15 },
            br: Point2D { x: 0.85, y: 0.95 },
            bl: Point2D { x: 0.15, y: 0.9 },
        };
        let h = compute_crop_homography(&crop);

        assert!(approx_eq(apply_crop_homography(&h, 0.0, 0.0).0, crop.tl.x));
        assert!(approx_eq(apply_crop_homography(&h, 0.0, 0.0).1, crop.tl.y));
        assert!(approx_eq(apply_crop_homography(&h, 1.0, 0.0).0, crop.tr.x));
        assert!(approx_eq(apply_crop_homography(&h, 1.0, 0.0).1, crop.tr.y));
        assert!(approx_eq(apply_crop_homography(&h, 1.0, 1.0).0, crop.br.x));
        assert!(approx_eq(apply_crop_homography(&h, 1.0, 1.0).1, crop.br.y));
        assert!(approx_eq(apply_crop_homography(&h, 0.0, 1.0).0, crop.bl.x));
        assert!(approx_eq(apply_crop_homography(&h, 0.0, 1.0).1, crop.bl.y));
    }

    #[test]
    fn preserves_straight_lines() {
        let crop = CropQuad {
            tl: Point2D { x: 0.3, y: 0.1 },
            tr: Point2D { x: 0.7, y: 0.1 },
            br: Point2D { x: 0.95, y: 0.9 },
            bl: Point2D { x: 0.05, y: 0.9 },
        };
        let h = compute_crop_homography(&crop);

        let a = apply_crop_homography(&h, 0.2, 0.5);
        let b = apply_crop_homography(&h, 0.5, 0.5);
        let c = apply_crop_homography(&h, 0.8, 0.5);

        let area = ((a.0 * (b.1 - c.1) + b.0 * (c.1 - a.1) + c.0 * (a.1 - b.1)) / 2.0).abs();
        assert!(area < 1e-6, "area should be ~0 for collinear points, got {}", area);
    }
}

#[cfg(test)]
mod transform_tests {
    use super::*;

    #[test]
    fn cover_zoom_matches_reference_vectors() {
        let cases: [(f32, f32, f32, f32, f32); 8] = [
            (0.0, 1.5, 0.0, 0.0, 1.0),
            (12.0, 1.5, 0.0, 0.0, 1.290015),
            (0.0, 1.5, 0.0, 0.4, 1.2),
            (0.0, 1.5, -0.3, 0.4, 1.35),
            (90.0, 1.5, 0.0, 0.4, 1.2),
            (90.0, 1.5, 0.2, 0.0, 1.1),
            (5.0, 1.5, 0.1, -0.2, 1.204299),
            (-97.0, 2.0 / 3.0, -0.25, 0.5, 1.550350),
        ];
        for (rotation, aspect, ph, pv, expected) in cases {
            let z = transform_cover_zoom(rotation, aspect, ph, pv);
            assert!(
                (z - expected).abs() < 1e-4,
                "({rotation}, {aspect}, {ph}, {pv}): expected {expected}, got {z}"
            );
        }
    }

    #[test]
    fn vertical_keystone_keeps_top_edge_and_magnifies_bottom() {
        const W: usize = 8;
        const H: usize = 4;
        // R = column index, G = row index.
        let mut src = vec![0.0_f32; W * H * 3];
        for y in 0..H {
            for x in 0..W {
                let idx = (y * W + x) * 3;
                src[idx] = x as f32;
                src[idx + 1] = y as f32;
            }
        }
        let transform = TransformParams {
            rotation: 0.0,
            flip_h: false,
            flip_v: false,
            zoom: 1.0,
            perspective_h: 0.0,
            perspective_v: 0.4,
        };

        let (out_w, out_h, dst) =
            apply_transform_and_crop(&src, W, H, &full_image_crop(), &transform);
        assert_eq!((out_w, out_h), (W, H));

        let pixel = |x: usize, y: usize| {
            let idx = (y * out_w + x) * 3;
            (dst[idx], dst[idx + 1])
        };
        let tol = 1e-3;

        // The top edge samples the full source width.
        let (tl_r, tl_g) = pixel(0, 0);
        assert!(tl_r.abs() < tol && tl_g.abs() < tol, "top-left: ({tl_r}, {tl_g})");
        let (tr_r, tr_g) = pixel(W - 1, 0);
        assert!(
            (tr_r - (W - 1) as f32).abs() < tol && tr_g.abs() < tol,
            "top-right: ({tr_r}, {tr_g})"
        );

        // The bottom edge is magnified, so its corner samples inward of the last column.
        let (br_r, _) = pixel(W - 1, H - 1);
        assert!(br_r < (W - 1) as f32 - tol, "bottom-right R: {br_r}");
    }
}

/// Compute the output dimensions for a crop operation.
/// The crop coordinates are normalized (0-1) relative to the SOURCE image dimensions,
/// even when rotation is applied (because the GPU uses UV-based rotation that doesn't
/// change the texture buffer dimensions).
fn compute_crop_dimensions(
    crop: &CropQuad,
    src_w: usize,
    src_h: usize,
) -> (usize, usize) {
    let sw = src_w as f32;
    let sh = src_h as f32;

    // Top edge length in pixels
    let top_len = ((crop.tr.x - crop.tl.x) * sw).hypot((crop.tr.y - crop.tl.y) * sh);
    // Bottom edge length
    let bot_len = ((crop.br.x - crop.bl.x) * sw).hypot((crop.br.y - crop.bl.y) * sh);
    // Left edge length
    let left_len = ((crop.bl.x - crop.tl.x) * sw).hypot((crop.bl.y - crop.tl.y) * sh);
    // Right edge length
    let right_len = ((crop.br.x - crop.tr.x) * sw).hypot((crop.br.y - crop.tr.y) * sh);

    let out_w = ((top_len + bot_len) / 2.0).round().max(1.0) as usize;
    let out_h = ((left_len + right_len) / 2.0).round().max(1.0) as usize;

    (out_w, out_h)
}

/// Sample a pixel from the source image using bilinear interpolation.
/// `x` and `y` are in pixel coordinates (can be fractional).
#[inline]
fn sample_bilinear(src: &[f32], src_w: usize, src_h: usize, x: f32, y: f32) -> [f32; 3] {
    // Clamp to valid range
    let x = x.clamp(0.0, (src_w - 1) as f32);
    let y = y.clamp(0.0, (src_h - 1) as f32);

    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(src_w - 1);
    let y1 = (y0 + 1).min(src_h - 1);

    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    // Get the four corner pixels
    let idx00 = (y0 * src_w + x0) * 3;
    let idx10 = (y0 * src_w + x1) * 3;
    let idx01 = (y1 * src_w + x0) * 3;
    let idx11 = (y1 * src_w + x1) * 3;

    let mut result = [0.0_f32; 3];
    for c in 0..3 {
        let p00 = src[idx00 + c];
        let p10 = src[idx10 + c];
        let p01 = src[idx01 + c];
        let p11 = src[idx11 + c];

        // Bilinear interpolation
        let top = p00 * (1.0 - fx) + p10 * fx;
        let bot = p01 * (1.0 - fx) + p11 * fx;
        result[c] = top * (1.0 - fy) + bot * fy;
    }

    result
}

/// Check if rotation results in a dimension swap (portrait↔landscape).
/// This is true when the nearest 90° step is an odd multiple (90°, 270°, etc.).
/// Fine rotation adjustments (±45°) don't change the swap state.
fn is_rotation_90_multiple(rotation: f32) -> bool {
    let nearest90 = (rotation / 90.0).round() as i32;
    // Odd multiples of 90° swap dimensions
    nearest90.rem_euclid(2) == 1
}

/// Smallest zoom at which every canvas corner, rotated and keystoned into the
/// source, stays inside it — no clamped pixels at the corners.
/// Must match `transformCoverZoom` in `src/lib/image/geometry.ts`.
fn transform_cover_zoom(
    rotation_deg: f32,
    src_aspect: f32,
    perspective_h: f32,
    perspective_v: f32,
) -> f32 {
    let swapped = is_rotation_90_multiple(rotation_deg);
    let canvas_w = if swapped { 1.0 } else { src_aspect };
    let canvas_h = if swapped { src_aspect } else { 1.0 };
    let (sin_a, cos_a) = rotation_deg.to_radians().sin_cos();

    let mut zoom = 1.0_f32;
    for (qx, qy) in [(-0.5_f32, -0.5_f32), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
        let px = qx * canvas_w;
        let py = qy * canvas_h;
        let sx = (px * cos_a - py * sin_a) / src_aspect;
        let sy = px * sin_a + py * cos_a;
        let needed = 2.0 * sx.abs().max(sy.abs()) - (perspective_h * qx + perspective_v * qy);
        zoom = zoom.max(needed);
    }
    zoom
}

/// Apply transform (rotation, zoom, keystone perspective, flips) and crop in a single pass.
///
/// The GPU pipeline works as follows:
/// 1. Transform shader rotates/zooms/keystones content via UV remapping
///    - When rotation is ±90°/±270°, the transform output has swapped dimensions
///    - Uses separate source/output aspect ratios for correct mapping
/// 2. Crop shader samples from the (visually transformed) buffer
///
/// So crop coordinates are normalized to the POST-ROTATION dimensions.
/// We need to:
/// 1. Determine post-rotation dimensions (swap w/h for 90°/270°)
/// 2. Compute crop output dimensions from those post-rotation dimensions
/// 3. For each output pixel, compute the crop quad sample position
/// 4. Apply inverse transform to map back to original source
///
/// Returns (output_width, output_height, result_pixels).
fn apply_transform_and_crop(
    src: &[f32],
    src_w: usize,
    src_h: usize,
    crop: &CropQuad,
    transform: &TransformParams,
) -> (usize, usize, Vec<f32>) {
    // Determine post-rotation dimensions
    let swap_dims = is_rotation_90_multiple(transform.rotation);
    let rot_w = if swap_dims { src_h } else { src_w };
    let rot_h = if swap_dims { src_w } else { src_h };

    // Output dimensions are computed from crop quad applied to POST-ROTATION dimensions
    let (out_w, out_h) = compute_crop_dimensions(crop, rot_w, rot_h);

    // Convert rotation from degrees to radians (matching GPU pipeline)
    let rotation_rad = transform.rotation * std::f32::consts::PI / 180.0;
    let cos_a = rotation_rad.cos();
    let sin_a = rotation_rad.sin();

    // Aspect ratios matching the GPU shader
    let src_aspect = src_w as f32 / src_h as f32;
    let out_aspect = rot_w as f32 / rot_h as f32;

    // Decide canvas physical extent in source-pixel units (matches transform.wgsl).
    // If output is in swapped orientation (out_aspect closer to 1/src_aspect than
    // to src_aspect), canvas extent is (1, src_aspect); otherwise (src_aspect, 1).
    let swapped_dist = (out_aspect - 1.0 / src_aspect).abs();
    let unswapped_dist = (out_aspect - src_aspect).abs();
    let is_swapped = swapped_dist < unswapped_dist;
    let canvas_w = if is_swapped { 1.0 } else { src_aspect };
    let canvas_h = if is_swapped { src_aspect } else { 1.0 };

    // Cover zoom keeps every canvas corner inside the source; the user's zoom
    // multiplies on top.
    let cover_zoom = transform_cover_zoom(
        transform.rotation,
        src_aspect,
        transform.perspective_h,
        transform.perspective_v,
    );
    let user_zoom = if transform.zoom > 0.0 { transform.zoom } else { 1.0 };
    let zoom = user_zoom * cover_zoom;

    let sw = src_w as f32;
    let sh = src_h as f32;

    let mut dst = vec![0.0_f32; out_w * out_h * 3];

    // Precompute the crop homography to match the GPU crop pass.
    let crop_hmg = compute_crop_homography(crop);

    for out_y in 0..out_h {
        let v = out_y as f32 / (out_h - 1).max(1) as f32;

        for out_x in 0..out_w {
            let u = out_x as f32 / (out_w - 1).max(1) as f32;

            // Apply flips to the UV coordinates.
            let u_flipped = if transform.flip_h { 1.0 - u } else { u };
            let v_flipped = if transform.flip_v { 1.0 - v } else { v };

            // Map output uv to the post-rotation normalized source space using the
            // projective homography. For rectangular/parallelogram quads this
            // degenerates to the previous bilinear mapping; for non-parallelogram
            // quads it preserves straight lines (perspective correction).
            let (crop_x, crop_y) = apply_crop_homography(&crop_hmg, u_flipped, v_flipped);

            // Replicate the GPU transform shader logic:
            // 1. Center the UV
            // 2. Apply zoom and keystone (projective divide)
            // 3. Map onto canvas physical extent (canvas_w, canvas_h)
            // 4. Inverse-rotate
            // 5. Map back to source UV using source physical extent (src_aspect, 1)

            let centered_x = crop_x - 0.5;
            let centered_y = crop_y - 0.5;

            let den = zoom
                + transform.perspective_h * centered_x
                + transform.perspective_v * centered_y;
            let zoomed_x = centered_x / den;
            let zoomed_y = centered_y / den;

            let px = zoomed_x * canvas_w;
            let py = zoomed_y * canvas_h;

            let rx = px * cos_a - py * sin_a;
            let ry = px * sin_a + py * cos_a;

            let src_norm_x = (rx / src_aspect) + 0.5;
            let src_norm_y = ry + 0.5;

            // Convert normalized source coordinates to pixel coordinates
            let src_px_x = src_norm_x * sw;
            let src_px_y = src_norm_y * sh;

            let pixel = sample_bilinear(src, src_w, src_h, src_px_x, src_px_y);

            let dst_idx = (out_y * out_w + out_x) * 3;
            dst[dst_idx] = pixel[0];
            dst[dst_idx + 1] = pixel[1];
            dst[dst_idx + 2] = pixel[2];
        }
    }

    (out_w, out_h, dst)
}

/// Full-image "identity" crop quad — all corners at image boundaries.
fn full_image_crop() -> CropQuad {
    use crate::process::Point2D;
    CropQuad {
        tl: Point2D { x: 0.0, y: 0.0 },
        tr: Point2D { x: 1.0, y: 0.0 },
        br: Point2D { x: 1.0, y: 1.0 },
        bl: Point2D { x: 0.0, y: 1.0 },
    }
}

// ─── Downscaling helpers ──────────────────────────────────────────────────────

/// Downscale an f32 RGB image using bilinear interpolation.
/// This produces smoother results than nearest-neighbor for the
/// aggressive downscales (0.25x, 0.5x) used in export.
fn downscale_bilinear(
    src: &[f32],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<f32> {
    let mut dst = vec![0.0_f32; dst_w * dst_h * 3];

    let scale_x = src_w as f32 / dst_w as f32;
    let scale_y = src_h as f32 / dst_h as f32;

    for dst_y in 0..dst_h {
        // Map destination center to source coordinate
        let src_y = (dst_y as f32 + 0.5) * scale_y - 0.5;

        for dst_x in 0..dst_w {
            let src_x = (dst_x as f32 + 0.5) * scale_x - 0.5;
            let pixel = sample_bilinear(src, src_w, src_h, src_x, src_y);

            let dst_idx = (dst_y * dst_w + dst_x) * 3;
            dst[dst_idx] = pixel[0];
            dst[dst_idx + 1] = pixel[1];
            dst[dst_idx + 2] = pixel[2];
        }
    }

    dst
}

// ─── Ordered dithering helpers ────────────────────────────────────────────────

/// Compute an 8×8 Bayer matrix threshold for position (x, y).
/// Returns a value in [-0.5, +0.5] (one 8-bit step = 1/255).
#[inline(always)]
fn bayer_8x8(x: usize, y: usize) -> f32 {
    let xb = (x % 8) as u32;
    let yb = (y % 8) as u32;
    // Bit-interleaved Bayer value (0..63).
    let mut v = 0u32;
    v |= (xb ^ yb) & 1;
    v |= (((xb >> 1) ^ yb) & 1) << 1;
    v |= ((xb ^ (yb >> 1)) & 1) << 2;
    v |= (((xb >> 2) ^ yb) & 1) << 3;
    v |= ((xb ^ (yb >> 2)) & 1) << 4;
    v |= (((xb >> 1) ^ (yb >> 1)) & 1) << 5;
    (v as f32 / 63.0) - 0.5
}

/// Convert f32 [0,1] to u8 [0,255] with an ordered-dither offset.
/// `dither` is in [-0.5, +0.5] (Bayer matrix output).
#[inline(always)]
fn f32_to_u8_dithered(v: f32, dither: f32) -> u8 {
    ((v * 255.0 + dither).round()).clamp(0.0, 255.0) as u8
}

// ─── Matting border ───────────────────────────────────────────────────────────

/// Compute the matting border thickness in pixels for a content image of the
/// given dimensions. `border_width` is a percentage of the shorter edge.
/// Returns 0 when disabled. Mirrors `borderPixelsForContent` in the GPU pipeline.
fn border_pixels(content_w: usize, content_h: usize, border_width: f32) -> usize {
    if !(border_width > 0.0) {
        return 0;
    }
    let shorter = content_w.min(content_h) as f32;
    ((border_width / 100.0) * shorter).round() as usize
}

/// Composite an f32 RGB content image into a larger image with a solid matte
/// around it. Returns `(final_w, final_h, rgb)`; when `bp == 0` the input is
/// returned unchanged. `color` is "black" or "white" (anything else → black).
/// Mirrors the GPU `border.wgsl` pass so preview and export match.
fn add_border(
    src: &[f32],
    content_w: usize,
    content_h: usize,
    border_width: f32,
    color: &str,
) -> (usize, usize, Vec<f32>) {
    let bp = border_pixels(content_w, content_h, border_width);
    if bp == 0 {
        return (content_w, content_h, src.to_vec());
    }

    let final_w = content_w + 2 * bp;
    let final_h = content_h + 2 * bp;
    let fill = if color == "white" { 1.0_f32 } else { 0.0_f32 };

    let mut dst = vec![fill; final_w * final_h * 3];
    for y in 0..content_h {
        let src_row = y * content_w * 3;
        let dst_row = ((y + bp) * final_w + bp) * 3;
        dst[dst_row..dst_row + content_w * 3]
            .copy_from_slice(&src[src_row..src_row + content_w * 3]);
    }

    (final_w, final_h, dst)
}

/// Decode a RAW file at full sensor resolution, process it through the CPU-side
/// colour pipeline in f32 precision, and write the result as a high-quality JPEG.
///
/// - `source_path` — absolute path to the RAW file on disk.
/// - `export_path` — user-chosen destination path for the JPEG.
/// - `edit`        — the fully-resolved edit parameters (serialized EffectiveEdit).
/// - `analysis`    — the negative analysis cached from the preview render, so the export
///                   normalizes like the preview. When null/None or stale, the full-res
///                   data is re-measured.
/// - `skip_wb`     — when true (film inversion), skip as-shot WB during decode.
/// - `quality`     — JPEG quality 1–100.
/// - `scale`       — output scale factor (0.25, 0.5, or 1.0). Defaults to 1.0 if omitted.
#[tauri::command]
pub async fn export_native(
    source_path: String,
    export_path: String,
    edit: EffectiveEdit,
    analysis: Option<NegativeAnalysis>,
    skip_wb: Option<bool>,
    quality: u8,
    scale: Option<f32>,
    metadata: Option<ExifMetadata>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        inner_export_native(
            &source_path,
            &export_path,
            &edit,
            analysis.as_ref(),
            skip_wb.unwrap_or(false),
            quality,
            scale.unwrap_or(1.0),
            metadata.as_ref(),
        )
    })
    .await
    .map_err(|e| format!("task panicked: {:?}", e))?
}

fn inner_export_native(
    source_path: &str,
    export_path: &str,
    edit: &EffectiveEdit,
    analysis: Option<&NegativeAnalysis>,
    skip_wb: bool,
    quality: u8,
    scale: f32,
    metadata: Option<&ExifMetadata>,
) -> Result<(), String> {
    // Validate scale factor — must be one of the supported values.
    let scale = if scale <= 0.0 || scale > 1.0 {
        1.0_f32
    } else {
        scale
    };
    // ── Decode RAW at full resolution (no max_px cap) ────────────────────────
    let raw = rawler::decode_file(source_path)
        .map_err(|e| format!("RAW decode failed: {e}"))?;

    let pw = raw.width;
    let ph = raw.height;
    let pixels = raw.pixels_u16();
    let blacks = raw.blacklevel.as_bayer_array();
    let whites = raw.whitelevel.as_bayer_array();

    // Usable image area (excludes masked/black sensor borders). Matches the
    // logic in `raw_decode` (raw.rs): the full sensor buffer includes
    // optically-black edge columns/rows that invert to a bright white band, so
    // the demosaicked output is cropped to this rectangle further below.
    let usable = raw.crop_area.or(raw.active_area);
    let (crop_x, crop_y, crop_w, crop_h) = match usable {
        Some(r) if r.d.w > 0 && r.d.h > 0 && r.p.x + r.d.w <= pw && r.p.y + r.d.h <= ph => {
            (r.p.x, r.p.y, r.d.w, r.d.h)
        }
        _ => (0usize, 0usize, pw, ph),
    };

    // As-shot WB (same logic as raw_decode in raw.rs)
    let wb_raw = raw.wb_coeffs;
    let wb_g = if wb_raw[1].is_finite() && wb_raw[1] > 0.001 {
        wb_raw[1]
    } else {
        1.0_f32
    };
    let wb_r = if skip_wb {
        1.0_f32
    } else if wb_raw[0].is_finite() && wb_raw[0] > 0.001 {
        wb_raw[0] / wb_g
    } else {
        1.0_f32
    };
    let wb_b = if skip_wb {
        1.0_f32
    } else if wb_raw[2].is_finite() && wb_raw[2] > 0.001 {
        wb_raw[2] / wb_g
    } else {
        1.0_f32
    };
    let wb_for_ch = |ch: usize| -> f32 {
        match ch {
            0 => wb_r,
            2 => wb_b,
            _ => 1.0_f32,
        }
    };

    // Channel normalizer (black-subtracted, WB-scaled, clamped 0–1)
    let norm_ch = |ch: usize, v: f32| -> f32 {
        let bl = blacks[ch.min(3)];
        let wl = whites[ch.min(3)];
        let norm = (v - bl).max(0.0) / (wl - bl).max(1.0);
        (norm * wb_for_ch(ch)).clamp(0.0, 1.0)
    };

    // ── Demosaic at full resolution ──────────────────────────────────────────
    // For Bayer (2×2) CFA: use AHD (Adaptive Homogeneity-Directed) demosaic
    // which produces full sensor-resolution output (minus a small border).
    // For X-Trans (6×6) or other exotic CFA: fall back to superpixel.
    // For already-demosaiced data (cpp == 3): straight normalisation.

    let (out_w, out_h, rgb_f32) = if raw.cpp == 3 {
        // Already-demosaiced (some DNGs)
        let bl = blacks[0];
        let wl = whites[0];
        let range = (wl - bl).max(1.0);
        let ow = pw;
        let oh = ph;
        let mut buf = vec![0.0_f32; ow * oh * 3];
        for y in 0..oh {
            for x in 0..ow {
                let i = y * pw + x;
                let r =
                    ((pixels[i * 3] as f32 - bl).max(0.0) / range * wb_for_ch(0)).clamp(0.0, 1.0);
                let g = ((pixels[i * 3 + 1] as f32 - bl).max(0.0) / range * wb_for_ch(1))
                    .clamp(0.0, 1.0);
                let b = ((pixels[i * 3 + 2] as f32 - bl).max(0.0) / range * wb_for_ch(2))
                    .clamp(0.0, 1.0);
                let base = (y * ow + x) * 3;
                buf[base] = r;
                buf[base + 1] = g;
                buf[base + 2] = b;
            }
        }
        (ow, oh, buf)
    } else {
        let cfa = &raw.camera.cfa;
        let cfa_w = cfa.width;
        let cfa_h = cfa.height;

        eprintln!("DEBUG export: CFA {}x{}, pattern: {}", cfa_w, cfa_h, cfa.name);
        eprintln!("DEBUG export: sensor {}x{}, cpp={}", pw, ph, raw.cpp);
        
        if cfa_w == 2 && cfa_h == 2 {
            // Bayer 2×2 — AHD full-resolution demosaic.
            let result = crate::demosaic::demosaic_ahd(pixels, pw, ph, |r, c| cfa.color_at(r, c), norm_ch);
            eprintln!("DEBUG export: AHD output {}x{}", result.0, result.1);
            result
        } else if cfa_w == 6 && cfa_h == 6 {
            // X-Trans 6×6 — bilinear full-resolution demosaic.
            let result = crate::demosaic::demosaic_xtrans_bilinear(pixels, pw, ph, |r, c| cfa.color_at(r, c), norm_ch);
            eprintln!("DEBUG export: X-Trans bilinear output {}x{}", result.0, result.1);
            result
        } else {
            // Other exotic CFA — superpixel fallback (produces smaller but correct image).
            let result = crate::demosaic::demosaic_superpixel(
                pixels,
                pw,
                ph,
                cfa_w,
                cfa_h,
                |r, c| cfa.color_at(r, c),
                norm_ch,
            );
            eprintln!("DEBUG export: superpixel output {}x{}", result.0, result.1);
            result
        }
    };

    // ── Crop to the usable sensor area ───────────────────────────────────────
    // Map the usable sensor rectangle into demosaic-output coordinates and drop
    // the masked border (which would otherwise invert to a bright white band).
    // Different demosaic paths trim a border or downsample, so account for the
    // per-path origin offset (`off`) and pixel divisor (`div`).
    let (off_x, off_y, div_x, div_y) = if raw.cpp == 3 {
        (0usize, 0usize, 1usize, 1usize)
    } else {
        let cfa = &raw.camera.cfa;
        if (cfa.width == 2 && cfa.height == 2) || (cfa.width == 6 && cfa.height == 6) {
            // AHD / X-Trans bilinear both trim a 3-pixel border on each side.
            (3, 3, 1, 1)
        } else {
            // Superpixel fallback: one output pixel per CFA tile.
            (0, 0, cfa.width, cfa.height)
        }
    };

    let ox0 = crop_x.saturating_sub(off_x) / div_x;
    let oy0 = crop_y.saturating_sub(off_y) / div_y;
    let ox1 = ((crop_x + crop_w).saturating_sub(off_x) / div_x).min(out_w);
    let oy1 = ((crop_y + crop_h).saturating_sub(off_y) / div_y).min(out_h);

    let (out_w, out_h, rgb_f32) = if ox0 < ox1 && oy0 < oy1 && (ox0 > 0 || oy0 > 0 || ox1 < out_w || oy1 < out_h) {
        let cw = ox1 - ox0;
        let ch = oy1 - oy0;
        let mut cropped = vec![0.0_f32; cw * ch * 3];
        for y in 0..ch {
            let src_row = ((oy0 + y) * out_w + ox0) * 3;
            let dst_row = (y * cw) * 3;
            cropped[dst_row..dst_row + cw * 3]
                .copy_from_slice(&rgb_f32[src_row..src_row + cw * 3]);
        }
        (cw, ch, cropped)
    } else {
        (out_w, out_h, rgb_f32)
    };

    // ── EXIF orientation ─────────────────────────────────────────────────────
    let orientation = read_exif_orientation(source_path);
    let (final_w, final_h, rgb_f32) = if orientation != 1 && orientation != 0 {
        // Build an RGB u16 image, apply orientation via the `image` crate, extract f32.
        let u16_data: Vec<u16> = rgb_f32
            .iter()
            .map(|&v| (v * 65535.0).round().clamp(0.0, 65535.0) as u16)
            .collect();
        let img_buf: ImageBuffer<Rgb<u16>, Vec<u16>> =
            ImageBuffer::from_raw(out_w as u32, out_h as u32, u16_data)
                .ok_or_else(|| "failed to build u16 image for rotation".to_string())?;

        let rotated =
            crate::raw::apply_orientation(DynamicImage::ImageRgb16(img_buf), orientation);
        let rgb16 = rotated.to_rgb16();
        let rw = rgb16.width() as usize;
        let rh = rgb16.height() as usize;
        let f32_data: Vec<f32> = rgb16
            .as_raw()
            .iter()
            .map(|&v| v as f32 / 65535.0)
            .collect();
        (rw, rh, f32_data)
    } else {
        (out_w, out_h, rgb_f32)
    };

    // Rebind as mutable for processing.
    let mut rgb_f32 = rgb_f32;

    // ── Process through the CPU pipeline (scene-linear RAW) ──────────────────
    process::process_image(&mut rgb_f32, final_w, final_h, edit, analysis, true);

    // ── Apply transform (rotation + flips) and crop in a single pass ─────────
    // This combined operation correctly handles the fact that crop coordinates
    // are defined in the visually-rotated space, matching the GPU pipeline.
    let crop = edit.crop_quad.as_ref().cloned().unwrap_or_else(full_image_crop);
    let (final_w, final_h, rgb_f32) = apply_transform_and_crop(
        &rgb_f32,
        final_w,
        final_h,
        &crop,
        &edit.transform,
    );

    // ── Downscale if scale < 1.0 ─────────────────────────────────────────────
    // Compute scaled dimensions, then use bilinear downsampling to reduce size.
    let (final_w, final_h, rgb_f32) = if scale < 1.0 {
        let scaled_w = ((final_w as f32 * scale).round() as usize).max(1);
        let scaled_h = ((final_h as f32 * scale).round() as usize).max(1);
        eprintln!(
            "DEBUG export: scaling {}x{} -> {}x{} (scale={})",
            final_w, final_h, scaled_w, scaled_h, scale
        );
        let downscaled = downscale_bilinear(&rgb_f32, final_w, final_h, scaled_w, scaled_h);
        (scaled_w, scaled_h, downscaled)
    } else {
        (final_w, final_h, rgb_f32)
    };

    // ── Optional matting border (applied after downscale so the matte is a
    // consistent percentage of the final exported resolution) ────────────────
    let (final_w, final_h, rgb_f32) = add_border(
        &rgb_f32,
        final_w,
        final_h,
        edit.inversion_params.border_width,
        &edit.inversion_params.border_color,
    );

    // ── Convert f32 [0,1] sRGB → u8 [0,255] with ordered dithering ─────────
    // Uses an 8×8 Bayer matrix to break up banding in smooth gradients
    // (sky, skin tones, etc.) that would otherwise appear after quantization.
    let u8_data: Vec<u8> = rgb_f32
        .chunks(3)
        .enumerate()
        .flat_map(|(i, pixel)| {
            let x = i % final_w;
            let y = i / final_w;
            let dither = bayer_8x8(x, y);
            [
                f32_to_u8_dithered(pixel[0], dither),
                f32_to_u8_dithered(pixel[1], dither),
                f32_to_u8_dithered(pixel[2], dither),
            ]
        })
        .collect();

    let img_buf: ImageBuffer<Rgb<u8>, Vec<u8>> =
        ImageBuffer::from_raw(final_w as u32, final_h as u32, u8_data)
            .ok_or_else(|| "failed to create output ImageBuffer".to_string())?;

    // ── JPEG encode + write ──────────────────────────────────────────────────
    let quality = quality.clamp(1, 100);
    let mut buf = Cursor::new(Vec::with_capacity(final_w * final_h / 4));
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
    DynamicImage::ImageRgb8(img_buf)
        .write_with_encoder(encoder)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;

    if let Some(parent) = Path::new(export_path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create parent directory: {e}"))?;
    }

    std::fs::write(export_path, buf.into_inner())
        .map_err(|e| format!("failed to write file: {e}"))?;

    // ── Inject EXIF metadata ─────────────────────────────────────────────────
    if let Some(meta) = metadata {
        inject_exif(export_path, meta);
    }

    Ok(())
}

// ─── Native export for JPEG/TIFF/PNG (full-res, f32 pipeline, no GPU) ─────────

/// Inverse sRGB transfer (companding): sRGB [0,1] → linear-light [0,1].
/// Mirrors `srgb_to_linear` in `invert.wgsl` so the Rust export path produces
/// the same upstream input the GPU pipeline sees when `isLinear = 0`.
#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Decode a non-RAW image (JPEG/TIFF/PNG/…) at full resolution, sRGB-expand to
/// linear f32, run it through the full `process_image` pipeline, apply transform
/// and crop, optionally downscale, and write the result as a high-quality JPEG.
///
/// This mirrors `export_native` for RAW files: the goal is parity between what
/// the user sees in the GPU preview (which decodes the cached ≤4000px preview
/// JPEG, lifts it to linear via the invert shader's `isLinear = 0` branch, and
/// runs the same colour pipeline) and the exported file at native resolution.
/// The cached preview bitmap is never touched here — the original file is
/// re-decoded so panos and other large composites export at full pixel count.
///
/// - `source_path` — absolute path to the original JPEG/TIFF/PNG on disk.
/// - `export_path` — user-chosen destination path for the JPEG.
/// - `edit`        — fully-resolved edit parameters (matches preview).
/// - `analysis`    — the negative analysis cached from the preview render (preserved
///                   so the invert path matches what the user sees). When None or
///                   stale, `process_image` re-measures the full-res data.
/// - `quality`     — JPEG quality 1–100.
/// - `scale`       — output scale factor (0.25, 0.5, or 1.0). Defaults to 1.0.
#[tauri::command]
pub async fn export_image_native(
    source_path: String,
    export_path: String,
    edit: EffectiveEdit,
    analysis: Option<NegativeAnalysis>,
    quality: u8,
    scale: Option<f32>,
    metadata: Option<ExifMetadata>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        inner_export_image_native(
            &source_path,
            &export_path,
            &edit,
            analysis.as_ref(),
            quality,
            scale.unwrap_or(1.0),
            metadata.as_ref(),
        )
    })
    .await
    .map_err(|e| format!("task panicked: {:?}", e))?
}

fn inner_export_image_native(
    source_path: &str,
    export_path: &str,
    edit: &EffectiveEdit,
    analysis: Option<&NegativeAnalysis>,
    quality: u8,
    scale: f32,
    metadata: Option<&ExifMetadata>,
) -> Result<(), String> {
    let scale = if scale <= 0.0 || scale > 1.0 {
        1.0_f32
    } else {
        scale
    };

    // ── Decode at full resolution ────────────────────────────────────────────
    // Handles JPEG, TIFF (including 16-bit), PNG, BMP, WebP, … with raised
    // allocation limits so full-res 16-bit panos decode (the default 512 MiB
    // `image` cap rejects them).
    // It does NOT auto-apply EXIF orientation, so we do it ourselves below.
    let img = crate::decode::decode_image(source_path)?;

    // ── EXIF orientation (matches preview-generation path in thumb.rs) ──────
    let orientation = read_exif_orientation(source_path);
    let img = if orientation != 1 && orientation != 0 {
        apply_orientation(img, orientation)
    } else {
        img
    };

    // ── sRGB-expand to linear f32 ──────────────────────────────────────────
    // This matches the GPU pipeline: when `isLinear = 0`, the invert shader
    // does sRGB→linear before any downstream stage. `process_image` expects
    // linear input (the RAW path produces linear from demosaic).
    //
    // For 16-bit sources we expand directly from the 16-bit samples with a
    // 65536-entry LUT so the full tonal precision survives into the f32
    // pipeline.  This matters for C-41 negatives: the orange mask squeezes the
    // blue channel into a tiny band near black, and an intermediate 8-bit
    // round-trip (`to_rgb8`) would posterise it before the per-channel
    // normalization stretch, reintroducing banding.  8-bit sources keep the
    // fast 256-entry path.
    let is_16bit = matches!(
        img.color(),
        image::ColorType::Rgb16
            | image::ColorType::Rgba16
            | image::ColorType::L16
            | image::ColorType::La16
    );

    let (final_w, final_h, mut rgb_f32) = if is_16bit {
        let rgb16 = img.to_rgb16();
        let w = rgb16.width() as usize;
        let h = rgb16.height() as usize;
        // 65536-entry sRGB→linear LUT keyed on the 16-bit sample value.
        let lut: Vec<f32> = (0..=u16::MAX)
            .map(|v| srgb_to_linear(v as f32 / 65535.0))
            .collect();
        let f32s: Vec<f32> = rgb16.as_raw().par_iter().map(|&v| lut[v as usize]).collect();
        (w, h, f32s)
    } else {
        let rgb8 = img.to_rgb8();
        let w = rgb8.width() as usize;
        let h = rgb8.height() as usize;
        // 256-entry sRGB→linear LUT. Source pixels are u8.
        let lut: [f32; 256] = std::array::from_fn(|i| srgb_to_linear(i as f32 / 255.0));
        let f32s: Vec<f32> = rgb8.as_raw().par_iter().map(|&b| lut[b as usize]).collect();
        (w, h, f32s)
    };
    drop(img);

    // ── Process through the CPU pipeline (same code path as RAW export) ─────
    // The image is display-referred: sRGB-expanded above, not scene-linear.
    process::process_image(&mut rgb_f32, final_w, final_h, edit, analysis, false);

    // ── Transform + crop (rotation, flips, crop quad) ───────────────────────
    let crop = edit
        .crop_quad
        .as_ref()
        .cloned()
        .unwrap_or_else(full_image_crop);
    let (final_w, final_h, rgb_f32) =
        apply_transform_and_crop(&rgb_f32, final_w, final_h, &crop, &edit.transform);

    // ── Optional downscale (0.25, 0.5) ──────────────────────────────────────
    let (final_w, final_h, rgb_f32) = if scale < 1.0 {
        let scaled_w = ((final_w as f32 * scale).round() as usize).max(1);
        let scaled_h = ((final_h as f32 * scale).round() as usize).max(1);
        let downscaled = downscale_bilinear(&rgb_f32, final_w, final_h, scaled_w, scaled_h);
        (scaled_w, scaled_h, downscaled)
    } else {
        (final_w, final_h, rgb_f32)
    };

    // ── Optional matting border (applied after downscale so the matte is a
    // consistent percentage of the final exported resolution) ────────────────
    let (final_w, final_h, rgb_f32) = add_border(
        &rgb_f32,
        final_w,
        final_h,
        edit.inversion_params.border_width,
        &edit.inversion_params.border_color,
    );

    // ── f32 [0,1] sRGB → u8 with 8×8 Bayer ordered dither ───────────────────
    let u8_data: Vec<u8> = rgb_f32
        .chunks(3)
        .enumerate()
        .flat_map(|(i, pixel)| {
            let x = i % final_w;
            let y = i / final_w;
            let dither = bayer_8x8(x, y);
            [
                f32_to_u8_dithered(pixel[0], dither),
                f32_to_u8_dithered(pixel[1], dither),
                f32_to_u8_dithered(pixel[2], dither),
            ]
        })
        .collect();

    let img_buf: ImageBuffer<Rgb<u8>, Vec<u8>> =
        ImageBuffer::from_raw(final_w as u32, final_h as u32, u8_data)
            .ok_or_else(|| "failed to create output ImageBuffer".to_string())?;

    // ── JPEG encode + write ─────────────────────────────────────────────────
    let quality = quality.clamp(1, 100);
    let mut buf = Cursor::new(Vec::with_capacity(final_w * final_h / 4));
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
    DynamicImage::ImageRgb8(img_buf)
        .write_with_encoder(encoder)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;

    if let Some(parent) = Path::new(export_path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create parent directory: {e}"))?;
    }

    std::fs::write(export_path, buf.into_inner())
        .map_err(|e| format!("failed to write file: {e}"))?;

    // ── Inject EXIF metadata ─────────────────────────────────────────────────
    if let Some(meta) = metadata {
        inject_exif(export_path, meta);
    }

    Ok(())
}
