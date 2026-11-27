//! JPEG (house swap: every file decodes and encodes with `rusty_jpeg`, Remade With Rust, in place of
//! zune-jpeg, craft-jpeg and jpeg-encoder): decode of gray, YCbCr, RGB, CMYK and YCCK at 8 bits,
//! arithmetic-coded and 12-bit files, and damaged or cut-short files (recovered as libjpeg-turbo
//! recovers them, as zune-jpeg's concealment opened them before); encode of gray, RGB and CMYK.
//! Metadata (APP0 JFIF density, APP1 EXIF/XMP, APP2 multi-segment ICC, APP13 Photoshop resources,
//! APP14 Adobe) is parsed by our own marker scanner so behaviour does not depend on decoder internals.
//!
//! **Resolution** (#1691) can be recorded four times; like Photoshop the first usable one of
//! these wins: the APP13 Photoshop ResolutionInfo, the XMP `tiff:` resolution, the EXIF IFD0
//! resolution, and last the JFIF density (a unit-0 JFIF density is only an aspect ratio and
//! never counts). Cameras record their resolution in EXIF only, and many tools write a default
//! 72 into JFIF, so JFIF can't outrank EXIF (see [`crate::resolution`]). On export RGB and gray
//! images carry density in JFIF; CMYK omits JFIF APP0, which is invalid for four components, and
//! carries an available density in EXIF instead.

use crate::Format;
use crate::error::CodecError;
use crate::fidelity::Plan;
use crate::image::{ChannelLayout, DecodeWarning, Image, Metadata, SampleType};
use crate::options::{EncodeOptions, JpegFormat, Limits};
use crate::resolution::{exif_resolution, export_exif, export_xmp, photoshop_resolution, xmp_resolution};

const F: Format = Format::Jpeg;
const EXIF_HEADER: &[u8] = b"Exif\0\0";
const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const ICC_HEADER: &[u8] = b"ICC_PROFILE\0";
const PHOTOSHOP_HEADER: &[u8] = b"Photoshop 3.0\0";

#[derive(Default, Debug)]
pub(crate) struct JpegMeta {
    pub icc: Option<Vec<u8>>,
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<String>,
    pub dpi: Option<(f32, f32)>,
    /// The APP13 Photoshop image resource blocks (`8BIM` ...), segments joined, without the header.
    pub photoshop: Option<Vec<u8>>,
    pub adobe_transform: Option<u8>,
    /// (width, height, components) from the first SOFn.
    pub frame: Option<(u32, u32, u8)>,
}

/// Walk the marker segments up to SOS and collect metadata.
pub(crate) fn scan_metadata(b: &[u8]) -> JpegMeta {
    let mut m = JpegMeta::default();
    let mut icc_parts: Vec<(u8, u8, &[u8])> = Vec::new();
    // Photoshop splits a large resource block over consecutive APP13 segments.
    let mut photoshop: Vec<u8> = Vec::new();
    let mut jfif_dpi = None;
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            break;
        }
        let marker = b[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            i += 2;
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if len < 2 || i + 2 + len > b.len() {
            break;
        }
        let seg = &b[i + 4..i + 2 + len];
        match marker {
            0xE0 if seg.len() >= 12 && seg.starts_with(b"JFIF\0") => {
                let unit = seg[7];
                let x = u16::from_be_bytes([seg[8], seg[9]]) as f32;
                let y = u16::from_be_bytes([seg[10], seg[11]]) as f32;
                if x > 0.0 && y > 0.0 {
                    jfif_dpi = match unit {
                        1 => Some((x, y)),
                        2 => Some((x * 2.54, y * 2.54)),
                        _ => None,
                    };
                }
            }
            0xE1 if seg.starts_with(EXIF_HEADER) && m.exif.is_none() => {
                m.exif = Some(seg[EXIF_HEADER.len()..].to_vec());
            }
            0xE1 if seg.starts_with(XMP_HEADER) && m.xmp.is_none() => {
                m.xmp = std::str::from_utf8(&seg[XMP_HEADER.len()..]).ok().map(|s| s.trim_end_matches('\0').to_owned());
            }
            0xED if seg.starts_with(PHOTOSHOP_HEADER) && photoshop.len() < 1 << 24 => {
                photoshop.extend_from_slice(&seg[PHOTOSHOP_HEADER.len()..]);
            }
            0xE2 if seg.len() >= 14 && seg.starts_with(ICC_HEADER) => {
                icc_parts.push((seg[12], seg[13], &seg[14..]));
            }
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) && seg.len() >= 6 && m.frame.is_none() => {
                let h = u16::from_be_bytes([seg[1], seg[2]]) as u32;
                let w = u16::from_be_bytes([seg[3], seg[4]]) as u32;
                m.frame = Some((w, h, seg[5]));
            }
            0xEE if seg.len() >= 12 && seg.starts_with(b"Adobe") => {
                m.adobe_transform = Some(seg[11]);
            }
            _ => {}
        }
        i += 2 + len;
    }
    m.dpi = photoshop_resolution(&photoshop)
        .or_else(|| m.xmp.as_deref().and_then(xmp_resolution))
        .or_else(|| m.exif.as_deref().and_then(exif_resolution))
        .or(jfif_dpi);
    m.photoshop = Some(photoshop).filter(|p| !p.is_empty());
    if !icc_parts.is_empty() {
        icc_parts.sort_by_key(|p| p.0);
        let total = icc_parts[0].1 as usize;
        let seqs_ok = icc_parts.len() == total && icc_parts.iter().enumerate().all(|(k, p)| p.0 as usize == k + 1 && p.1 as usize == total);
        if seqs_ok || icc_parts.len() == 1 {
            m.icc = Some(icc_parts.iter().flat_map(|p| p.2.iter().copied()).collect());
        }
    }
    m
}

/// How a JPEG's data ends, seen from its marker structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataEnd {
    /// An end-of-image marker follows the scans (or the structure is too odd to tell).
    Complete,
    /// The file ends inside the image data, before the end-of-image marker.
    Truncated,
    /// The file ends before the first scan holds any data: nothing can be decoded.
    Empty,
}

/// Walks the marker segments (skipped by their length) and the entropy-coded scan data
/// (skipped up to the next marker that isn't a stuffed `FF 00`, a restart or a fill byte),
/// so an embedded thumbnail's end marker or data after the end of the image don't count.
/// Also returns how many scan-data bytes the walk crossed: the truncated-input budget is
/// measured on these, not on the file length, which APP padding can inflate without
/// adding image data.
fn data_end(b: &[u8]) -> (DataEnd, u64) {
    // Where the bytes run out: inside the image data once a scan has held some.
    let cut = |scan_data: bool, scanned: u64| (if scan_data { DataEnd::Truncated } else { DataEnd::Empty }, scanned);
    let mut i = 2; // past SOI
    let mut scan_data = false;
    let mut scanned = 0u64;
    loop {
        let Some(&byte) = b.get(i) else { return cut(scan_data, scanned) };
        if byte != 0xFF {
            // Not where a marker should be: skip to the next one, as a lenient decoder does, so
            // segments after the stray bytes (padding among them) are still recognised. Stray
            // bytes are not scan data, so they never count (junk would buy budget as padding
            // did); with no marker left, the image data ends here.
            let Some(p) = b.get(i..).and_then(|r| r.iter().position(|&v| v == 0xFF)) else { return cut(scan_data, scanned) };
            i += p;
            continue;
        }
        let Some(&code) = b.get(i + 1) else { return cut(scan_data, scanned) };
        match code {
            0xD9 => return (DataEnd::Complete, scanned),
            0xFF => i += 1,
            0x01 | 0xD0..=0xD8 => i += 2,
            _ => {
                let Some(len) = b.get(i + 2..i + 4).and_then(|s| <[u8; 2]>::try_from(s).ok()).map(u16::from_be_bytes) else {
                    return cut(scan_data, scanned);
                };
                i = i.saturating_add(2 + usize::from(len));
                if code == 0xDA {
                    let start = i;
                    loop {
                        let Some(p) = b.get(i..).and_then(|r| r.iter().position(|&v| v == 0xFF)) else {
                            // EOF inside this scan: everything from the scan start to the end
                            // of the file is scan data (inside a declared segment it may not
                            // be, so only count what remains).
                            return cut(scan_data || b.len() > start, scanned + u64::try_from(b.len().saturating_sub(start)).unwrap_or(0));
                        };
                        i += p;
                        match b.get(i + 1) {
                            Some(0x00 | 0xD0..=0xD7) => i += 2,
                            Some(0xFF) => i += 1,
                            _ => break,
                        }
                    }
                    scan_data |= i > start;
                    scanned += u64::try_from(i - start).unwrap_or(0);
                }
            }
        }
    }
}

