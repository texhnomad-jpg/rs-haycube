//! Pure-Rust AVIF decoding (avif-parse for the container, rav1d for the AV1 data).
//!
//! The `image` crate can only *encode* AVIF without a native C library, so existing
//! `.avif` files are decoded here and handed to Haybale like any other image.

use anyhow::{anyhow, bail, Result};
use image::{DynamicImage, RgbImage, RgbaImage};
use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::Dav1dSequenceHeader;
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};
use std::io::Cursor;
use std::mem::MaybeUninit;
use std::ptr::NonNull;

/// Refuse absurdly large frames (width * height) to avoid running out of memory.
const MAX_PIXELS: u32 = 120_000_000;

pub fn is_avif(bytes: &[u8]) -> bool {
    bytes.len() > 16
        && &bytes[4..8] == b"ftyp"
        && bytes[8..bytes.len().min(64)]
            .windows(4)
            .any(|w| w == b"avif" || w == b"avis")
}

/// Loads any supported image, routing AVIF through the pure-Rust decoder.
pub fn load_image(bytes: &[u8]) -> Result<DynamicImage> {
    if is_avif(bytes) {
        decode_avif(bytes)
    } else {
        Ok(image::load_from_memory(bytes)?)
    }
}

struct Decoded {
    w: usize,
    h: usize,
    bpc: u32,
    layout: u32, // 0 = I400, 1 = I420, 2 = I422, 3 = I444
    mtrx: u32,
    full_range: bool,
    y: Vec<u16>,
    u: Vec<u16>,
    v: Vec<u16>,
    cw: usize,
}

pub fn decode_avif(bytes: &[u8]) -> Result<DynamicImage> {
    let avif = avif_parse::read_avif(&mut Cursor::new(bytes))
        .map_err(|e| anyhow!("Invalid AVIF container: {e:?}"))?;

    let color = decode_av1(&avif.primary_item)?;
    let alpha = match &avif.alpha_item {
        Some(a) => Some(decode_av1(a)?),
        None => None,
    };

    let (w, h) = (color.w, color.h);
    let mut rgb = vec![0u8; w * h * 3];
    yuv_to_rgb(&color, &mut rgb);

    if let Some(a) = alpha {
        if a.w != w || a.h != h {
            bail!("Alpha plane size does not match the color plane");
        }
        let mut rgba = vec![0u8; w * h * 4];
        let shift = a.bpc - 8;
        for i in 0..w * h {
            let raw = a.y[i] as i32;
            let a8 = if a.full_range {
                (raw >> shift).clamp(0, 255)
            } else {
                (((raw - (16 << shift)) * 255) / (219 << shift)).clamp(0, 255)
            } as u32;
            let (mut r, mut g, mut b) = (rgb[i * 3] as u32, rgb[i * 3 + 1] as u32, rgb[i * 3 + 2] as u32);
            if avif.premultiplied_alpha && a8 > 0 && a8 < 255 {
                r = (r * 255 / a8).min(255);
                g = (g * 255 / a8).min(255);
                b = (b * 255 / a8).min(255);
            }
            rgba[i * 4] = r as u8;
            rgba[i * 4 + 1] = g as u8;
            rgba[i * 4 + 2] = b as u8;
            rgba[i * 4 + 3] = a8 as u8;
        }
        let img = RgbaImage::from_raw(w as u32, h as u32, rgba)
            .ok_or_else(|| anyhow!("Bad RGBA buffer"))?;
        return Ok(DynamicImage::ImageRgba8(img));
    }

    let img =
        RgbImage::from_raw(w as u32, h as u32, rgb).ok_or_else(|| anyhow!("Bad RGB buffer"))?;
    Ok(DynamicImage::ImageRgb8(img))
}

