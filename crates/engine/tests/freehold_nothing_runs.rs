//! FH-21: nothing in a file runs on open, and nothing that runs is on until a person turns it on
//! (Freehold). What can run in Photo: Script Events (actions or command scripts bound to Open,
//! New, Save…), sandboxed WebAssembly filter plug-ins (loaded from the Additional Plug-ins Folder or
//! installed by hand), actions and droplets (only when a person plays one). Each test counts what
//! ran, off and then on, so a test that proves nothing fails.

use photocraft_engine::Session;
use photocraft_engine::automate_cmds::{document_opened, fire_event};
use serde_json::json;

const INVERT: &[u8] = include_bytes!("../../plugins/tests/fixtures/invert.wasm");

#[test]
fn script_events_are_off_until_a_person_binds_one() {
    let mut s = Session::new();
    let ev = &s.prefs().script_events;
    assert!(!ev.enabled && ev.bindings.is_empty(), "fresh settings run nothing on open");
    s.execute("file.new", json!({"width": 40, "height": 10})).unwrap();
    assert_eq!(fire_event(&mut s, "openDocument"), 0, "opening runs nothing by default");
    document_opened(&mut s);
    let size = s.active().unwrap().doc.size;
    assert_eq!((size.width, size.height), (40, 10));

    // A person binds an action to Open Document in the Script Events Manager: the same open runs it.
    s.execute("file.scripts.scriptEventsManager", json!({"add": {"event": "openDocument", "steps": [["image.imageRotation.90cw", {}]], "name": "Rotate"}}))
        .unwrap();
    assert_eq!(fire_event(&mut s, "openDocument"), 1, "the bound action runs once turned on");
    let size = s.active().unwrap().doc.size;
    assert_eq!((size.width, size.height), (10, 40), "and it did run");

    // Turned off again: nothing.
    s.execute("file.scripts.scriptEventsManager", json!({"enabled": false})).unwrap();
    assert_eq!(fire_event(&mut s, "openDocument"), 0);
}

#[test]
fn plug_ins_load_only_when_the_folder_is_turned_on() {
    let dir = std::env::temp_dir().join(format!("freehold-photo-plugins-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("invert.wasm"), INVERT).unwrap();
    let mut s = Session::new();
    assert!(!s.prefs().plug_ins.use_additional_plugins_folder, "fresh settings load no plug-in folder");
    let count = |s: &mut Session| s.execute("plugin.list", json!({})).unwrap()["plugins"].as_array().map_or(0, Vec::len);
    let before = count(&mut s);
    s.execute("prefs.set", json!({"path": "plugIns.additionalPluginsFolder", "value": dir.to_str().unwrap()})).unwrap();
    assert_eq!(count(&mut s), before, "naming the folder alone loads nothing");
    s.execute("prefs.set", json!({"path": "plugIns.useAdditionalPluginsFolder", "value": true})).unwrap();
    assert_eq!(count(&mut s), before + 1, "turned on, the folder's plug-in loads");
    let ids: Vec<String> = s.execute("plugin.list", json!({})).unwrap()["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str().map(str::to_string))
        .collect();
    for id in ids {
        photocraft_plugins::registry::remove(&id);
    }
}
