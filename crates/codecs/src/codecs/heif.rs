//! HEIF / HEIC (the iPhone and Mac photo format), read-only: see [`crate::ASYMMETRIC_EXCEPTIONS`].
//!
//! House swap (Remade With Rust): the container and the HEVC pictures are decoded by
//! `rff-format-heif` (on `rusty_h265`), and the colour conversion and the container's transforms
//! are craft-heif's, moved into [`ycc`], so a photo comes out as it did before. A file
//! `rff-format-heif` can't decode (it refuses monochrome-coded alpha, 4:2:2 and 4:4:4 `.HIF`,
//! overlays, sequences and layered files by name, and anything else it errors on) goes to the
//! optional `craft-heif` crate from craft-libs (heic-rs), the decoder before the swap, which
//! opens it or fails as it always did. Both come with this crate's `heif` feature. Without it,
//! HEIF files are still detected and opening one is an [`CodecError::Unsupported`] error, never a
//! panic.
//!
//! HEIF records orientation in the container (`irot`/`imir`, plus a `clap` crop), not in EXIF,
//! so those are applied by the decoder and the EXIF Orientation is rewritten to 1. Its EXIF tag
//! only mirrors what the container already says, and applying it as well would turn the photo
//! twice.

use crate::Format;
use crate::error::CodecError;
use crate::image::Image;
use crate::options::Limits;

#[cfg(feature = "heif")]
mod ycc;

const F: Format = Format::Heif;

/// The reason given when this build has no HEIF decoder.
#[cfg(not(feature = "heif"))]
pub(crate) const NOT_IN_BUILD: &str = "HEIC/HEIF support isn't included in this build of Freehold Photo";

#[cfg(not(feature = "heif"))]
pub(crate) fn decode(_bytes: &[u8], _limits: &Limits, _keep_orientation: bool) -> Result<Image, CodecError> {
    Err(CodecError::unsupported(F, NOT_IN_BUILD))
}

#[cfg(feature = "heif")]
fn err(e: craft_heif::Error) -> CodecError {
    match e {
        craft_heif::Error::Unsupported(what) => CodecError::unsupported(F, what),
        craft_heif::Error::Limit(what) => CodecError::LimitExceeded(what),
        craft_heif::Error::Malformed(what) => CodecError::malformed(F, what),
    }
}

/// Which decoder a file goes to, and why (house swap). Exposed for the gate and the tests.
#[cfg(feature = "heif")]
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeifRoute {
    /// rff-format-heif decoded it.
    House,
    /// rff-format-heif refused it as unsupported (its message): craft-heif's turn.
    Unsupported(String),
    /// rff-format-heif failed on it otherwise (its message): craft-heif's turn.
    Failed(String),
}

/// Why the house decoder didn't produce the image: a limit Photo itself enforces (final, as before
/// the swap), or anything else (the file goes to craft-heif).
#[cfg(feature = "heif")]
enum Miss {
    Final(CodecError),
    Fallback(HeifRoute),
}

#[cfg(feature = "heif")]
impl From<rff_core::Error> for Miss {
    fn from(e: rff_core::Error) -> Miss {
        let text = e.to_string();
        Miss::Fallback(match e {
            rff_core::Error::Unsupported(_) => HeifRoute::Unsupported(text),
            _ => HeifRoute::Failed(text),
        })
    }
}

#[cfg(feature = "heif")]
fn failed(what: &str) -> Miss {
    Miss::Fallback(HeifRoute::Failed(what.to_string()))
}

/// The route [`decode`] takes for `bytes` with default limits (gate and tests).
#[cfg(feature = "heif")]
#[doc(hidden)]
pub fn heif_route(bytes: &[u8]) -> HeifRoute {
    match decode_house(bytes, &Limits::default(), false) {
        Ok(_) => HeifRoute::House,
        Err(Miss::Fallback(r)) => r,
        Err(Miss::Final(e)) => HeifRoute::Failed(e.to_string()),
    }
}

#[cfg(feature = "heif")]
pub(crate) fn decode(bytes: &[u8], limits: &Limits, keep_orientation: bool) -> Result<Image, CodecError> {
    match decode_house(bytes, limits, keep_orientation) {
        Ok(img) => Ok(img),
        Err(Miss::Final(e)) => Err(e),
        Err(Miss::Fallback(_)) => decode_craft_heif(bytes, limits, keep_orientation),
    }
}

