use crate::fs_util::{create_non_indexed_file, ext_lower, write_non_indexed_bytes, DiscoveredFile};
use crate::models::{HaybaleIndex, HaybaleStats, HaybaleTile, PackOptions, ProgressUpdate};
use anyhow::{Context, Result};
use chrono::Utc;
use image::codecs::avif::AvifEncoder;
use image::codecs::gif::GifDecoder;
use image::imageops::{self, FilterType};
use image::{AnimationDecoder, DynamicImage, GenericImageView, Rgba, RgbaImage};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

struct PreparedTile {
    abs_path: PathBuf,
    rel_path: String,
    orig_name: String,
    orig_w: u32,
    orig_h: u32,
    orig_bytes: u64,
    sha256_short: String,
    has_alpha: bool,
    tile: RgbaImage,
}

pub struct HaybaleBatchOutcome {
    pub created_files: Vec<PathBuf>,
    pub processed_originals: Vec<PathBuf>,
    pub orig_bytes: u64,
    pub avif_bytes: u64,
    pub skipped: Vec<(PathBuf, String)>,
    pub errors: Vec<(PathBuf, String)>,
}

fn is_animated_gif(path: &Path) -> bool {
    let Ok(f) = File::open(path) else {
        return false;
    };
    let Ok(dec) = GifDecoder::new(BufReader::new(f)) else {
        return false;
    };
    dec.into_frames().take(2).count() > 1
}