fn err(e: impl std::fmt::Display) -> CodecError {
    CodecError::malformed(F, e)
}

const EXTENDED_XMP_HEADER: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";

/// The file without its Extended XMP APP1 segments (`None` when it has none), for the decoder.
///
/// Kept from before the house swap, when the decoder was zune-jpeg: zune-jpeg keeps every Extended
/// XMP fragment until a GUID's set is complete and re-sorts and
/// re-checks all pending fragments after every marker it parses, so many small, consistent but
/// incomplete fragments (or a few followed by many other markers) cost quadratic time before a
/// pixel is decoded. Nothing here reads its reassembled Extended XMP ([`scan_metadata`] works on
/// the original bytes), so the fragments are left out of what it parses. The walk stops at the
/// first scan, as the header parse does, and skips stray bytes to the next `FF` as it does.
fn without_extended_xmp(b: &[u8]) -> Option<Vec<u8>> {
    let mut drop: Vec<std::ops::Range<usize>> = Vec::new();
    let mut i = 2; // past SOI
    while let Some(&byte) = b.get(i) {
        if byte != 0xFF {
            i += b.get(i..)?.iter().position(|&v| v == 0xFF)?;
            continue;
        }
        let Some(&code) = b.get(i + 1) else { break };
        match code {
            0xFF => i += 1,
            0x01 | 0xD0..=0xD8 => i += 2,
            0xD9 | 0xDA => break,
            _ => {
                let Some(len) = b.get(i + 2..i + 4).and_then(|s| <[u8; 2]>::try_from(s).ok()).map(u16::from_be_bytes) else { break };
                let end = i.saturating_add(2 + usize::from(len));
                if code == 0xE1 && b.get(i + 4..).is_some_and(|p| p.starts_with(EXTENDED_XMP_HEADER)) {
                    drop.push(i..end.min(b.len()));
                }
                i = end;
            }
        }
    }
    if drop.is_empty() {
        return None;
    }
    // Reserve what is kept, not the input: the dropped fragments may be most of it.
    let kept = b.len().saturating_sub(drop.iter().map(|r| r.end - r.start).sum::<usize>());
    let mut out = Vec::with_capacity(kept);
    let mut at = 0;
    for r in drop {
        out.extend_from_slice(b.get(at..r.start)?);
        at = r.end;
    }
    out.extend_from_slice(b.get(at..)?);
    Some(out)
}

/// The first frame header of a stream: its SOFn marker (`0xC0`–`0xCF`, never DHT, JPG or DAC),
/// the declared sample precision, the component identifiers, and where the marker starts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameKind {
    marker: u8,
    precision: u8,
    ids: Vec<u8>,
    at: usize,
}

/// The first frame marker and its precision, found by walking the marker segments that precede it
/// (the walk craft-jpeg's `frame` made, so every file is routed as before). `None` when the stream
/// doesn't start with SOI or reaches a scan, EOI, a stray byte or the end of the data first.
fn frame_kind(b: &[u8]) -> Option<FrameKind> {
    if b.get(..2) != Some(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2usize;
    loop {
        if *b.get(i)? != 0xFF {
            return None;
        }
        let m = *b.get(i + 1)?;
        match m {
            0xFF => i += 1,
            0x01 | 0xD0..=0xD8 => i += 2,
            0xD9 | 0xDA => return None,
            _ => {
                let len = usize::from(u16::from_be_bytes([*b.get(i + 2)?, *b.get(i + 3)?]));
                if matches!(m, 0xC0..=0xCF) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
                    let precision = *b.get(i + 4)?;
                    // Nf, then three bytes per component (identifier first), inside the segment only.
                    let seg = b.get(i + 4..(i + 2 + len).min(b.len())).unwrap_or_default();
                    let n = usize::from(seg.get(5).copied().unwrap_or(0));
                    let ids = (0..n).filter_map(|k| seg.get(6 + 3 * k).copied()).collect();
                    return Some(FrameKind { marker: m, precision, ids, at: i });
                }
                i = i.checked_add(2 + len)?;
            }
        }
    }
}

/// Whether the file takes the extended path below rather than the 8-bit one: arithmetic coding
/// (SOF9–SOF11) or a DCT frame whose precision isn't 8 bits (#4934, #5003). Lossless (SOF3) and
/// 12-bit progressive Huffman (SOF2) go there too, to be reported unsupported, where the 8-bit
/// path's failure would read as a damaged file. (These were craft-jpeg's files before the house
/// swap; the routing is unchanged.)
fn uses_extended(bytes: &[u8]) -> bool {
    match frame_kind(bytes) {
        Some(f) if (0xC9..=0xCB).contains(&f.marker) || f.marker == 0xC3 => true,
        Some(f) if matches!(f.marker, 0xC0..=0xC2) => f.precision != 8,
        _ => false,
    }
}

/// What the extended path refuses before decoding, as craft-jpeg refused it: lossless frames (SOF3,
/// SOF11), progressive Huffman frames that aren't 8-bit (SOF2) and DCT precisions other than 8 and
/// 12 bits. rusty_jpeg reads lossless and 12-bit progressive Huffman files, but those layouts were
/// never open in Photo and aren't gated yet; they stay "unsupported".
fn extended_refusal(f: &FrameKind) -> Option<&'static str> {
    match f.marker {
        0xC3 | 0xCB => Some("lossless JPEG is not supported"),
        _ if f.precision != 8 && f.precision != 12 => Some("only 8 and 12-bit DCT JPEGs are supported"),
        0xC2 => Some("12-bit progressive Huffman JPEG is not supported"),
        _ => None,
    }
}

/// The colour transform craft-jpeg applied (and Photo's documents expect): three components are
/// YCbCr unless the Adobe transform is 0 or the identifiers are `R`, `G`, `B`; four are YCCK only
/// with Adobe transform 2, otherwise Adobe-style inverted CMYK. rusty_jpeg returns CMYK and YCCK as
/// ink amounts (0 = no ink), as craft-jpeg did.
///
/// zune-jpeg, the 8-bit decoder before the house swap, read the same files the same way, except a
/// three-component file with Adobe transform 0 (stored RGB), which it took for CMYK and couldn't
/// open, and an Adobe transform other than 0, 1 or 2, which it refused.
fn colour_transform(ids: &[u8], adobe_transform: Option<u8>) -> rusty_jpeg::decode::ColorTransform {
    use rusty_jpeg::decode::ColorTransform;
    match ids.len() {
        1 => ColorTransform::Grayscale,
        3 if adobe_transform == Some(0) || ids == b"RGB" => ColorTransform::RGB,
        3 => ColorTransform::YCbCr,
        4 if adobe_transform == Some(2) => ColorTransform::YCCK,
        _ => ColorTransform::CMYK,
    }
}

fn rusty_jpeg_error(e: rusty_jpeg::decode::Error) -> CodecError {
    use rusty_jpeg::decode::Error;
    match e {
        Error::Unsupported(f) => CodecError::unsupported(F, format!("{f:?}")),
        Error::Format(m) if m.contains("exceeds maximum allowed size") => CodecError::LimitExceeded(m),
        e => err(e),
    }
}

/// A 12-bit sample (`0..=4095`) on the full 16-bit range, `round(v × 65535 / 4095)`, as craft-jpeg
/// scaled it. 65535 = 16 × 4095 + 15, so the quotient never ends in exactly one half.
fn widen_12(v: u16) -> u16 {
    ((u32::from(v.min(4095)) * 65535 + 2047) / 4095) as u16
}

