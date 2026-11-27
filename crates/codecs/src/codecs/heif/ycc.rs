//! YCbCr → RGB and the container's transforms for HEIF pictures decoded by `rff-format-heif`
//! (house swap). This is craft-heif's conversion (craft-libs `crates/heif/src/ycc.rs` and
//! `orient.rs`, with heic-rs's left-sited upsampler), moved here so Photo's HEIC photos come out as
//! they did before the swap: the decoder changed, the colour pipeline didn't.
//!
//! - **Matrix and range:** the `nclx` the file gives (or its HEVC VUI), else H.265's defaults
//!   (limited range, unspecified matrix read as BT.601, as libheif reads it).
//! - **Chroma upsampling:** Apple's (left-sited bilinear: even columns copy their chroma sample,
//!   odd ones average two, 4:2:0 rows blend 3:1), which is what Photoshop on macOS shows.
//! - **Output:** 16 bits a sample whatever the coded depth, floating-point arithmetic.
//! - **Transforms** (`clap`, `irot`, `imir`) are applied to the RGB pixels afterwards, in the order
//!   the file associates them, `imir` read as libheif reads it (axis 0 exchanges top and bottom).

use rff_format_heif::{Chroma, Image, Plane};

/// A plane's row `y`, or `None` past its end (never a panic).
fn row(plane: &Plane, y: usize) -> Option<&[u16]> {
    let w = plane.width as usize;
    let start = y.checked_mul(w)?;
    plane.data.get(start..start.checked_add(w)?)
}

/// How the three coded channels map to R, G, B (H.273 `MatrixCoefficients`).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Matrix {
    /// 0: the channels are G, B, R.
    Identity,
    /// 8: YCgCo.
    YCgCo,
    /// Every Kr/Kb matrix: R = Y + `cr_r`·Cr, G = Y − `cb_g`·Cb − `cr_g`·Cr, B = Y + `cb_b`·Cb.
    Kr { cr_r: f32, cb_g: f32, cr_g: f32, cb_b: f32 },
}

impl Matrix {
    /// Unknown, reserved and unspecified codes are BT.601, like libheif.
    fn from_code(code: u16) -> Matrix {
        let (kr, kb) = match code {
            0 => return Matrix::Identity,
            8 => return Matrix::YCgCo,
            1 => (0.2126, 0.0722),
            4 => (0.30, 0.11),
            7 => (0.212, 0.087),
            // 10 (BT.2020 constant luminance) is approximated by its non-constant matrix.
            9 | 10 => (0.2627, 0.0593),
            _ => (0.299, 0.114),
        };
        let kg = 1.0 - kr - kb;
        Matrix::Kr { cr_r: 2.0 * (1.0 - kr), cb_g: 2.0 * kb * (1.0 - kb) / kg, cr_g: 2.0 * kr * (1.0 - kr) / kg, cb_b: 2.0 * (1.0 - kb) }
    }
}

/// How the samples are to be read: the matrix and the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Signal {
    pub matrix: u16,
    pub full_range: bool,
}

/// heic-rs's `upsample::row_pair`: the two chroma rows output row `y` draws from, and the first
/// one's weight out of four.
fn row_pair(y: usize, rows: usize, y_shift: u32) -> (usize, usize, u32) {
    if rows == 0 {
        return (0, 0, 4);
    }
    if y_shift == 0 {
        let r = y.min(rows - 1);
        return (r, r, 4);
    }
    let cy = (y >> 1).min(rows - 1);
    let near = if y & 1 == 0 { cy.saturating_sub(1) } else { (cy + 1).min(rows - 1) };
    (cy, near, 3)
}

fn vblend(a: u16, b: u16, w0: u32) -> u16 {
    ((u32::from(a) * w0 + u32::from(b) * (4 - w0) + 2) >> 2) as u16
}

fn havg(a: u16, b: u16) -> u16 {
    ((u32::from(a) + u32::from(b) + 1) >> 1) as u16
}

/// heic-rs's `upsample::row`: one output row from a chroma row pair, left-sited bilinear.
fn sited_row(dst: &mut [u16], src0: &[u16], src1: &[u16], w0: u32, x_shift: u32) {
    let n = src0.len().min(src1.len());
    if n == 0 || dst.is_empty() {
        return;
    }
    let done = if x_shift == 0 {
        let m = dst.len().min(n);
        for (d, (a, b)) in dst.iter_mut().zip(src0.iter().zip(src1)).take(m) {
            *d = vblend(*a, *b, w0);
        }
        m
    } else {
        let body = (n - 1).min(dst.len() / 2);
        for (i, px) in dst.as_chunks_mut::<2>().0.iter_mut().take(body).enumerate() {
            let (a0, a1, b0, b1) = (src0[i], src0[i + 1], src1[i], src1[i + 1]);
            px[0] = vblend(a0, b0, w0);
            px[1] = vblend(havg(a0, a1), havg(b0, b1), w0);
        }
        body * 2
    };
    // Past the last chroma column: clamp to it.
    if done < dst.len() {
        let edge = vblend(src0[n - 1], src1[n - 1], w0);
        for d in &mut dst[done..] {
            *d = edge;
        }
    }
}