/// Trims either transparent margins or a uniform border sampled from the 4 corners.
/// Returns (cropped_rgba, optional_detected_bg_rgb, has_meaningful_alpha).
pub fn trim_image(rgba: &RgbaImage, tol: u8) -> (RgbaImage, Option<[u8; 3]>, bool) {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return (rgba.clone(), None, false);
    }

    let min_alpha = rgba.pixels().map(|p| p[3]).min().unwrap_or(255);
    if min_alpha < 250 {
        let mut min_x = w;
        let mut min_y = h;
        let mut max_x = 0u32;
        let mut max_y = 0u32;
        let mut found = false;

        for (x, y, p) in rgba.enumerate_pixels() {
            if p[3] > 16 {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }

        if found {
            let cropped =
                imageops::crop_imm(rgba, min_x, min_y, max_x - min_x + 1, max_y - min_y + 1)
                    .to_image();
            let cropped_min_a = cropped.pixels().map(|p| p[3]).min().unwrap_or(255);
            return (cropped, None, cropped_min_a < 250);
        }
        return (rgba.clone(), None, true);
    }

    // Sample 4 corners and compute per-channel median
    let corners = [
        rgba.get_pixel(0, 0).0,
        rgba.get_pixel(w - 1, 0).0,
        rgba.get_pixel(0, h - 1).0,
        rgba.get_pixel(w - 1, h - 1).0,
    ];

    let mut bg = [0u8; 3];
    for ch in 0..3 {
        let mut vals = [corners[0][ch], corners[1][ch], corners[2][ch], corners[3][ch]];
        vals.sort_unstable();
        bg[ch] = vals[1];
    }

    let corners_agree = corners.iter().all(|c| {
        (0..3).all(|ch| c[ch].abs_diff(bg[ch]) <= tol)
    });

    if !corners_agree {
        return (rgba.clone(), None, false);
    }

    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;

    for (x, y, p) in rgba.enumerate_pixels() {
        let differs = (0..3).any(|ch| p[ch].abs_diff(bg[ch]) > tol);
        if differs {
            found = true;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }

    if found {
        let cropped =
            imageops::crop_imm(rgba, min_x, min_y, max_x - min_x + 1, max_y - min_y + 1)
                .to_image();
        (cropped, Some(bg), false)
    } else {
        (rgba.clone(), Some(bg), false)
    }
}

/// Normalizes an image into an exact `tile_size x tile_size` tile.
pub fn render_tile(img: &DynamicImage, opts: &PackOptions) -> (RgbaImage, bool) {
    let rgba = img.to_rgba8();
    let (trimmed, bg, has_alpha) = trim_image(&rgba, opts.trim_tolerance);
    let (tw, th) = trimmed.dimensions();
    let size = opts.tile_size.max(16);

    if tw == 0 || th == 0 {
        return (RgbaImage::new(size, size), has_alpha);
    }

    if opts.crop_fill {
        let s = (size as f32 / tw as f32).max(size as f32 / th as f32);
        let nw = ((tw as f32 * s).round() as u32).max(size);
        let nh = ((th as f32 * s).round() as u32).max(size);
        let resized = imageops::resize(&trimmed, nw, nh, FilterType::Lanczos3);
        let x = (nw - size) / 2;
        let y = 0; // Top-anchored to keep faces/subjects in frame
        let tile = imageops::crop_imm(&resized, x, y, size, size).to_image();
        (tile, has_alpha)
    } else {
        let margin = opts.margin_fraction.clamp(0.0, 0.4);
        let inner = ((size as f32) * (1.0 - 2.0 * margin)).round().max(1.0);
        let s = (inner / tw as f32).min(inner / th as f32);
        let nw = ((tw as f32 * s).round() as u32).max(1);
        let nh = ((th as f32 * s).round() as u32).max(1);
        let resized = imageops::resize(&trimmed, nw, nh, FilterType::Lanczos3);

        let fill = if has_alpha {
            Rgba([0, 0, 0, 0])
        } else if let Some(c) = bg {
            Rgba([c[0], c[1], c[2], 255])
        } else {
            Rgba([24, 24, 28, 255])
        };

        let mut canvas = RgbaImage::from_pixel(size, size, fill);
        let ox = (size.saturating_sub(nw) / 2) as i64;
        let oy = (size.saturating_sub(nh) / 2) as i64;
        imageops::overlay(&mut canvas, &resized, ox, oy);
        (canvas, has_alpha)
    }
}

pub fn run_haybale_batch(
    images: &[DiscoveredFile],
    out_dir: &Path,
    opts: &PackOptions,
    progress_tx: Option<&Sender<ProgressUpdate>>,
) -> Result<HaybaleBatchOutcome> {
    let mut outcome = HaybaleBatchOutcome {
        created_files: Vec::new(),
        processed_originals: Vec::new(),
        orig_bytes: 0,
        avif_bytes: 0,
        skipped: Vec::new(),
        errors: Vec::new(),
    };

    if images.is_empty() {
        return Ok(outcome);
    }

    if let Some(tx) = progress_tx {
        let _ = tx.send(ProgressUpdate::Stage(format!(
            "Decoding & normalizing {} image(s) into {}x{}px tiles...",
            images.len(),
            opts.tile_size,
            opts.tile_size
        )));
    }

    // Parallel decode + normalize
    let results: Vec<std::result::Result<PreparedTile, (PathBuf, String, bool)>> = images
        .par_iter()
        .map(|df| {
            if opts.skip_animated && ext_lower(&df.abs_path) == "gif" && is_animated_gif(&df.abs_path) {
                return Err((df.abs_path.clone(), "Skipped animated GIF".to_string(), true));
            }

            let raw_bytes = fs::read(&df.abs_path)
                .map_err(|e| (df.abs_path.clone(), format!("Read failed: {e}"), false))?;
            let hash = hex::encode(Sha256::digest(&raw_bytes));
            let sha_short = hash[..12.min(hash.len())].to_string();

            let img = crate::avif_decode::load_image(&raw_bytes)
                .map_err(|e| (df.abs_path.clone(), format!("Decode failed: {e}"), false))?;
            let (orig_w, orig_h) = img.dimensions();
            let (tile, has_alpha) = render_tile(&img, opts);
            let orig_name = df
                .abs_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image")
                .to_string();

            Ok(PreparedTile {
                abs_path: df.abs_path.clone(),
                rel_path: df.rel_path.clone(),
                orig_name,
                orig_w,
                orig_h,
                orig_bytes: df.size,
                sha256_short: sha_short,
                has_alpha,
                tile,
            })
        })
        .collect();

    let mut prepared = Vec::new();
    for res in results {
        match res {
            Ok(t) => prepared.push(t),
            Err((p, reason, is_skip)) => {
                if is_skip {
                    outcome.skipped.push((p, reason));
                } else {
                    outcome.errors.push((p, reason));
                }
            }
        }
    }

    if prepared.is_empty() {
        return Ok(outcome);
    }

    let (cols, rows) = opts.grid.cols_rows();
    let cap = opts.grid.capacity();
    let tile_size = opts.tile_size.max(16);
    let stamp = Utc::now().format("%Y%m%d_%H%M%S").to_string();
    let total_sheets = prepared.len().div_ceil(cap);

    for (sheet_idx, chunk) in prepared.chunks(cap).enumerate() {
        let sheet_num = sheet_idx + 1;
        if let Some(tx) = progress_tx {
            let _ = tx.send(ProgressUpdate::Progress {
                done: sheet_idx,
                total: total_sheets,
                detail: format!(
                    "Encoding Haybale sheet {sheet_num}/{total_sheets} ({} tiles, {}x{} grid)...",
                    chunk.len(),
                    cols,
                    rows
                ),
            });
        }

        let any_alpha = chunk.iter().any(|t| t.has_alpha);
        let canvas_w = cols * tile_size;
        let canvas_h = rows * tile_size;
        let bg_pixel = if any_alpha {
            Rgba([0, 0, 0, 0])
        } else {
            Rgba([18, 18, 22, 255])
        };
        let mut canvas = RgbaImage::from_pixel(canvas_w, canvas_h, bg_pixel);

        let mut tiles_meta = Vec::with_capacity(chunk.len());
        let mut sheet_orig_bytes = 0u64;

        for (i, item) in chunk.iter().enumerate() {
            let col = (i as u32) % cols;
            let row = (i as u32) / cols;
            let x = col * tile_size;
            let y = row * tile_size;
            imageops::overlay(&mut canvas, &item.tile, x as i64, y as i64);

            sheet_orig_bytes += item.orig_bytes;
            tiles_meta.push(HaybaleTile {
                index: i,
                row,
                col,
                x,
                y,
                w: tile_size,
                h: tile_size,
                original_name: item.orig_name.clone(),
                original_rel_path: item.rel_path.clone(),
                orig_width: item.orig_w,
                orig_height: item.orig_h,
                orig_bytes: item.orig_bytes,
                sha256_short: item.sha256_short.clone(),
                note: String::new(),
            });
        }

        let base_name = unique_haybale_stem(out_dir, &stamp, sheet_num);
        let avif_name = format!("{base_name}.avif");
        let avif_path = out_dir.join(&avif_name);
        let idx_path = out_dir.join(format!("{base_name}.haybale.json"));
        let tmp_avif_path = out_dir.join(format!("{base_name}.haycube_tmp.avif"));

        let dyn_img = if any_alpha {
            DynamicImage::ImageRgba8(canvas)
        } else {
            DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(canvas).to_rgb8())
        };

        {
            let file = create_non_indexed_file(&tmp_avif_path)?;
            let writer = BufWriter::new(file);
            let encoder = AvifEncoder::new_with_speed_quality(
                writer,
                opts.avif_speed.clamp(1, 10),
                opts.avif_quality.clamp(1, 100),
            );
            dyn_img
                .write_with_encoder(encoder)
                .with_context(|| format!("AVIF encoding failed for {}", avif_path.display()))?;
        }

        if avif_path.exists() {
            let _ = fs::remove_file(&avif_path);
        }
        fs::rename(&tmp_avif_path, &avif_path)?;

        let avif_bytes = fs::metadata(&avif_path)?.len();
        let savings_percent = if sheet_orig_bytes > 0 {
            100.0 * (1.0 - (avif_bytes as f64 / sheet_orig_bytes as f64))
        } else {
            0.0
        };

        let index = HaybaleIndex {
            version: 1,
            created_utc: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            atlas_file: avif_name,
            grid_cols: cols,
            grid_rows: rows,
            tile_size,
            total_tiles: tiles_meta.len(),
            note: opts.batch_note.clone(),
            tags: opts.batch_tags.clone(),
            stats: HaybaleStats {
                original_count: tiles_meta.len(),
                original_bytes: sheet_orig_bytes,
                avif_bytes,
                savings_percent,
            },
            tiles: tiles_meta,
        };

        let json_bytes = serde_json::to_vec_pretty(&index)?;
        write_non_indexed_bytes(&idx_path, &json_bytes)?;

        outcome.orig_bytes += sheet_orig_bytes;
        outcome.avif_bytes += avif_bytes;
        outcome.created_files.push(avif_path);
        outcome.created_files.push(idx_path);
        for item in chunk {
            outcome.processed_originals.push(item.abs_path.clone());
        }
    }

    if let Some(tx) = progress_tx {
        let _ = tx.send(ProgressUpdate::Progress {
            done: total_sheets,
            total: total_sheets,
            detail: "Haybale packing complete.".to_string(),
        });
    }

    Ok(outcome)
}

