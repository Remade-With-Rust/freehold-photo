//! Freehold's own names (Tim, 2026-11-07 and 2026-11-08): Freehold Photo writes `.free-photo`,
//! `.free-photo-droplet` and `"format": "freehold-photo-presets"`, and still reads what PhotoCraft
//! wrote (`.pcraft`, `.pcdroplet` with `photocraftDroplet`, `photocraft-presets`). Each read-old test
//! fails when its rule in `tools/photocraft.toml` does nothing.

use photocraft_engine::Session;
use serde_json::{Value, json};

fn tmp(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("freehold-photo-names-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.to_string_lossy().into_owned()
}

/// A small document, imported from a PNG.
fn document() -> photocraft_doc::Document {
    let img = photocraft_codecs::Image::from_u8(8, 6, photocraft_codecs::ChannelLayout::Rgba, vec![120; 8 * 6 * 4]).unwrap();
    let png = photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).unwrap();
    photocraft_io::import("picture.png", &png).unwrap().document
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn the_bundle_is_written_as_free_photo() {
    assert_eq!(photocraft_format::EXTENSION, "free-photo");
    assert_eq!(photocraft_format::OLD_EXTENSION, "pcraft");
    let doc = document();
    let saved = photocraft_io::export(&doc, "picture.free-photo", &photocraft_io::ExportOptions::default()).unwrap().bytes;
    assert!(photocraft_format::is_pcraft(&saved), "a .free-photo export is the native bundle");
    for old in [concat!("Photo", "Craft").as_bytes(), b"photocraft", concat!(".pc", "raft").as_bytes()] {
        assert!(!contains(&saved, old), "the saved bundle names {}", String::from_utf8_lossy(old));
    }
    // Nothing writes PhotoCraft's extension any more.
    assert!(photocraft_io::export(&doc, "picture.pcraft", &photocraft_io::ExportOptions::default()).is_err());
}

#[test]
fn a_pcraft_file_still_opens_and_saves_again_as_free_photo() {
    let doc = document();
    let bundle = photocraft_format::save_to_bytes(&doc, &photocraft_format::SaveOptions::default()).unwrap();
    let opened = photocraft_io::import("old.pcraft", &bundle).unwrap().document;
    assert_eq!(opened.size, doc.size);
    let again = photocraft_io::export(&opened, "old.free-photo", &photocraft_io::ExportOptions::default()).unwrap().bytes;
    assert!(photocraft_format::is_pcraft(&again));
    assert_eq!(photocraft_io::import("old.free-photo", &again).unwrap().document.size, doc.size);
}

/// A damaged file named `.pcraft` reports the bundle's own error, as a damaged `.free-photo` does,
/// rather than being tried as a picture (io's read-old rule on the extension).
#[test]
fn a_damaged_pcraft_file_still_goes_to_the_bundle_reader() {
    for name in ["broken.free-photo", "broken.pcraft"] {
        match photocraft_io::import(name, b"not a bundle at all") {
            Err(photocraft_io::IoError::Pcraft(_)) => {}
            other => panic!("{name}: {:?}", other.map(|_| ())),
        }
    }
}

#[test]
fn droplets_are_written_with_the_new_names_and_old_ones_still_run() {
    let dir = tmp("droplet");
    let mut s = Session::new();
    let r = s.execute("file.automate.createDroplet", json!({"path": format!("{dir}/Rotate"), "steps": [["image.imageRotation.90cw", {}]], "format": "png", "output": format!("{dir}/out"), "shim": false})).unwrap();
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.ends_with("Rotate.free-photo-droplet"), "{path}");
    let text = std::fs::read_to_string(&path).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["freeholdPhotoDroplet"], 1);
    assert!(!text.to_lowercase().contains("photocraft"), "{text}");

    // A droplet PhotoCraft wrote.
    let old = format!("{dir}/Old.pcdroplet");
    let mut legacy = v.clone();
    legacy.as_object_mut().unwrap().remove("freeholdPhotoDroplet");
    legacy["photocraftDroplet"] = json!(1);
    std::fs::write(&old, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let input = format!("{dir}/in");
    std::fs::create_dir_all(&input).unwrap();
    let img = photocraft_codecs::Image::from_u8(4, 2, photocraft_codecs::ChannelLayout::Rgb, vec![50; 24]).unwrap();
    std::fs::write(format!("{input}/a.png"), photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).unwrap()).unwrap();
    let r = s.execute("file.automate.runDroplet", json!({"droplet": old, "input": [input]}));
    assert!(r.is_ok(), "PhotoCraft's droplet runs: {r:?}");
    assert!(std::path::Path::new(&format!("{dir}/out/a.png")).exists(), "it ran: {r:?}");
}

#[test]
fn presets_are_exported_with_the_new_format_and_old_files_import() {
    let mut s = Session::new();
    let out = s.execute("edit.presets.exportImportPresets", json!({"action": "export", "kinds": ["tools"]})).unwrap();
    let text = out.to_string();
    assert!(text.contains("freehold-photo-presets"), "{text}");
    assert!(!text.contains("photocraft-presets"), "{text}");
    let old = json!({"format": "photocraft-presets", "version": 1, "toolPresets": []});
    let r = s.execute("edit.presets.exportImportPresets", json!({"action": "import", "data": old}));
    assert!(r.is_ok(), "PhotoCraft's preset file imports: {r:?}");
}