/// Converts `img` to interleaved 16-bit RGB, or RGBA with alpha 65535 (to be filled by
/// [`put_alpha`]). `None` when a plane is shorter than it says or the canvas is absurd.
pub(super) fn to_rgb16(img: &Image, signal: Signal, alpha: bool) -> Option<Vec<u16>> {
    let (w, h) = (img.width as usize, img.height as usize);
    let ch = if alpha { 4 } else { 3 };
    let bd = u32::from(img.bit_depth);
    if !(8..=16).contains(&bd) || w == 0 || h == 0 {
        return None;
    }
    if w.checked_mul(h)?.checked_mul(ch)? > 1 << 30 {
        return None;
    }
    let max = ((1u32 << bd) - 1) as f32;
    let half = (1u32 << (bd - 1)) as f32;
    let scale = (1u32 << (bd - 8)) as f32;
    let (y_off, y_mul, c_mul) =
        if signal.full_range { (0.0, 1.0 / max, 1.0 / max) } else { (16.0 * scale, 1.0 / (219.0 * scale), 1.0 / (224.0 * scale)) };
    let matrix = Matrix::from_code(signal.matrix);
    let mono = img.chroma == Chroma::Monochrome;
    let luma = img.planes.first()?;
    let (cb_plane, cr_plane) = if mono { (luma, luma) } else { (img.planes.get(1)?, img.planes.get(2)?) };
    let (xs, ys) = img.chroma.shift();
    let rows = cb_plane.height as usize;

    let mut out = vec![0u16; w.checked_mul(h)?.checked_mul(ch)?];
    let convert = |y: usize, dst: &mut [u16]| -> Option<()> {
        let yrow = row(luma, y)?.get(..w)?;
        let (mut cb, mut cr) = (Vec::new(), Vec::new());
        if !mono {
            let (r0, r1, w0) = row_pair(y, rows, ys);
            cb = vec![0u16; w];
            cr = vec![0u16; w];
            sited_row(&mut cb, row(cb_plane, r0)?, row(cb_plane, r1)?, w0, xs);
            sited_row(&mut cr, row(cr_plane, r0)?, row(cr_plane, r1)?, w0, xs);
        }
        for (x, (px, &yv)) in dst.chunks_exact_mut(ch).zip(yrow).enumerate() {
            let rgb = if mono {
                let v = (f32::from(yv) - y_off) * y_mul;
                [v, v, v]
            } else {
                let (u, v) = (f32::from(*cb.get(x)?), f32::from(*cr.get(x)?));
                match matrix {
                    Matrix::Identity => [(v - y_off) * y_mul, (f32::from(yv) - y_off) * y_mul, (u - y_off) * y_mul],
                    Matrix::YCgCo => {
                        let (yn, cg, co) = ((f32::from(yv) - y_off) * y_mul, (u - half) * c_mul, (v - half) * c_mul);
                        let t = yn - cg;
                        [t + co, yn + cg, t - co]
                    }
                    Matrix::Kr { cr_r, cb_g, cr_g, cb_b } => {
                        let (yn, u, v) = ((f32::from(yv) - y_off) * y_mul, (u - half) * c_mul, (v - half) * c_mul);
                        [yn + cr_r * v, yn - cb_g * u - cr_g * v, yn + cb_b * u]
                    }
                }
            };
            for (o, c) in px.iter_mut().zip(rgb) {
                *o = (c.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
            }
            if alpha && let Some(a) = px.get_mut(3) {
                *a = u16::MAX;
            }
        }
        Some(())
    };
    let row_len = w * ch;
    #[cfg(not(target_arch = "wasm32"))]
    let ok = {
        use rayon::prelude::*;
        out.par_chunks_mut(row_len).enumerate().all(|(y, dst)| convert(y, dst).is_some())
    };
    #[cfg(target_arch = "wasm32")]
    let ok = out.chunks_mut(row_len).enumerate().all(|(y, dst)| convert(y, dst).is_some());
    ok.then_some(out)
}

/// Writes an alpha plane, full range at `bit_depth`, into channel 3 of `rgba` (`w` pixels a row).
pub(super) fn put_alpha(plane: &Plane, bit_depth: u8, w: usize, rgba: &mut [u16]) -> Option<()> {
    let max = ((1u32 << u32::from(bit_depth).clamp(1, 16)) - 1) as f32;
    if plane.width as usize != w {
        return None;
    }
    for (y, out) in rgba.chunks_exact_mut(w * 4).enumerate() {
        let src = row(plane, y)?;
        for (px, &a) in out.as_chunks_mut::<4>().0.iter_mut().zip(src) {
            let v = (f32::from(a) / max).clamp(0.0, 1.0);
            px[3] = (v * 65535.0 + 0.5) as u16;
        }
    }
    Some(())
}

/// Interleaved samples, `ch` per pixel, row-major.
pub(super) struct Pixels {
    pub width: usize,
    pub height: usize,
    pub ch: usize,
    pub data: Vec<u16>,
}

impl Pixels {
    fn remap(&self, width: usize, height: usize, src: impl Fn(usize, usize) -> (usize, usize)) -> Pixels {
        let ch = self.ch;
        let mut data = vec![0u16; width * height * ch];
        for (y, row) in data.chunks_exact_mut(width * ch).enumerate() {
            for (x, px) in row.chunks_exact_mut(ch).enumerate() {
                let (sx, sy) = src(x, y);
                let i = (sy * self.width + sx) * ch;
                if let Some(s) = self.data.get(i..i + ch) {
                    px.copy_from_slice(s);
                }
            }
        }
        Pixels { width, height, ch, data }
    }
}

/// One of the container's transformative properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Transform {
    /// `clap`: `(left, top, width, height)` is computed for the image it applies to.
    Crop(rff_format::heif::Clap),
    /// `irot`: anti-clockwise quarter turns.
    Rotate(u8),
    /// `imir`: axis 0 exchanges top and bottom, 1 left and right (libheif's reading).
    Mirror(u8),
}