fn yuv_to_rgb(d: &Decoded, out: &mut [u8]) {
    let max = ((1u32 << d.bpc) - 1) as f32;
    let shift = d.bpc - 8;
    let (kr, kb) = match d.mtrx {
        1 => (0.2126f32, 0.0722f32),          // BT.709
        9 | 10 => (0.2627, 0.0593),           // BT.2020
        _ => (0.299, 0.114),                  // BT.601 / unspecified (what ravif writes)
    };
    let kg = 1.0 - kr - kb;

    let (y_off, y_scale, c_off, c_scale) = if d.full_range {
        (0.0, max, (1u32 << (d.bpc - 1)) as f32, max)
    } else {
        (
            (16u32 << shift) as f32,
            (219u32 << shift) as f32,
            (128u32 << shift) as f32,
            (224u32 << shift) as f32,
        )
    };

    let (sx, sy) = match d.layout {
        1 => (1, 1), // 4:2:0
        2 => (1, 0), // 4:2:2
        _ => (0, 0),
    };

    for py in 0..d.h {
        for px in 0..d.w {
            let yv = d.y[py * d.w + px] as f32;
            let o = (py * d.w + px) * 3;
            if d.layout == 0 {
                let l = (((yv - y_off) / y_scale).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                out[o] = l;
                out[o + 1] = l;
                out[o + 2] = l;
                continue;
            }
            let ci = (py >> sy) * d.cw + (px >> sx);
            let uv = d.u[ci] as f32;
            let vv = d.v[ci] as f32;

            let (r, g, b) = if d.mtrx == 0 {
                // Identity matrix: planes are G, B, R at full range.
                (vv / max, yv / max, uv / max)
            } else {
                let y = (yv - y_off) / y_scale;
                let cb = (uv - c_off) / c_scale;
                let cr = (vv - c_off) / c_scale;
                let r = y + 2.0 * (1.0 - kr) * cr;
                let b = y + 2.0 * (1.0 - kb) * cb;
                let g = (y - kr * r - kb * b) / kg;
                (r, g, b)
            };
            out[o] = (r.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            out[o + 1] = (g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            out[o + 2] = (b.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
}

/// Decodes the first frame of an AV1 bitstream into raw planes.
fn decode_av1(obu: &[u8]) -> Result<Decoded> {
    let again = -(libc::EAGAIN as i32);

    // SAFETY: this follows the documented dav1d call sequence. Every pointer passed in
    // points at a live local, and all resources are released before returning.
    unsafe {
        let mut settings = MaybeUninit::<Dav1dSettings>::zeroed();
        dav1d_default_settings(NonNull::new(settings.as_mut_ptr()).unwrap());
        let mut settings = settings.assume_init();
        // Haybale already decodes many images in parallel, so keep each decoder single-threaded.
        settings.n_threads = 1;
        settings.max_frame_delay = 1;
        settings.frame_size_limit = MAX_PIXELS;

        let mut ctx: Option<Dav1dContext> = None;
        let r = dav1d_open(NonNull::new(&mut ctx), NonNull::new(&mut settings));
        if r.0 != 0 || ctx.is_none() {
            bail!("Could not start the AV1 decoder (code {})", r.0);
        }

        let mut data: Dav1dData = std::mem::zeroed();
        let buf = dav1d_data_create(NonNull::new(&mut data), obu.len());
        if buf.is_null() {
            dav1d_close(NonNull::new(&mut ctx));
            bail!("Out of memory");
        }
        std::ptr::copy_nonoverlapping(obu.as_ptr(), buf, obu.len());

        let mut pic: Dav1dPicture = std::mem::zeroed();
        let mut got = false;
        let mut idle_polls = 0;
        let mut error: Option<String> = None;

        for _ in 0..10_000 {
            if data.sz > 0 {
                let r = dav1d_send_data(ctx.clone(), NonNull::new(&mut data));
                if r.0 < 0 && r.0 != again {
                    error = Some(format!("AV1 decode error (code {})", r.0));
                    break;
                }
            }
            let g = dav1d_get_picture(ctx.clone(), NonNull::new(&mut pic));
            if g.0 == 0 {
                got = true;
                break;
            }
            if g.0 != again {
                error = Some(format!("AV1 decode error (code {})", g.0));
                break;
            }
            if data.sz == 0 {
                idle_polls += 1;
                if idle_polls > 8 {
                    error = Some("AV1 stream produced no picture".into());
                    break;
                }
            }
        }

        if data.sz > 0 {
            dav1d_data_unref(NonNull::new(&mut data));
        }

        if !got {
            dav1d_close(NonNull::new(&mut ctx));
            bail!(error.unwrap_or_else(|| "AV1 decode failed".into()));
        }

        let result = copy_picture(&pic);
        dav1d_picture_unref(NonNull::new(&mut pic));
        dav1d_close(NonNull::new(&mut ctx));
        result
    }
}

unsafe fn copy_picture(pic: &Dav1dPicture) -> Result<Decoded> {
    let w = pic.p.w as usize;
    let h = pic.p.h as usize;
    let bpc = pic.p.bpc as u32;
    let layout = pic.p.layout as u32;
    if w == 0 || h == 0 || !(bpc == 8 || bpc == 10 || bpc == 12) {
        bail!("Unsupported AV1 picture ({w}x{h}, {bpc}-bit)");
    }

    let (mut mtrx, mut full_range) = (2u32, true);
    if let Some(hdr) = pic.seq_hdr {
        let hdr: &Dav1dSequenceHeader = hdr.as_ref();
        mtrx = hdr.mtrx as u32;
        full_range = hdr.color_range != 0;
    }

    let (cw, ch) = match layout {
        1 => ((w + 1) / 2, (h + 1) / 2),
        2 => ((w + 1) / 2, h),
        3 => (w, h),
        _ => (0, 0),
    };

    let read_plane = |ptr: Option<NonNull<std::ffi::c_void>>,
                      stride: isize,
                      pw: usize,
                      ph: usize|
     -> Result<Vec<u16>> {
        let base = ptr.ok_or_else(|| anyhow!("Missing picture plane"))?.as_ptr() as *const u8;
        let mut out = Vec::with_capacity(pw * ph);
        for row in 0..ph {
            let line = base.offset(row as isize * stride);
            if bpc == 8 {
                out.extend((0..pw).map(|x| *line.add(x) as u16));
            } else {
                let line16 = line as *const u16;
                out.extend((0..pw).map(|x| line16.add(x).read_unaligned()));
            }
        }
        Ok(out)
    };

    let y = read_plane(pic.data[0], pic.stride[0], w, h)?;
    let (u, v) = if layout == 0 {
        (Vec::new(), Vec::new())
    } else {
        (
            read_plane(pic.data[1], pic.stride[1], cw, ch)?,
            read_plane(pic.data[2], pic.stride[1], cw, ch)?,
        )
    };

    Ok(Decoded { w, h, bpc, layout, mtrx, full_range, y, u, v, cw })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::avif::AvifEncoder;
    use image::{ExtendedColorType, ImageEncoder};

    fn encode(img: &RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        AvifEncoder::new_with_speed_quality(&mut out, 10, 90)
            .write_image(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    #[test]
    fn roundtrips_color_and_alpha() {
        let (w, h) = (64u32, 48u32);
        let mut src = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let px = if x < 32 { [220, 30, 30, 255] } else { [30, 60, 230, 255] };
                src.put_pixel(x, y, image::Rgba(px));
            }
        }
        // Make one corner transparent to exercise the alpha plane.
        for y in 0..8 {
            for x in 0..8 {
                src.put_pixel(x, y, image::Rgba([220, 30, 30, 0]));
            }
        }
        let bytes = encode(&src);
        assert!(is_avif(&bytes));

        let dec = load_image(&bytes).expect("decode").to_rgba8();
        assert_eq!(dec.dimensions(), (w, h));

        let near = |a: u8, b: u8| (a as i32 - b as i32).abs() <= 24;
        let red = dec.get_pixel(16, 30);
        assert!(near(red[0], 220) && near(red[1], 30) && near(red[2], 30), "red: {red:?}");
        let blue = dec.get_pixel(50, 30);
        assert!(near(blue[0], 30) && near(blue[1], 60) && near(blue[2], 230), "blue: {blue:?}");
        assert!(dec.get_pixel(2, 2)[3] < 40, "corner should be transparent");
        assert!(dec.get_pixel(40, 30)[3] > 215, "body should be opaque");
    }

    #[test]
    fn non_avif_bytes_are_not_sniffed_as_avif() {
        assert!(!is_avif(b"\x89PNG\r\n\x1a\n and some more bytes here"));
    }
}