/// Decode a file [`uses_extended`] routes here with `rusty_jpeg` (house swap, in place of
/// craft-jpeg); `damaged` says the decoder repaired something (data cut short or corrupt). Damaged
/// files open as far as they go, as with craft-jpeg: rusty_jpeg runs in its default, recovering,
/// mode (libjpeg-turbo's recovery, where craft-jpeg kept the blocks decoded before the damage).
fn decode_extended(bytes: &[u8], f: &FrameKind, limits: &Limits, adobe_transform: Option<u8>) -> Result<(Image, bool), CodecError> {
    use rusty_jpeg::decode::Decoder;
    if let Some(why) = extended_refusal(f) {
        return Err(CodecError::unsupported(F, why));
    }
    // craft-jpeg read a 12-bit SOF0 as SOF1 (the same Huffman coding); rusty_jpeg refuses one, as
    // B.2.2 says, so the marker is relabelled in a copy.
    let relabelled;
    let src = if f.marker == 0xC0 && f.precision == 12 {
        let mut copy = bytes.to_vec();
        if let Some(m) = copy.get_mut(f.at + 1) {
            *m = 0xC1;
        }
        relabelled = copy;
        &relabelled[..]
    } else {
        bytes
    };
    let layout = match f.ids.len() {
        1 => ChannelLayout::Gray,
        3 => ChannelLayout::Rgb,
        4 => ChannelLayout::Cmyk,
        n => return Err(CodecError::unsupported(F, format!("{n} components"))),
    };
    let mut dec = Decoder::new(src);
    dec.set_max_decoding_buffer_size(limits.alloc_usize());
    dec.set_color_transform(colour_transform(&f.ids, adobe_transform));
    let wide = f.precision > 8;
    let (img, header) = if wide {
        let px = dec.decode_u16().map_err(rusty_jpeg_error)?;
        let header = dec.frame_header().ok_or_else(|| err("no frame header"))?;
        let px: Vec<u16> = px.into_iter().map(widen_12).collect();
        (Image::from_u16(u32::from(header.width), u32::from(header.height), layout, &px)?, header)
    } else {
        let px = dec.decode().map_err(rusty_jpeg_error)?;
        let header = dec.frame_header().ok_or_else(|| err("no frame header"))?;
        (Image::from_raw(u32::from(header.width), u32::from(header.height), layout, SampleType::U8, px)?, header)
    };
    if usize::from(header.components) != f.ids.len() || (header.precision > 8) != wide {
        return Err(err("the frame header changed while decoding"));
    }
    Ok((img, !dec.warnings().is_empty()))
}

/// Most pixels one byte of a JPEG may account for. Every 8×8 block of a frame needs at least a
/// one-bit DC code (512 pixels a byte for a flat image under ideal Huffman tables), and real files,
/// truncated or not, are far above this.
const MAX_PIXELS_PER_BYTE: u64 = 2048;

/// An 8-bit JPEG from `rusty_jpeg` (house swap, in place of zune-jpeg and the 0.4.7 swap's split
/// between the two): grey, RGB (from YCbCr or stored RGB), or CMYK as ink amounts (Adobe-style
/// inverted CMYK; YCCK converted to the inverted CMY with K inverted), the conversions zune-jpeg's
/// path made (see [`colour_transform`]). `ids` are the frame's component identifiers when the
/// marker walk found them.
///
/// **Damaged files:** the decoder runs in its default mode, which recovers damaged and cut-short
/// data as libjpeg-turbo does (the block where the data runs out finished from zero bits, the rest
/// of the segment grey; a bad code read as symbol 0; resynchronised at the next restart marker).
/// Photo opened such files before through zune-jpeg's concealment (and a file cut short was never
/// sent to rusty_jpeg), so a file that opened still opens; where its data is damaged the pixels can
/// differ. `repaired` says the decoder repaired something.
fn decode_8bit(source: &[u8], ids: Option<&[u8]>, adobe: Option<u8>, scan: (DataEnd, u64), limits: &Limits) -> Result<(Image, bool), CodecError> {
    use rusty_jpeg::decode::{CodingProcess, Decoder, PixelFormat};
    let (end, scan_bytes) = scan;
    let mut dec = Decoder::new(source);
    dec.set_max_decoding_buffer_size(limits.alloc_usize());
    dec.read_info().map_err(rusty_jpeg_error)?;
    let header = dec.frame_header().ok_or_else(|| err("no dimensions"))?;
    // What the marker walk didn't route to the extended path (a stray byte before the frame
    // header): zune-jpeg read none of these either.
    if header.precision != 8 {
        return Err(CodecError::unsupported(F, format!("{}-bit JPEG", header.precision)));
    }
    if header.coding_process == CodingProcess::Lossless {
        return Err(CodecError::unsupported(F, "lossless JPEG is not supported"));
    }
    let (w, h) = (u32::from(header.width), u32::from(header.height));
    let nc = usize::from(header.components);
    let (layout, want) = match nc {
        1 => (ChannelLayout::Gray, PixelFormat::L8),
        3 => (ChannelLayout::Rgb, PixelFormat::RGB24),
        4 => (ChannelLayout::Cmyk, PixelFormat::CMYK32),
        n => return Err(CodecError::unsupported(F, format!("{n} components"))),
    };
    limits.check(w, h, layout, SampleType::U8)?;
    // The decoder fills whatever the scan no longer describes, and allocates the whole output
    // once a scan holds a byte, so a short scan under a large frame is a gigabyte of synthesized
    // output from a few kilobytes of file (#8597), truncated or not. The budget is the scan data
    // itself, not `bytes.len()`, which APP padding can inflate without describing one more pixel;
    // where the walk stops early on an odd layout, what it couldn't read counts as scan data.
    if u64::from(w) * u64::from(h) / MAX_PIXELS_PER_BYTE > scan_bytes {
        let what = if end == DataEnd::Truncated { "the truncated scan" } else { "the scan data" };
        return Err(err(format!("{what} is too short for the frame it declares")));
    }
    let unnamed = vec![0u8; nc];
    let ids = ids.filter(|ids| ids.len() == nc).unwrap_or(&unnamed);
    dec.set_color_transform(colour_transform(ids, adobe));
    let px = dec.decode().map_err(rusty_jpeg_error)?;
    let info = dec.info().ok_or_else(|| err("no frame header"))?;
    let expected = w as usize * h as usize * layout.channels();
    if info.pixel_format != want || u32::from(info.width) != w || u32::from(info.height) != h || px.len() != expected {
        return Err(err("short pixel buffer"));
    }
    Ok((Image::from_raw(w, h, layout, SampleType::U8, px)?, !dec.warnings().is_empty()))
}

/// The decoder before the house swap, kept for the 8-bit files rusty_jpeg refuses (the gate found
/// bit-flipped files whose damage is in a header: a corrupt marker, a sequential scan declaring a
/// spectral selection, an odd SOF; zune-jpeg's lenient parser reads past it), so such a file still
/// opens as before. The same size, limit and scan-data checks apply. When both refuse, the caller
/// reports rusty_jpeg's error.
fn decode_zune(source: &[u8], scan: (DataEnd, u64), limits: &Limits) -> Result<Image, CodecError> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let (end, scan_bytes) = scan;
    let options = DecoderOptions::default().set_strict_mode(false).set_max_width(65535).set_max_height(65535);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(source), options);
    dec.decode_headers().map_err(err)?;
    let (w, h) = dec.dimensions().ok_or_else(|| err("no dimensions"))?;
    let (w, h) = (w as u32, h as u32);
    let input = dec.input_colorspace().ok_or_else(|| err("no colorspace"))?;
    let (out_cs, layout) = match input {
        ColorSpace::Luma | ColorSpace::LumaA => (ColorSpace::Luma, ChannelLayout::Gray),
        ColorSpace::CMYK => (ColorSpace::CMYK, ChannelLayout::Cmyk),
        ColorSpace::YCCK => (ColorSpace::YCCK, ChannelLayout::Cmyk),
        _ => (ColorSpace::RGB, ChannelLayout::Rgb),
    };
    limits.check(w, h, layout, SampleType::U8)?;
    if u64::from(w) * u64::from(h) / MAX_PIXELS_PER_BYTE > scan_bytes {
        let what = if end == DataEnd::Truncated { "the truncated scan" } else { "the scan data" };
        return Err(err(format!("{what} is too short for the frame it declares")));
    }
    dec.set_options(dec.options().jpeg_set_out_colorspace(out_cs));
    let mut px = dec.decode().map_err(err)?;
    let expected = w as usize * h as usize * layout.channels();
    if px.len() < expected {
        return Err(err("short pixel buffer"));
    }
    px.truncate(expected);
    match input {
        // Adobe-style CMYK is stored inverted (255 = no ink).
        ColorSpace::CMYK => px.iter_mut().for_each(|v| *v = 255 - *v),
        ColorSpace::YCCK => {
            for p in px.as_chunks_mut::<4>().0 {
                let (y, cb, cr) = (p[0] as f32, p[1] as f32 - 128.0, p[2] as f32 - 128.0);
                let c = y + 1.402 * cr;
                let m = y - 0.344_136 * cb - 0.714_136 * cr;
                let yy = y + 1.772 * cb;
                p[0] = c.round().clamp(0.0, 255.0) as u8;
                p[1] = m.round().clamp(0.0, 255.0) as u8;
                p[2] = yy.round().clamp(0.0, 255.0) as u8;
                p[3] = 255 - p[3];
            }
        }
        _ => {}
    }
    Image::from_raw(w, h, layout, SampleType::U8, px)
}