/// The width and height `transforms` turn a `w` × `h` image into; `None` for an impossible `clap`.
pub(super) fn transformed_size(mut w: usize, mut h: usize, transforms: &[Transform]) -> Option<(usize, usize)> {
    for t in transforms {
        match *t {
            Transform::Crop(c) => {
                let (_, _, cw, ch) = c.rect(u32::try_from(w).ok()?, u32::try_from(h).ok()?)?;
                (w, h) = (cw as usize, ch as usize);
            }
            Transform::Rotate(r) if r & 1 == 1 => (w, h) = (h, w),
            _ => {}
        }
    }
    Some((w, h))
}

/// `transforms` applied in order; `None` for an impossible `clap`.
pub(super) fn apply(mut img: Pixels, transforms: &[Transform]) -> Option<Pixels> {
    for t in transforms {
        let (w, h) = (img.width, img.height);
        img = match *t {
            Transform::Crop(c) => {
                let (left, top, cw, ch) = c.rect(u32::try_from(w).ok()?, u32::try_from(h).ok()?)?;
                let (left, top) = (left as usize, top as usize);
                img.remap(cw as usize, ch as usize, |x, y| (x + left, y + top))
            }
            // Counter-clockwise: the right column becomes the top row.
            Transform::Rotate(r) => match r & 3 {
                1 => img.remap(h, w, |x, y| (w - 1 - y, x)),
                2 => img.remap(w, h, |x, y| (w - 1 - x, h - 1 - y)),
                3 => img.remap(h, w, |x, y| (y, h - 1 - x)),
                _ => img,
            },
            Transform::Mirror(axis) if axis & 1 == 0 => img.remap(w, h, |x, y| (x, h - 1 - y)),
            Transform::Mirror(_) => img.remap(w, h, |x, y| (w - 1 - x, y)),
        };
    }
    Some(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 3×2, one channel: 1 2 3 / 4 5 6.
    fn img() -> Pixels {
        Pixels { width: 3, height: 2, ch: 1, data: vec![1, 2, 3, 4, 5, 6] }
    }

    fn run(t: Transform) -> (usize, usize, Vec<u16>) {
        let p = apply(img(), &[t]).unwrap();
        (p.width, p.height, p.data)
    }

    /// The same answers as craft-heif's `orient` tests, so transforms land where they did.
    #[test]
    fn rotations_and_mirrors_match_craft_heif() {
        assert_eq!(run(Transform::Rotate(1)), (2, 3, vec![3, 6, 2, 5, 1, 4]));
        assert_eq!(run(Transform::Rotate(2)), (3, 2, vec![6, 5, 4, 3, 2, 1]));
        assert_eq!(run(Transform::Rotate(3)), (2, 3, vec![4, 1, 5, 2, 6, 3]));
        assert_eq!(run(Transform::Rotate(0)), (3, 2, vec![1, 2, 3, 4, 5, 6]));
        assert_eq!(run(Transform::Mirror(0)), (3, 2, vec![4, 5, 6, 1, 2, 3]));
        assert_eq!(run(Transform::Mirror(1)), (3, 2, vec![3, 2, 1, 6, 5, 4]));
    }

    /// heic-rs's left-sited upsampler on a 4:2:0 pair: even columns copy, odd ones average, the
    /// rows blend 3:1, and the edge clamps.
    #[test]
    fn the_sited_row_matches_heic_rs() {
        let mut dst = [0u16; 5];
        sited_row(&mut dst, &[100, 200, 40], &[0, 0, 0], 3, 1);
        assert_eq!(dst, [75, 113, 150, 90, 30]);
        assert_eq!(row_pair(0, 4, 1), (0, 0, 3));
        assert_eq!(row_pair(1, 4, 1), (0, 1, 3));
        assert_eq!(row_pair(7, 4, 1), (3, 3, 3));
        assert_eq!(row_pair(5, 4, 0), (3, 3, 4));
    }
}