/// What rff-format-heif gives for the primary image: the coded pictures (no transform applied),
/// the transforms in `ipma` order, EXIF (TIFF structure) and XMP.
#[cfg(feature = "heif")]
struct HousePicture {
    decoded: rff_format_heif::Decoded,
    transforms: Vec<ycc::Transform>,
    exif: Option<Vec<u8>>,
    xmp: Option<String>,
}

/// Parse and decode with rff-format-heif. craft-heif refused an `iden` (or any primary that is
/// neither `hvc1` nor `grid`): so does this, and such a file goes to craft-heif as before.
#[cfg(feature = "heif")]
fn rff_decode(bytes: &[u8], opts: rff_format_heif::DecodeOptions) -> Result<HousePicture, rff_core::Error> {
    use rff_format::heif::Property;
    let heif = rff_format_heif::Heif::parse_with(bytes, opts)?;
    let primary = heif.primary_id()?;
    let kind = heif.file().item(primary).map(|it| it.item_type);
    if kind != Some(*b"hvc1") && kind != Some(*b"grid") {
        return Err(rff_core::Error::unsupported("heif: the primary image is neither hvc1 nor grid"));
    }
    let transforms = heif
        .file()
        .properties_of(primary)
        .filter_map(|(p, _)| match p {
            Property::Clap(c) => Some(ycc::Transform::Crop(*c)),
            Property::Irot(r) => Some(ycc::Transform::Rotate(*r)),
            Property::Imir(a) => Some(ycc::Transform::Mirror(*a)),
            _ => None,
        })
        .collect();
    let decoded = heif.decode_primary()?;
    let exif = heif.exif_tiff().map(std::borrow::Cow::into_owned);
    let xmp = heif.xmp().and_then(|x| String::from_utf8(x.into_owned()).ok()).map(|x| x.trim_end_matches('\0').to_string());
    Ok(HousePicture { decoded, transforms, exif, xmp })
}

/// rff-format-heif's primary-image description, with the coded (untransformed) size.
#[cfg(feature = "heif")]
fn rff_probe(bytes: &[u8], opts: rff_format_heif::DecodeOptions) -> Result<rff_format_heif::ImageInfo, rff_core::Error> {
    rff_format_heif::Heif::parse_with(bytes, opts)?.primary_info()
}

/// The house decoder: rff-format-heif for the container and HEVC, [`ycc`] for colour and transforms.
#[cfg(feature = "heif")]
fn decode_house(bytes: &[u8], limits: &Limits, keep_orientation: bool) -> Result<Image, Miss> {
    use crate::image::{ChannelLayout, SampleType};
    use rff_format_heif::DecodeOptions;
    let threads = if cfg!(target_arch = "wasm32") { 1 } else { 0 };
    // Coded pictures: the transforms are applied to the RGB pixels below, as craft-heif did.
    let base = DecodeOptions { threads, apply_transforms: false, ..DecodeOptions::default() };
    let info = std::panic::catch_unwind(|| rff_probe(bytes, base)).map_err(|_| failed("rff-format-heif panicked"))??;
    let layout = if info.has_alpha { ChannelLayout::Rgba } else { ChannelLayout::Rgb };
    let sample = if info.bit_depth > 8 { SampleType::U16 } else { SampleType::U8 };
    // The decoder's planes (u16), the 16-bit RGB conversion and the output copy are live at once.
    let peak = (layout.channels() * (2 + 2 + sample.bytes())) as u64;
    // Over a limit: craft-heif refuses it with its own message (as before the swap).
    limits.check_bytes(info.width, info.height, peak).map_err(|e| failed(&e.to_string()))?;
    let max_pixels = limits.max_pixels.min(limits.max_alloc / peak);
    let opts = DecodeOptions { limits: rff_format_heif::Limits { max_pixels, ..Default::default() }, ..base };
    let pic = std::panic::catch_unwind(|| rff_decode(bytes, opts)).map_err(|_| failed("rff-format-heif panicked"))??;
    let d = pic.decoded;
    let (w, h) = (d.image.width as usize, d.image.height as usize);
    if !keep_orientation {
        // The size after transforms passes the same check (a quarter turn swaps it).
        let (tw, th) = ycc::transformed_size(w, h, &pic.transforms).ok_or_else(|| failed("an impossible clap"))?;
        let (tw, th) = (u32::try_from(tw).map_err(|_| failed("too wide"))?, u32::try_from(th).map_err(|_| failed("too tall"))?);
        limits.check_bytes(tw, th, peak).map_err(|e| failed(&e.to_string()))?;
    }
    // `colour` as craft-heif read it: nclx, else the HEVC VUI, else H.273's "unspecified" 2s with
    // limited range (what a bitstream without VUI means).
    let colour = d.colour.nclx.map_or(Colour { primaries: 2, transfer: 2, matrix: 2, full_range: false }, |n| Colour {
        primaries: n.primaries,
        transfer: n.transfer,
        matrix: n.matrix,
        full_range: n.full_range,
    });
    let signal = ycc::Signal { matrix: colour.matrix, full_range: colour.full_range };
    let mut rgb = ycc::to_rgb16(&d.image, signal, d.alpha.is_some()).ok_or_else(|| failed("the decoded pictures don't cover the image"))?;
    if let Some(a) = &d.alpha {
        ycc::put_alpha(&a.plane, a.bit_depth, w, &mut rgb).ok_or_else(|| failed("the alpha image is incomplete"))?;
    }
    let mut px = ycc::Pixels { width: w, height: h, ch: if d.alpha.is_some() { 4 } else { 3 }, data: rgb };
    if !keep_orientation {
        px = ycc::apply(px, &pic.transforms).ok_or_else(|| failed("an impossible clap"))?;
    }
    let extra = Extra { icc: d.colour.icc, exif: pic.exif, xmp: pic.xmp };
    finish(px, d.image.bit_depth, colour, extra, limits, keep_orientation).map_err(Miss::Final)
}