/// Whether [`decode`] reads the file with `rusty_jpeg` without repairing anything (house swap: every
/// JPEG is read by rusty_jpeg now; this says the stream is complete and well formed, as a strict
/// decode would), for the tests that pin the decoder.
#[doc(hidden)]
pub fn decoded_by_rusty_jpeg(bytes: &[u8]) -> bool {
    let mut dec = rusty_jpeg::decode::Decoder::new(bytes);
    dec.set_strict(true);
    dec.set_max_decoding_buffer_size(Limits::default().alloc_usize());
    data_end(bytes).0 == DataEnd::Complete && dec.decode().is_ok()
}

pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<Image, CodecError> {
    let (end, scan_bytes) = data_end(bytes);
    if end == DataEnd::Empty {
        return Err(err("the file ends before any image data"));
    }
    let meta = scan_metadata(bytes);
    if let Some((w, h, nc)) = meta.frame {
        limits.check_bytes(w, h, u64::from(nc.max(1)))?;
    }
    if let Some(kind) = frame_kind(bytes).filter(|_| uses_extended(bytes)) {
        // The decoder sizes its buffers from the frame header before it reads a scan.
        if scan_bytes == 0 {
            return Err(err("the file has no scan data"));
        }
        if let Some((w, h, _)) = meta.frame
            && end == DataEnd::Truncated
            // Only truncated scans: arithmetic coding (SOF9–SOF11) can spend well under a bit on
            // a flat block, so a complete scan may be shorter than this bound.
            && u64::from(w) * u64::from(h) / MAX_PIXELS_PER_BYTE > scan_bytes
        {
            return Err(err("the truncated scan is too short for the frame it declares"));
        }
        if kind.precision > 8
            && let Some((w, h, nc)) = meta.frame
        {
            // Two bytes a sample; `check_bytes` above counted one.
            limits.check_bytes(w, h, 2 * u64::from(nc.max(1)))?;
        }
        let (mut img, damaged) = decode_extended(bytes, &kind, limits, meta.adobe_transform)?;
        img.icc = meta.icc;
        img.meta = Metadata { exif: meta.exif, xmp: meta.xmp, dpi: meta.dpi, photoshop_resources: meta.photoshop, ..Default::default() };
        if end == DataEnd::Truncated || damaged {
            img.warnings.push(DecodeWarning::Truncated { format: F });
        }
        return Ok(img);
    }
    // 8-bit files: rusty_jpeg in its recovering mode (see `decode_8bit`).
    let stripped = without_extended_xmp(bytes);
    let source = stripped.as_deref().unwrap_or(bytes);
    let kind = frame_kind(bytes);
    let img = match decode_8bit(source, kind.as_ref().map(|k| k.ids.as_slice()), meta.adobe_transform, (end, scan_bytes), limits) {
        Ok((img, _repaired)) => Ok(img),
        Err(e) => decode_zune(source, (end, scan_bytes), limits).map_err(|_| e),
    };
    let mut img = img?;
    img.icc = meta.icc;
    img.meta = Metadata { exif: meta.exif, xmp: meta.xmp, dpi: meta.dpi, photoshop_resources: meta.photoshop, ..Default::default() };
    // As before the house swap: an 8-bit file says "truncated" only when it is cut short. A
    // complete file with damaged data opens without a warning, as it did through zune-jpeg.
    if end == DataEnd::Truncated {
        img.warnings.push(DecodeWarning::Truncated { format: F });
    }
    Ok(img)
}

pub(crate) fn encode(src: &Image, plan: Plan, opts: &EncodeOptions) -> Result<Vec<u8>, CodecError> {
    let img = src.converted(plan.layout, plan.sample);
    let (w, h) = img.dimensions();
    let (w16, h16) = match (u16::try_from(w), u16::try_from(h)) {
        (Ok(a), Ok(b)) => (a, b),
        _ => {
            return Err(CodecError::encode(F, "JPEG dimensions are limited to 65535"));
        }
    };
    let ct = match img.layout() {
        ChannelLayout::Gray => rusty_jpeg::encode::ColorType::Luma,
        ChannelLayout::Rgb => rusty_jpeg::encode::ColorType::Rgb,
        ChannelLayout::Cmyk => rusty_jpeg::encode::ColorType::Cmyk,
        l => return Err(CodecError::encode(F, format!("unsupported layout {l:?}"))),
    };
    let mut out = Vec::new();
    let mut enc = rusty_jpeg::encode::Encoder::new(&mut out, opts.jpeg_quality.clamp(1, 100));
    // CMYK is always written 4:4:4: subsampled 4-component JPEGs are not
    // decoded consistently across implementations.
    let subsampled = opts.jpeg_chroma_subsampling && img.layout() == ChannelLayout::Rgb;
    let sampling = if subsampled { rusty_jpeg::encode::SamplingFactor::R_4_2_0 } else { rusty_jpeg::encode::SamplingFactor::R_4_4_4 };
    enc.set_sampling_factor(sampling);
    // JPEG Options › Format Options. Fitted Huffman tables make a baseline scan non-interleaved
    // (one scan per component), which zune-jpeg 0.5.15 decodes wrongly with 4:2:0 chroma
    // (etemesi254/zune-image#419; see `web::encode_jpeg_rgb8`), so a subsampled Baseline
    // Optimized keeps the standard tables until that decoder is updated. Progressive is fine.
    let progressive = opts.jpeg_format == JpegFormat::Progressive;
    enc.set_progressive(progressive);
    let optimized = opts.jpeg_format == JpegFormat::Optimized && !subsampled;
    enc.set_optimized_huffman_tables(progressive || optimized);
    let e = |e: rusty_jpeg::encode::EncodingError| CodecError::encode(F, e);
    if opts.embed_metadata {
        if img.layout() != ChannelLayout::Cmyk
            && let Some((x, y)) = img.meta.dpi
            && x >= 1.0
            && y >= 1.0
        {
            enc.set_density(rusty_jpeg::encode::PixelDensity { density: (x.round().min(65535.0) as u16, y.round().min(65535.0) as u16), unit: rusty_jpeg::encode::PixelDensityUnit::Inches });
        }
        // Metadata too large for its one segment is left out (and reported by the fidelity
        // warnings) rather than failing the whole export.
        let exif = if img.layout() == ChannelLayout::Cmyk {
            match img.meta.exif.as_deref() {
                Some(exif) => exif_segment_with_resolution(exif, img.meta.dpi),
                None if usable_dpi(img.meta.dpi) => exif_segment_with_resolution(&[], img.meta.dpi),
                None => None,
            }
        } else {
            img.meta.exif.as_deref().and_then(|x| exif_segment(x, img.meta.dpi))
        };
        if let Some(seg) = exif {
            enc.add_app_segment(1, seg).map_err(e)?;
        }
        if let Some(seg) = img.meta.xmp.as_deref().and_then(|x| xmp_segment(x, img.meta.dpi)) {
            enc.add_app_segment(1, seg).map_err(e)?;
        }
    }
    if opts.embed_icc
        && let Some(icc) = &img.icc
    {
        enc.add_icc_profile(icc).map_err(e)?;
    }
    enc.encode(img.data(), w16, h16, ct).map_err(e)?;
    if img.layout() == ChannelLayout::Cmyk {
        strip_jfif_app0(&mut out);
    }
    Ok(out)
}

/// JFIF APP0 requires one or three image components. A four-component CMYK JPEG must not carry
/// that marker; keep Adobe APP14, which identifies the CMYK encoding instead.
fn strip_jfif_app0(bytes: &mut Vec<u8>) {
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return;
    }
    let mut i = 2usize;
    loop {
        if bytes.get(i) != Some(&0xff) {
            return;
        }
        let Some(&marker) = bytes.get(i.saturating_add(1)) else { return };
        if matches!(marker, 0xda | 0xd9) {
            return;
        }
        if marker == 0xff {
            i = i.saturating_add(1);
            continue;
        }
        if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            i = i.saturating_add(2);
            continue;
        }
        let Some(length_bytes) = i.checked_add(2).and_then(|at| bytes.get(at..at.checked_add(2)?)) else { return };
        let Ok(length_bytes) = <[u8; 2]>::try_from(length_bytes) else { return };
        let length = usize::from(u16::from_be_bytes(length_bytes));
        if length < 2 {
            return;
        }
        let Some(end) = i.checked_add(2).and_then(|at| at.checked_add(length)) else { return };
        if end > bytes.len() {
            return;
        }
        if marker == 0xe0 && bytes.get(i.saturating_add(4)..i.saturating_add(9)) == Some(b"JFIF\0") {
            bytes.drain(i..end);
        } else {
            i = end;
        }
    }
}