fn unique_haybale_stem(dir: &Path, stamp: &str, seq: usize) -> String {
    let mut attempt = 0usize;
    loop {
        let stem = if attempt == 0 {
            format!("haybale_{stamp}_{seq:03}")
        } else {
            format!("haybale_{stamp}_{seq:03}_{attempt}")
        };
        if !dir.join(format!("{stem}.avif")).exists()
            && !dir.join(format!("{stem}.haybale.json")).exists()
        {
            return stem;
        }
        attempt += 1;
    }
}

pub fn load_haybale_index(path: &Path) -> Result<HaybaleIndex> {
    let raw = fs::read(path).with_context(|| format!("Failed reading {}", path.display()))?;
    let idx: HaybaleIndex =
        serde_json::from_slice(&raw).with_context(|| format!("Invalid haybale index {}", path.display()))?;
    Ok(idx)
}

pub fn save_haybale_index(path: &Path, idx: &HaybaleIndex) -> Result<()> {
    let json_bytes = serde_json::to_vec_pretty(idx)?;
    write_non_indexed_bytes(path, &json_bytes)
}

/// Unpacks a Haybale (`.haybale.json` + `.avif` atlas) back into individual PNG tiles
/// using the built-in pure-Rust AVIF decoder.
pub fn unpack_haybale(index_path: &Path, dest_dir: &Path) -> Result<usize> {
    let idx = load_haybale_index(index_path)?;
    let parent = index_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let atlas_path = parent.join(&idx.atlas_file);
    if !atlas_path.exists() {
        anyhow::bail!("Atlas file not found: {}", atlas_path.display());
    }

    let avif_bytes = fs::read(&atlas_path)
        .with_context(|| format!("Failed reading atlas {}", atlas_path.display()))?;
    let atlas_img = crate::avif_decode::decode_avif(&avif_bytes)
        .context("Failed decoding Haybale AVIF atlas")?
        .to_rgba8();

    fs::create_dir_all(dest_dir)?;
    let mut extracted = 0usize;
    for tile in &idx.tiles {
        if tile.x + tile.w > atlas_img.width() || tile.y + tile.h > atlas_img.height() {
            continue;
        }
        let sub = imageops::crop_imm(&atlas_img, tile.x, tile.y, tile.w, tile.h).to_image();
        let safe_rel = crate::sugarcube::sanitize_rel_path(&tile.original_rel_path);
        let mut target = dest_dir.join(safe_rel);
        target.set_extension("png");
        if let Some(p) = target.parent() {
            fs::create_dir_all(p)?;
        }
        DynamicImage::ImageRgba8(sub).save(&target)?;
        extracted += 1;
    }
    Ok(extracted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::GridSize;

    #[test]
    fn trim_uniform_border_works() {
        let mut img = RgbaImage::from_pixel(60, 60, Rgba([240, 240, 240, 255]));
        for y in 20..40 {
            for x in 15..45 {
                img.put_pixel(x, y, Rgba([20, 100, 220, 255]));
            }
        }
        let (trimmed, bg, has_alpha) = trim_image(&img, 18);
        assert_eq!(trimmed.dimensions(), (30, 20));
        assert_eq!(bg, Some([240, 240, 240]));
        assert!(!has_alpha);
    }

    #[test]
    fn haybale_packs_avif_and_index() {
        let tmp = std::env::temp_dir().join(format!(
            "haycube_test_hb_{}",
            Utc::now().timestamp_nanos_opt().unwrap_or(1)
        ));
        fs::create_dir_all(&tmp).unwrap();

        let mut inputs = Vec::new();
        for i in 0..3 {
            let p = tmp.join(format!("img_{i}.png"));
            let mut img = RgbaImage::from_pixel(128, 128, Rgba([255, 255, 255, 255]));
            for y in 32..96 {
                for x in 32..96 {
                    img.put_pixel(x, y, Rgba([50 * (i as u8 + 1), 120, 200, 255]));
                }
            }
            DynamicImage::ImageRgba8(img).save(&p).unwrap();
            let size = fs::metadata(&p).unwrap().len();
            inputs.push(DiscoveredFile {
                abs_path: p,
                rel_path: format!("img_{i}.png"),
                size,
                kind: crate::fs_util::FileKind::Image,
            });
        }

        let mut opts = PackOptions::default();
        opts.grid = GridSize::Grid5x5;
        opts.tile_size = 64;
        opts.avif_speed = 8;
        opts.batch_note = "test batch".to_string();

        let out = run_haybale_batch(&inputs, &tmp, &opts, None).unwrap();
        assert_eq!(out.created_files.len(), 2);
        assert!(out.created_files[0].exists());
        assert!(out.created_files[1].exists());

        let idx = load_haybale_index(&out.created_files[1]).unwrap();
        assert_eq!(idx.grid_cols, 5);
        assert_eq!(idx.grid_rows, 5);
        assert_eq!(idx.tile_size, 64);
        assert_eq!(idx.total_tiles, 3);
        assert_eq!(idx.tiles[2].col, 2);
        assert_eq!(idx.tiles[2].row, 0);
        assert_eq!(idx.tiles[2].x, 128);
        assert_eq!(idx.note, "test batch");
        assert_eq!(idx.tiles[2].note, "");

        let _ = fs::remove_dir_all(&tmp);
    }
}