/// H.273 code points, from wherever the decoder found them.
#[cfg(feature = "heif")]
#[derive(Debug, Clone, Copy)]
struct Colour {
    primaries: u16,
    transfer: u16,
    matrix: u16,
    full_range: bool,
}

/// The ICC profile and metadata that go with the pixels.
#[cfg(feature = "heif")]
struct Extra {
    icc: Option<Vec<u8>>,
    exif: Option<Vec<u8>>,
    xmp: Option<String>,
}

/// 16-bit RGB(A) turned into Photo's image, as before the house swap: 8-bit files stay 8-bit,
/// metadata uprighted, a specified colour description tagged, HDR opened as linear float (#6752).
#[cfg(feature = "heif")]
fn finish(px: ycc::Pixels, bit_depth: u8, c: Colour, extra: Extra, limits: &Limits, keep_orientation: bool) -> Result<Image, CodecError> {
    use crate::cicp::Cicp;
    use crate::image::{ChannelLayout, Metadata, SampleType};
    let layout = if px.ch == 4 { ChannelLayout::Rgba } else { ChannelLayout::Rgb };
    let width = u32::try_from(px.width).map_err(|_| CodecError::LimitExceeded("image too wide".into()))?;
    let height = u32::try_from(px.height).map_err(|_| CodecError::LimitExceeded("image too tall".into()))?;
    let raw = px.data;
    // The decoder returns full-scale 16-bit samples at any coded depth; an 8-bit file stays 8-bit.
    let (sample, data) = if bit_depth > 8 {
        (SampleType::U16, raw.iter().flat_map(|v| v.to_ne_bytes()).collect())
    } else {
        (SampleType::U8, raw.iter().map(|&v| ((u32::from(v) * 255 + 32767) / 65535) as u8).collect())
    };
    drop(raw);
    let mut img = Image::from_raw(width, height, layout, sample, data)?;
    img.icc = extra.icc;
    // Only a specified colour description tags the image, so a file that says nothing opens untagged.
    img.cicp = (c.primaries != 2 || c.transfer != 2).then_some(Cicp { primaries: c.primaries, transfer: c.transfer, matrix: c.matrix, full_range: c.full_range });
    img.meta = Metadata {
        exif: extra.exif.map(|e| if keep_orientation { e } else { crate::orientation::upright_exif(&e).into_owned() }),
        xmp: extra.xmp.map(|x| if keep_orientation { x } else { crate::orientation::upright_xmp(&x).into_owned() }),
        ..Default::default()
    };
    // A 10-bit HDR HEIC (BT.2100 HLG or PQ) opens as linear light in 32-bit float: no ICC curve
    // can describe those transfers, and an 8/16-bit document would clip the highlights.
    match img.cicp.filter(|c| c.is_hdr()) {
        Some(c) => {
            // `linearize` holds the 16-bit image, its float copy and the float output at once.
            let hdr_peak = (layout.channels() * (SampleType::U16.bytes() + 2 * SampleType::F32.bytes())) as u64;
            limits.check_bytes(width, height, hdr_peak)?;
            crate::cicp::linearize(img, c)
        }
        None => Ok(img),
    }
}