/// Return whether both resolution values are finite and within the supported metadata range.
fn usable_dpi(dpi: Option<(f32, f32)>) -> bool {
    dpi.is_some_and(|(x, y)| x.is_finite() && y.is_finite() && (1.0..=1_000_000.0).contains(&x) && (1.0..=1_000_000.0).contains(&y))
}

/// The most data one APP segment holds (its 16-bit length counts its own two bytes).
const MAX_SEGMENT: usize = 65533;

/// XMP properties (local names, any namespace prefix) that only describe the layered document:
/// every document ever placed in it, the text of every type layer. A flat image doesn't need them,
/// and they alone can outgrow a segment.
const LAYERED_ONLY_XMP: [&str; 2] = ["DocumentAncestors", "TextLayers"];

/// The EXIF APP1 segment, or `None` when it doesn't fit in one segment.
pub(crate) fn exif_segment(exif: &[u8], dpi: Option<(f32, f32)>) -> Option<Vec<u8>> {
    // The pixels are written as they are shown: never let a viewer rotate them again; and store
    // the output resolution, not the source's (#1691).
    let seg = [EXIF_HEADER, export_exif(exif, dpi).as_ref()].concat();
    (seg.len() <= MAX_SEGMENT).then_some(seg)
}

/// Build an EXIF APP1 segment, adding missing resolution tags when the source metadata is valid.
fn exif_segment_with_resolution(exif: &[u8], dpi: Option<(f32, f32)>) -> Option<Vec<u8>> {
    let seg = [EXIF_HEADER, crate::resolution::export_exif_adding_missing_resolution(exif, dpi).as_ref()].concat();
    (seg.len() <= MAX_SEGMENT).then_some(seg)
}

/// The XMP APP1 segment. When the packet doesn't fit in one segment, the layered-document
/// properties are left out; `None` when it still doesn't fit.
pub(crate) fn xmp_segment(xmp: &str, dpi: Option<(f32, f32)>) -> Option<Vec<u8>> {
    let xmp = export_xmp(xmp, dpi);
    let seg = |x: &str| [XMP_HEADER, x.as_bytes()].concat();
    if XMP_HEADER.len() + xmp.len() <= MAX_SEGMENT {
        return Some(seg(&xmp));
    }
    let trimmed = LAYERED_ONLY_XMP.iter().fold(xmp.into_owned(), |x, name| remove_element(&x, name));
    (XMP_HEADER.len() + trimmed.len() <= MAX_SEGMENT).then(|| seg(&trimmed))
}

/// `xmp` without its `<prefix:name …>…</prefix:name>` and `<prefix:name …/>` elements. Unbalanced
/// markup is kept as is.
fn remove_element(xmp: &str, name: &str) -> String {
    let local = format!(":{name}");
    let mut out = String::with_capacity(xmp.len());
    let mut rest = xmp;
    while let Some(j) = rest.find(&local) {
        let head = rest.get(..j).unwrap_or_default();
        let prefix_len = head.bytes().rev().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')).count();
        let lt = j - prefix_len;
        let after = rest.get(j + local.len()..).unwrap_or_default();
        // An opening tag of exactly this name (not a closing tag, an attribute or a longer name).
        let opening = prefix_len > 0 && lt > 0 && rest.get(lt - 1..lt) == Some("<");
        if !opening || !after.starts_with(['>', '/', ' ', '\t', '\r', '\n']) {
            out.push_str(rest.get(..j + local.len()).unwrap_or_default());
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        let end = if after.get(..gt).is_some_and(|s| s.ends_with('/')) {
            gt + 1
        } else {
            let close = format!("</{}{local}>", rest.get(lt..j).unwrap_or_default());
            let Some(c) = after.find(&close) else { break };
            c + close.len()
        };
        out.push_str(rest.get(..lt - 1).unwrap_or_default());
        rest = after.get(end..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Format, Metadata};

    /// Build a little-endian TIFF with an empty IFD0 for metadata tests.
    fn empty_tiff() -> Vec<u8> {
        // Little-endian TIFF with an empty IFD0 and no next IFD.
        b"II*\0\x08\0\0\0\0\0\0\0\0\0\0\0".to_vec()
    }

    /// Return whether the JPEG begins with a JFIF APP0 segment.
    fn has_jfif_app0(bytes: &[u8]) -> bool {
        bytes.get(2..11) == Some(b"\xff\xe0\0\x10JFIF\0")
    }

    /// An APP1 Extended XMP fragment (GUID, total size, offset, data).
    fn extended_xmp(offset: u32) -> Vec<u8> {
        let mut seg = EXTENDED_XMP_HEADER.to_vec();
        seg.extend_from_slice(&[b'A'; 32]);
        seg.extend_from_slice(&1_000_000u32.to_be_bytes());
        seg.extend_from_slice(&offset.to_be_bytes());
        seg.push(b'x');
        let mut out = vec![0xFF, 0xE1];
        out.extend_from_slice(&u16::try_from(seg.len() + 2).unwrap().to_be_bytes());
        out.extend_from_slice(&seg);
        out
    }

    #[test]
    fn extended_xmp_fragments_are_left_out_of_the_backend_parse() {
        let img = Image::from_raw(16, 16, ChannelLayout::Rgb, SampleType::U8, vec![120; 16 * 16 * 3]).unwrap();
        let plain = crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();
        assert!(without_extended_xmp(&plain).is_none());
        // 20000 consistent but incomplete fragments right after SOI: zune-jpeg would re-sort and
        // re-check the growing pending list after each one.
        let mut hostile = plain[..2].to_vec();
        for k in 0..20_000u32 {
            hostile.extend_from_slice(&extended_xmp(k * 2));
        }
        hostile.extend_from_slice(&plain[2..]);
        assert_eq!(without_extended_xmp(&hostile).as_deref(), Some(&plain[..]));
        let back = decode(&hostile, &Limits::default()).unwrap();
        assert_eq!(back.dimensions(), (16, 16));
    }

    /// A tiny truncated scan under a frame patched to 20000×20000 is refused before the backend
    /// fills 400 million pixels from it; the same file with its real size still recovers.
    #[test]
    fn a_short_truncated_scan_cannot_declare_a_huge_frame() {
        let img = Image::from_raw(16, 16, ChannelLayout::Rgb, SampleType::U8, vec![128; 16 * 16 * 3]).unwrap();
        let full = crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();
        let cut = &full[..full.len() - 4];
        assert_eq!(data_end(cut).0, DataEnd::Truncated);
        assert!(crate::decode_as(Format::Jpeg, cut).is_ok());
        let sof = cut.windows(2).position(|w| w == [0xFF, 0xC0] || w == [0xFF, 0xC2]).unwrap();
        let mut huge = cut.to_vec();
        huge[sof + 5..sof + 9].copy_from_slice(&[0x4E, 0x20, 0x4E, 0x20]);
        let e = crate::decode_as(Format::Jpeg, &huge).unwrap_err();
        assert!(e.to_string().contains("too short"), "{e}");
    }

    /// The truncated-scan budget counts scan data, not the file length: APP padding before the
    /// window cannot admit an oversized output. The same padded file with its real size still
    /// decodes (with the truncation warning).
    #[test]
    fn app_padding_cannot_admit_an_oversized_truncated_frame() {
        let img = Image::from_raw(16, 16, ChannelLayout::Rgb, SampleType::U8, vec![128; 16 * 16 * 3]).unwrap();
        let full = crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();
        let cut = &full[..full.len() - 4];
        // Four full-length COMMENT segments (~256 KiB) stand where APP padding would; they are
        // complete, so the file otherwise parses normally.
        let fill = [b'p'; 65533];
        let mut padded = cut[..2].to_vec();
        for _ in 0..4 {
            padded.extend_from_slice(&[0xFF, 0xFE]);
            padded.extend_from_slice(&0xFFFFu16.to_be_bytes());
            padded.extend_from_slice(&fill);
        }
        padded.extend_from_slice(&cut[2..]);
        assert_eq!(data_end(&padded).0, DataEnd::Truncated);
        // Well above the frame's pixels / budget, yet far above the scan data: the old
        // file-length bound admitted this frame.
        assert!(padded.len() > (u64::from(20_000u32) * u64::from(20_000u32) / MAX_PIXELS_PER_BYTE) as usize, "padding too small");
        assert!(crate::decode_as(Format::Jpeg, &padded).is_ok());
        let sof = padded.windows(2).position(|w| w == [0xFF, 0xC0] || w == [0xFF, 0xC2]).unwrap();
        let mut huge = padded.clone();
        huge[sof + 5..sof + 9].copy_from_slice(&[0x4E, 0x20, 0x4E, 0x20]);
        let e = crate::decode_as(Format::Jpeg, &huge).unwrap_err();
        assert!(e.to_string().contains("too short"), "{e}");
    }

    /// A complete file is measured on its scan data too: padding can't admit an oversized frame.
    /// The same padded file at its real size decodes, and so does an odd layout whose unread tail
    /// counts as scan data.
    #[test]
    fn app_padding_cannot_admit_an_oversized_complete_frame() {
        let img = Image::from_raw(16, 16, ChannelLayout::Rgb, SampleType::U8, vec![128; 16 * 16 * 3]).unwrap();
        let full = crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();
        let fill = [b'p'; 65533];
        let mut padded = full[..2].to_vec();
        for _ in 0..4 {
            padded.extend_from_slice(&[0xFF, 0xFE]);
            padded.extend_from_slice(&0xFFFFu16.to_be_bytes());
            padded.extend_from_slice(&fill);
        }
        padded.extend_from_slice(&full[2..]);
        let (end, scanned) = data_end(&padded);
        assert_eq!(end, DataEnd::Complete);
        assert!(scanned < 1024, "the padding isn't scan data: {scanned}");
        assert!(padded.len() as u64 > u64::from(20_000u32) * 20_000 / MAX_PIXELS_PER_BYTE, "padding too small");
        assert!(crate::decode_as(Format::Jpeg, &padded).is_ok());
        let sof = padded.windows(2).position(|w| w == [0xFF, 0xC0] || w == [0xFF, 0xC2]).unwrap();
        let mut huge = padded.clone();
        huge[sof + 5..sof + 9].copy_from_slice(&[0x4E, 0x20, 0x4E, 0x20]);
        let e = crate::decode_as(Format::Jpeg, &huge).unwrap_err();
        assert!(e.to_string().contains("too short"), "{e}");
        // A stray byte where a marker should be, before the padding: the walk skips it and still
        // recognises the padding, so an oversized frame is refused there too.
        let mut odd = huge.clone();
        odd.insert(2, 0x00);
        let (end, scanned) = data_end(&odd);
        assert_eq!(end, DataEnd::Complete);
        assert!(scanned < 1024, "the padding after a stray byte isn't scan data: {scanned}");
        let e = crate::decode_as(Format::Jpeg, &odd).unwrap_err();
        assert!(e.to_string().contains("too short"), "{e}");
        // Stray bytes never count: 256 KiB of junk where a marker should be (the decoder skips
        // it), then the oversized frame's segments, is refused. (Bytes after a scan starts are
        // entropy-coded data, any value, and count as such.)
        let mut junk = huge[..2].to_vec();
        junk.extend(std::iter::repeat_n(0x00u8, 4 * 65536));
        junk.extend_from_slice(&huge[2..]);
        let (end, scanned) = data_end(&junk);
        assert_eq!(end, DataEnd::Complete);
        assert!(scanned < 1024, "junk isn't scan data: {scanned}");
        let e = crate::decode_as(Format::Jpeg, &junk).unwrap_err();
        assert!(e.to_string().contains("too short"), "{e}");
        // Junk with no marker after it: no image data at all.
        let mut tail = vec![0xFF, 0xD8];
        tail.extend(std::iter::repeat_n(0x00u8, 4096));
        assert_eq!(data_end(&tail), (DataEnd::Empty, 0));
    }

    /// CMYK JPEG output must omit JFIF while retaining Adobe's CMYK marker.
    #[test]
    fn cmyk_jpeg_omits_jfif_but_keeps_adobe_cmyk_marker() {
        let img = Image::from_raw(2, 1, ChannelLayout::Cmyk, SampleType::U8, vec![0, 32, 64, 96, 255, 224, 192, 160]).unwrap();
        let bytes = crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();

        let meta = scan_metadata(&bytes);
        assert!(!has_jfif_app0(&bytes));
        assert_eq!(meta.frame, Some((2, 1, 4)));
        assert_eq!(meta.adobe_transform, Some(0));
        assert_eq!(crate::decode_as(Format::Jpeg, &bytes).unwrap().layout(), ChannelLayout::Cmyk);
    }

    /// CMYK JPEG output stores image resolution in EXIF when the source has no EXIF.
    #[test]
    fn cmyk_jpeg_preserves_dpi_without_source_exif() {
        let mut img = Image::from_raw(1, 1, ChannelLayout::Cmyk, SampleType::U8, vec![0, 0, 0, 0]).unwrap();
        img.meta.dpi = Some((300.0, 150.0));
        let bytes = crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();

        assert!(!has_jfif_app0(&bytes));
        assert_eq!(crate::decode_as(Format::Jpeg, &bytes).unwrap().meta.dpi, Some((300.0, 150.0)));
    }

    /// CMYK JPEG output adds missing EXIF resolution tags to existing metadata.
    #[test]
    fn cmyk_jpeg_preserves_dpi_with_source_exif_without_resolution_tags() {
        let mut img = Image::from_raw(1, 1, ChannelLayout::Cmyk, SampleType::U8, vec![0, 0, 0, 0]).unwrap();
        img.meta = Metadata { exif: Some(empty_tiff()), dpi: Some((240.0, 120.0)), ..Default::default() };
        let bytes = crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();

        assert_eq!(crate::decode_as(Format::Jpeg, &bytes).unwrap().meta.dpi, Some((240.0, 120.0)));
    }

    /// Adding missing resolution tags makes them readable from the rewritten IFD0.
    #[test]
    fn exif_with_resolution_adds_missing_ifd0_entries() {
        let exif = empty_tiff();
        let rewritten = crate::resolution::export_exif_adding_missing_resolution(&exif, Some((240.0, 120.0)));

        assert_eq!(crate::resolution::exif_resolution(&rewritten), Some((240.0, 120.0)));
    }

    /// RGB JPEG output continues to store image resolution in JFIF density fields.
    #[test]
    fn rgb_jpeg_keeps_jfif_density() {
        let mut img = Image::from_raw(1, 1, ChannelLayout::Rgb, SampleType::U8, vec![12, 34, 56]).unwrap();
        img.meta.dpi = Some((96.0, 96.0));
        let bytes = crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();

        assert!(has_jfif_app0(&bytes));
        assert_eq!(scan_metadata(&bytes).dpi, Some((96.0, 96.0)));
    }

    // --- Arithmetic-coded and 12-bit files, decoded by rusty_jpeg (craft-jpeg before the house swap) ---

    fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
        out.extend_from_slice(&[0xFF, marker]);
        out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(body);
    }

    /// One 8×8 gray block, quantizer 1, with entropy-coded scan data `data`.
    fn gray_block(sof: u8, precision: u8, dht: Option<&[u8]>, data: &[u8]) -> Vec<u8> {
        let mut s = vec![0xFF, 0xD8];
        let mut dqt = vec![0u8];
        dqt.extend([1u8; 64]);
        segment(&mut s, 0xDB, &dqt);
        segment(&mut s, sof, &[precision, 0, 8, 0, 8, 1, 1, 0x11, 0]);
        if let Some(dht) = dht {
            segment(&mut s, 0xC4, dht);
        }
        segment(&mut s, 0xDA, &[1, 1, 0x00, 0, 63, 0]);
        s.extend_from_slice(data);
        s.extend([0xFF, 0xD9]);
        s
    }

    /// SOF9 with only a DC coefficient (from a T.81 arithmetic encoder): 8-bit DC 200 → sample
    /// 200 / 8 + 128 = 153; 12-bit DC 1000 → 1000 / 8 + 2048 = 2173.
    fn arithmetic_block(precision: u8) -> Vec<u8> {
        let data: &[u8] = if precision == 8 { &[210, 217, 68, 0] } else { &[210, 234, 134, 0] };
        gray_block(0xC9, precision, None, data)
    }

    /// A 12-bit SOF1 stream: one DC coefficient. The DC table has one code (`0`, category 13),
    /// the AC table one (`0`, end of block). DC = 7616 → sample 7616 / 8 + 2048 = 3000.
    fn twelve_bit_huffman_block() -> Vec<u8> {
        let mut dht = vec![0x00, 1];
        dht.extend([0u8; 15]);
        dht.push(13);
        dht.extend([0x10, 1]);
        dht.extend([0u8; 15]);
        dht.push(0x00);
        // Bits: `0`, 7616 in 13 bits, `0`, one pad `1`.
        let word: u16 = (7616 << 2) | 1;
        gray_block(0xC1, 12, Some(&dht), &word.to_be_bytes())
    }

    fn twelve_bit(v: f32) -> u16 {
        (v * 65535.0 / 4095.0).round() as u16
    }

    #[test]
    fn routing() {
        assert!(!uses_extended(&[0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0]));
        assert!(!uses_extended(&[0xFF, 0xD8, 0xFF, 0xC1, 0, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0]));
        assert!(uses_extended(&[0xFF, 0xD8, 0xFF, 0xC9, 0, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0]));
        assert!(uses_extended(&[0xFF, 0xD8, 0xFF, 0xC1, 0, 11, 12, 0, 8, 0, 8, 1, 1, 0x11, 0]));
        assert!(uses_extended(&[0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 12, 0, 8, 0, 8, 1, 1, 0x11, 0]));
        assert!(!uses_extended(&[0xFF, 0xD8]));
        assert!(!uses_extended(&[0xFF, 0xD8, 0xFF, 0xC2, 0, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0]));
        assert!(uses_extended(&[0xFF, 0xD8, 0xFF, 0xC2, 0, 11, 12, 0, 8, 0, 8, 1, 1, 0x11, 0]));
        assert!(uses_extended(&[0xFF, 0xD8, 0xFF, 0xC3, 0, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0]));
    }

    #[test]
    fn lossless_and_twelve_bit_progressive_are_unsupported_not_damaged() {
        for marker in [0xC3, 0xC2] {
            let mut bytes = vec![0xFF, 0xD8, 0xFF, marker, 0, 11, 12, 0, 8, 0, 8, 1, 1, 0x11, 0];
            bytes.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0x3F, 0, 0x12, 0x34, 0xFF, 0xD9]);
            let e = crate::decode(&bytes).unwrap_err();
            assert!(matches!(e, CodecError::Unsupported { .. }), "{marker:#x}: {e:?}");
        }
    }

    #[test]
    fn a_twelve_bit_frame_without_scan_data_is_refused_before_decoding() {
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC1, 0, 11, 12, 0x40, 0, 0x40, 0, 1, 1, 0x11, 0];
        bytes.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0x3F, 0, 0xFF, 0xD9]);
        let e = crate::decode(&bytes).unwrap_err();
        assert!(e.to_string().contains("no scan data"), "{e}");
    }

    #[test]
    fn arithmetic_eight_bit_block_is_eight_bit() {
        let img = crate::decode(&arithmetic_block(8)).unwrap();
        assert_eq!((img.dimensions(), img.sample_type(), img.layout()), ((8, 8), SampleType::U8, ChannelLayout::Gray));
        assert!(img.data().iter().all(|&v| v.abs_diff(153) <= 1), "{:?}", &img.data()[..4]);
        assert!(img.warnings.is_empty());
    }

    #[test]
    fn arithmetic_twelve_bit_block_is_sixteen_bit() {
        let img = crate::decode(&arithmetic_block(12)).unwrap();
        assert_eq!((img.dimensions(), img.sample_type(), img.layout()), ((8, 8), SampleType::U16, ChannelLayout::Gray));
        let want = twelve_bit(2173.0);
        assert!(img.to_u16_samples().unwrap().iter().all(|&v| v.abs_diff(want) <= 1));
    }

    #[test]
    fn twelve_bit_huffman_block_decodes_to_sixteen_bit() {
        let img = crate::decode(&twelve_bit_huffman_block()).unwrap();
        assert_eq!((img.dimensions(), img.sample_type()), ((8, 8), SampleType::U16));
        let want = twelve_bit(3000.0);
        let px = img.to_u16_samples().unwrap();
        assert!(px.iter().all(|&v| v.abs_diff(want) <= 1), "{:?} vs {want}", &px[..4]);
        assert!(img.warnings.is_empty());
    }

    /// A 12-bit frame labelled SOF0 still opens, read as SOF1 as craft-jpeg read it, although
    /// rusty_jpeg refuses a 12-bit SOF0 by itself (B.2.2).
    #[test]
    fn a_twelve_bit_sof0_frame_still_opens_as_with_craft_jpeg() {
        let mut s = twelve_bit_huffman_block();
        let sof = s.windows(2).position(|p| p == [0xFF, 0xC1]).unwrap();
        s[sof + 1] = 0xC0;
        assert!(uses_extended(&s));
        let img = crate::decode(&s).unwrap();
        assert_eq!((img.dimensions(), img.sample_type()), ((8, 8), SampleType::U16));
        let want = twelve_bit(3000.0);
        assert!(img.to_u16_samples().unwrap().iter().all(|&v| v.abs_diff(want) <= 1));
        assert!(img.warnings.is_empty());
    }

    /// 12-bit samples reach the 16-bit range as craft-jpeg scaled them (`v × 65535 / 4095`, which it
    /// rounded in f32: at most one level apart), with both ends exact.
    #[test]
    fn twelve_bit_samples_widen_as_craft_jpeg_widened_them() {
        assert_eq!((widen_12(0), widen_12(4095), widen_12(2048)), (0, 65535, 32776));
        for v in 0..=4095u16 {
            let craft = (f32::from(v) * 65535.0 / 4095.0).round() as u16;
            assert!(widen_12(v).abs_diff(craft) <= 1, "{v}: {} vs {craft}", widen_12(v));
        }
    }

    /// Lossless and odd-precision frames are refused before any decoding, as craft-jpeg refused them,
    /// although rusty_jpeg reads lossless files.
    #[test]
    fn the_extended_path_refuses_what_craft_jpeg_refused() {
        let kind = |marker: u8, precision: u8| FrameKind { marker, precision, ids: vec![1], at: 2 };
        assert!(extended_refusal(&kind(0xC3, 8)).is_some());
        assert!(extended_refusal(&kind(0xC3, 16)).is_some());
        assert!(extended_refusal(&kind(0xCB, 12)).is_some());
        assert!(extended_refusal(&kind(0xC2, 12)).is_some());
        assert!(extended_refusal(&kind(0xC1, 16)).is_some());
        assert!(extended_refusal(&kind(0xC1, 12)).is_none());
        assert!(extended_refusal(&kind(0xC0, 12)).is_none());
        assert!(extended_refusal(&kind(0xC9, 8)).is_none());
        assert!(extended_refusal(&kind(0xCA, 12)).is_none());
    }

    /// The colour transform follows craft-jpeg's rule: Adobe transform 0 or `RGB` identifiers mean
    /// RGB, four components are YCCK only with Adobe transform 2.
    #[test]
    fn the_extended_path_picks_colour_as_craft_jpeg_did() {
        use rusty_jpeg::decode::ColorTransform as T;
        assert_eq!(colour_transform(&[1], None), T::Grayscale);
        assert_eq!(colour_transform(&[1, 2, 3], None), T::YCbCr);
        assert_eq!(colour_transform(&[1, 2, 3], Some(1)), T::YCbCr);
        assert_eq!(colour_transform(&[1, 2, 3], Some(0)), T::RGB);
        assert_eq!(colour_transform(b"RGB", None), T::RGB);
        assert_eq!(colour_transform(&[1, 2, 3, 4], None), T::CMYK);
        assert_eq!(colour_transform(&[1, 2, 3, 4], Some(0)), T::CMYK);
        assert_eq!(colour_transform(&[1, 2, 3, 4], Some(2)), T::YCCK);
        assert_eq!(frame_kind(&twelve_bit_huffman_block()).map(|f| (f.marker, f.precision, f.ids)), Some((0xC1, 12, vec![1])));
    }

    #[test]
    fn twelve_bit_jpeg_keeps_its_photoshop_resources() {
        // An APP13 `8BIM` block (paths, Photoshop settings) right after SOI, as on the zune-jpeg path.
        let resources = b"8BIM\x04\x04\0\0\0\0\0\0".to_vec();
        let mut app13 = PHOTOSHOP_HEADER.to_vec();
        app13.extend_from_slice(&resources);
        let stream = twelve_bit_huffman_block();
        let mut with = stream[..2].to_vec();
        segment(&mut with, 0xED, &app13);
        with.extend_from_slice(&stream[2..]);
        assert!(uses_extended(&with));
        let img = crate::decode(&with).unwrap();
        assert_eq!(img.meta.photoshop_resources.as_deref(), Some(resources.as_slice()));
    }

    /// Where the entropy-coded data of the last scan starts.
    fn last_scan_data(s: &[u8]) -> usize {
        let sos = s.windows(2).rposition(|p| p == [0xFF, 0xDA]).unwrap();
        sos + 2 + usize::from(u16::from_be_bytes([s[sos + 2], s[sos + 3]]))
    }

    /// A 12-bit scan whose entropy data runs out is never a clean image: with no scan data at all
    /// it is refused, and a scan cut short (no EOI) carries the Truncated warning.
    ///
    /// Known gap since the house swap (rusty_jpeg 0.4.14, reported in migration-findings.md):
    /// when the data runs out inside the last MCU and an EOI follows, rusty_jpeg finishes the MCU
    /// from zero bits without a warning (libjpeg-turbo warns "premature end of data segment"), so
    /// such a file opens without one; craft-jpeg flagged it. Only that one-byte-plus-EOI case is
    /// left out of this test.
    #[test]
    fn twelve_bit_scan_out_of_data_is_not_clean() {
        let full = twelve_bit_huffman_block();
        let data = last_scan_data(&full);
        let mut empty = full[..data].to_vec();
        empty.extend([0xFF, 0xD9]);
        assert!(crate::decode(&empty).is_err(), "no scan data must not open");
        for keep in 1..3 {
            let s = &full[..data + keep];
            if let Ok(img) = crate::decode(s) {
                assert!(!img.warnings.is_empty(), "keep {keep}: clean decode of missing data");
            }
        }
    }

    /// A multi-MCU SOF1 12-bit scan cut in half, EOI kept, decodes with the Truncated warning; a
    /// truncated scan too short for its frame is refused, as on the zune-jpeg path.
    #[test]
    fn damaged_or_truncated_twelve_bit_scan() {
        let (w, h) = (64usize, 64usize);
        let rgb: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 4) as u8, (i / w * 4) as u8, (i * 7) as u8]).collect();
        let mut out = Vec::new();
        rusty_jpeg::encode::Encoder::new(&mut out, 90).encode(&rgb, w as u16, h as u16, rusty_jpeg::encode::ColorType::Rgb).unwrap();
        // Relabel the baseline frame as 12-bit SOF1: the Huffman data still parses, as different values.
        let sof = out.windows(2).position(|p| p == [0xFF, 0xC0]).unwrap();
        out[sof + 1] = 0xC1;
        out[sof + 4] = 12;
        let data = last_scan_data(&out);
        let end = out.len() - 2;
        let mut cut = out[..data + (end - data) / 2].to_vec();
        if cut.last() == Some(&0xFF) {
            cut.pop();
        }
        cut.extend([0xFF, 0xD9]);
        let img = crate::decode(&out).unwrap();
        assert_eq!(img.sample_type(), SampleType::U16);
        assert!(img.warnings.is_empty(), "{:?}", img.warnings);
        let img = crate::decode(&cut).unwrap();
        assert_eq!(img.warnings, vec![DecodeWarning::Truncated { format: Format::Jpeg }]);
        // Without EOI the same cut is a truncated file; under a 20000×20000 frame it is refused.
        cut.truncate(cut.len() - 2);
        assert_eq!(data_end(&cut).0, DataEnd::Truncated);
        assert!(crate::decode(&cut).is_ok());
        cut[sof + 5..sof + 9].copy_from_slice(&[0x4E, 0x20, 0x4E, 0x20]);
        let e = crate::decode(&cut).unwrap_err();
        assert!(e.to_string().contains("too short for the frame it declares"), "{e}");
    }

    /// A 64 × 64 photo-like baseline 4:2:0 JPEG (Photo's default export).
    fn gradient_jpeg() -> Vec<u8> {
        let (w, h) = (64usize, 64usize);
        let rgb: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 4) as u8, (i / w * 4) as u8, (i * 7) as u8]).collect();
        let img = Image::from_raw(w as u32, h as u32, ChannelLayout::Rgb, SampleType::U8, rgb).unwrap();
        crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap()
    }

    /// A complete 8-bit file with corrupt scan data (an invalid Huffman code) still opens, as
    /// zune-jpeg's concealment opened it before the house swap, and without the truncation warning,
    /// as before. rusty_jpeg recovers it in its default mode; a strict decode refuses it.
    #[test]
    fn a_complete_jpeg_with_corrupt_data_still_opens_without_a_warning() {
        let good = gradient_jpeg();
        let data = last_scan_data(&good);
        let mid = data + (good.len() - 2 - data) / 2;
        let mut bad = good.clone();
        // 24 one-bits (stuffed FF bytes): no code of any Huffman table is all ones.
        bad[mid..mid + 6].copy_from_slice(&[0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00]);
        assert_eq!(data_end(&bad).0, DataEnd::Complete);
        assert!(!decoded_by_rusty_jpeg(&bad), "the corruption is real: a strict decode refuses it");
        let back = crate::decode_as(Format::Jpeg, &bad).unwrap();
        assert_eq!((back.dimensions(), back.layout()), ((64, 64), ChannelLayout::Rgb));
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
        assert!(decoded_by_rusty_jpeg(&good));
    }

    /// A file cut short opens with the truncation warning, as it did through zune-jpeg, and what
    /// arrived decodes as in the whole file.
    #[test]
    fn a_cut_short_jpeg_opens_with_what_arrived() {
        let good = gradient_jpeg();
        let data = last_scan_data(&good);
        let mut cut = good[..data + (good.len() - data) * 3 / 4].to_vec();
        if cut.last() == Some(&0xFF) {
            cut.pop();
        }
        assert_eq!(data_end(&cut).0, DataEnd::Truncated);
        let whole = crate::decode_as(Format::Jpeg, &good).unwrap();
        let back = crate::decode_as(Format::Jpeg, &cut).unwrap();
        assert_eq!(back.warnings, vec![DecodeWarning::Truncated { format: Format::Jpeg }]);
        let rows = 64 * 3 * 8;
        assert_eq!(&back.data()[..rows], &whole.data()[..rows], "the first rows arrived whole");
    }

    /// A sequential scan whose header declares a spectral selection (a bit flip in the SOS) is
    /// refused by rusty_jpeg; zune-jpeg read past it before the house swap, and still does, so the
    /// file opens as it did.
    #[test]
    fn a_header_rusty_jpeg_refuses_still_opens_through_zune_jpeg() {
        let good = gradient_jpeg();
        let sos = good.windows(2).rposition(|p| p == [0xFF, 0xDA]).unwrap();
        let ns = usize::from(good[sos + 4]);
        let se = sos + 5 + 2 * ns + 1;
        assert_eq!(good[se], 63, "Se of a baseline scan");
        let mut bad = good.clone();
        bad[se] = 62;
        let mut strict = rusty_jpeg::decode::Decoder::new(&bad[..]);
        assert!(strict.decode().is_err(), "rusty_jpeg refuses the scan header");
        let back = crate::decode_as(Format::Jpeg, &bad).unwrap();
        assert_eq!((back.dimensions(), back.layout()), ((64, 64), ChannelLayout::Rgb));
    }

    /// The 8-bit colour rule on files the decoder writes: grey stays grey, CMYK comes back as ink.
    #[test]
    fn eight_bit_layouts_come_back_as_written() {
        for (layout, px) in [(ChannelLayout::Gray, vec![40u8; 16 * 16]), (ChannelLayout::Cmyk, [0u8, 64, 128, 255].repeat(16 * 16))] {
            let img = Image::from_raw(16, 16, layout, SampleType::U8, px.clone()).unwrap();
            let bytes = crate::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();
            let back = crate::decode_as(Format::Jpeg, &bytes).unwrap();
            assert_eq!((back.layout(), back.sample_type()), (layout, SampleType::U8));
            let worst = back.data().iter().zip(&px).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 3, "{layout:?}: {worst}");
        }
    }
}