/// The decoder before the house swap, kept for the files rff-format-heif doesn't decode.
#[cfg(feature = "heif")]
fn decode_craft_heif(bytes: &[u8], limits: &Limits, keep_orientation: bool) -> Result<Image, CodecError> {
    use crate::image::{ChannelLayout, SampleType};

    // The container alone: the declared size is checked before any pixel is decoded.
    let info = craft_heif::probe(bytes).map_err(err)?;
    let layout = if info.has_alpha { ChannelLayout::Rgba } else { ChannelLayout::Rgb };
    let sample = if info.bit_depth > 8 { SampleType::U16 } else { SampleType::U8 };
    let (w, h) = if keep_orientation { (info.coded_width, info.coded_height) } else { (info.width, info.height) };
    // craft-heif hands back 16-bit samples at any depth, and that buffer is still live while the
    // output copy below is built, so the peak is both of them, not the output alone.
    let peak = (layout.channels() * (2 + sample.bytes())) as u64;
    limits.check_bytes(w, h, peak)?;
    // The delegated decoder allocates the full coded image before applying any clean-aperture
    // crop or orientation transform, so the coded dimensions must pass the limit policy even
    // when the displayed (transformed) size is small. Checking only the transformed size let a
    // tiny visible image hide a large coded allocation.
    if !keep_orientation && (info.coded_width, info.coded_height) != (w, h) {
        limits.check_bytes(info.coded_width, info.coded_height, peak)?;
    }
    // Photoshop on macOS opens HEIC through Apple's decoder, so match its chroma upsampling.
    // A grid's payload can declare a larger canvas than the `ispe` probed above. craft-heif holds
    // the canvas it really decodes to `max_pixels`, so `max_alloc` is passed down as pixels too.
    let max_pixels = limits.max_pixels.min(limits.max_alloc / peak);
    let options = craft_heif::Options { max_pixels, apply_transforms: !keep_orientation, chroma: craft_heif::Chroma::Apple };
    let mut decoded = craft_heif::decode(bytes, &options).map_err(err)?;
    let px = ycc::Pixels { width: decoded.width as usize, height: decoded.height as usize, ch: if decoded.has_alpha { 4 } else { 3 }, data: std::mem::take(&mut decoded.data) };
    // `colour` is always filled in (nclx, else the HEVC VUI, else H.273's "unspecified" 2s); only a
    // specified one tags the image, so a file that says nothing still opens untagged.
    let c = decoded.colour;
    let colour = Colour { primaries: c.primaries, transfer: c.transfer, matrix: c.matrix, full_range: c.full_range };
    finish(px, decoded.bit_depth, colour, Extra { icc: decoded.icc, exif: decoded.exif, xmp: decoded.xmp }, limits, keep_orientation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "heif"))]
    #[test]
    fn without_the_feature_heif_is_a_clear_unsupported_error() {
        let header = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";
        assert_eq!(crate::detect(header), Some(F), "still recognised");
        let r = crate::decode(header);
        assert!(matches!(&r, Err(CodecError::Unsupported { format: Format::Heif, reason }) if reason.contains("isn't included in this build")), "{r:?}");
        assert!(!crate::caps(F).read);
    }

    #[cfg(feature = "heif")]
    #[test]
    fn with_the_feature_heif_is_readable_and_errors_map() {
        assert!(crate::caps(F).read);
        let r = crate::decode(b"\0\0\0\x18ftypmsf1\0\0\0\0msf1hevc");
        assert!(matches!(&r, Err(CodecError::Unsupported { format: Format::Heif, reason }) if reason.contains("sequence")), "{r:?}");
        assert!(matches!(crate::decode_as(F, b""), Err(CodecError::Malformed { .. } | CodecError::Unsupported { .. })));
    }

    /// Found by the `decode_heif` fuzz target: a malformed box makes heic-rs 0.1.1 slice out of range
    /// (`boxes.rs:130`, "slice index starts at 24 but ends at 16"). It must be an error, not a crash.
    #[cfg(feature = "heif")]
    const HEIC_RS_BOX_PANIC: [u8; 72] = [
        0x00, 0x00, 0x00, 0x24, 0x66, 0x74, 0x79, 0x70, 0x68, 0x65, 0x69, 0x63, 0x00, 0x00, 0x00, 0x00, 0x6d, 0x69, 0x66, 0x31, 0x4d, 0x69, 0x50, 0x72, 0x6d,
        0x69, 0x61, 0x66, 0x4d, 0x69, 0x48, 0x42, 0x72, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6d, 0x65, 0x74, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x10, 0x75, 0x75, 0x69, 0x64, 0x00, 0x00, 0x00, 0x00, 0x03, 0x08, 0x08, 0x08, 0x00, 0x03, 0x01, 0x03, 0x70, 0x00, 0xa8, 0x00,
    ];

    /// A 10-bit HLG file opens as float: the conversion holds the 16-bit image, its float copy and
    /// the float output at once, ten bytes a sample.
    #[cfg(feature = "heif")]
    #[test]
    fn an_hdr_heic_is_checked_against_its_conversion_peak() {
        use craft_heif::testdata::{Prop, Spec, build};
        let grey = |_, _| [512u16, 512, 512];
        let mut spec = Spec::new(32, 32, &grey);
        spec.bit_depth = 10;
        spec.props = vec![Prop::Nclx(9, 18, 9, false)];
        let bytes = build(&spec);
        let peak = 32 * 32 * 3 * 10;
        let with = |max_alloc| crate::decode_with(&bytes, &crate::DecodeOptions { limits: Limits { max_alloc, ..Default::default() }, ..Default::default() });
        assert!(matches!(with(peak - 1), Err(CodecError::LimitExceeded(_))));
        assert_eq!(with(peak).unwrap().sample_type(), crate::image::SampleType::F32);
    }

    /// A grid whose payload declares a larger canvas (64 x 64) than its `ispe` (33 x 33): the
    /// byte budget applies to the canvas that is decoded, not the one the container declares.
    #[cfg(feature = "heif")]
    #[test]
    fn a_grid_canvas_larger_than_its_declared_size_is_held_to_max_alloc() {
        use craft_heif::testdata::{Spec, build};
        let grey = |_, _| [128u16, 128, 128];
        let mut bytes = build(&Spec::new(33, 33, &grey));
        // The grid item's payload: version, flags, rows - 1, columns - 1, output width and height.
        let at = bytes.windows(8).position(|w| w == [0, 0, 1, 1, 0, 33, 0, 33]).unwrap();
        bytes[at + 5] = 64;
        bytes[at + 7] = 64;
        let with = |max_alloc| crate::decode_with(&bytes, &crate::DecodeOptions { limits: Limits { max_alloc, ..Default::default() }, ..Default::default() });
        // Enough for the declared 33 x 33 (three bytes a sample at the peak), not for 64 x 64.
        // Refused by the decoder before it allocates the canvas, not by the size check on its output.
        match with(33 * 33 * 3 * 3) {
            Err(CodecError::LimitExceeded(m)) => assert!(m.contains("pixel limit"), "{m}"),
            r => panic!("{:?}", r.map(|i| i.dimensions())),
        }
    }

    #[cfg(feature = "heif")]
    #[test]
    fn a_heic_rs_panic_is_a_malformed_file_error() {
        assert_eq!(crate::detect(&HEIC_RS_BOX_PANIC), Some(Format::Heif));
        for opts in [crate::DecodeOptions::default(), crate::DecodeOptions { keep_orientation: true, ..Default::default() }] {
            let r = crate::decode_with(&HEIC_RS_BOX_PANIC, &opts);
            assert!(matches!(r, Err(CodecError::Malformed { format: Format::Heif, .. })), "{r:?}");
        }
    }

    /// A synthetic photo goes through the house decoder (rusty_h265) and comes out as craft-heif
    /// gives it: same size and layout, every sample within one level (the colour conversion is the
    /// same code; only the HEVC decoder changed).
    #[cfg(feature = "heif")]
    #[test]
    fn the_house_decoder_opens_a_photo_as_craft_heif_did() {
        use craft_heif::testdata::{Spec, build};
        let px = |x: u32, y: u32| [(x * 7 % 256) as u16, (y * 5 % 256) as u16, ((x + 2 * y) % 256) as u16];
        let bytes = build(&Spec::new(48, 32, &px));
        assert_eq!(heif_route(&bytes), HeifRoute::House);
        let Ok(house) = decode_house(&bytes, &Limits::default(), false) else { panic!("the house decoder refused the file") };
        let craft = decode_craft_heif(&bytes, &Limits::default(), false).unwrap();
        assert_eq!((house.dimensions(), house.layout(), house.sample_type()), (craft.dimensions(), craft.layout(), craft.sample_type()));
        let worst = house.data().iter().zip(craft.data()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 1, "worst difference {worst}");
        // The public path takes the house decoder too.
        assert_eq!(crate::decode_as(F, &bytes).unwrap().data(), house.data());
    }
}
