// ------------ Shader Library Tests ------------
// Reading game files once and parking their shaders as it goes, the notes, the mapped library.pack with its appends,
// compaction and cut tails, the recording's marks and counts, and driver cache units.
use std::sync::atomic::{AtomicBool, Ordering};
use super::*;

#[test]
fn a_cancelled_refresh_keeps_the_files_it_noted_so_the_next_one_resumes() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-cancel-{}", std::process::id()));
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    for name in ["level0", "level1", "level2", "level3"] {
        std::fs::write(data.join(name), [7u8; 40]).unwrap();
    }
    let cancel = AtomicBool::new(false);
    let mut library = Library::load(&dir, true);
    let stopped = library.refresh(&data, &cancel, |done, _| {
        if done == 2 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert_eq!(stopped.err().as_deref(), Some(CANCELLED));
    assert_eq!(library.index.files.len(), 3, "the files read before the stop are kept");
    library.save().unwrap();

    let mut resumed = Library::load(&dir, true);
    let report = resumed.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    assert_eq!((report.files, report.read), (4, 1), "only the file after the stop is read");

    let stop_now = AtomicBool::new(true);
    assert!(resumed.refresh(&data, &stop_now, |_, _| {}).is_err());
    assert_eq!(resumed.index.files.len(), 4, "a stop before any file keeps what was known");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_refresh_that_read_files_again_rewrites_only_the_notes_when_no_shader_changed() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-changed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("level0"), unity_without_shaders(40)).unwrap();
    let mut library = Library::load(&dir, true);
    let first = library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    assert!(first.index_changed && !first.blobs_changed);
    library.save().unwrap();
    assert!(dir.join(INDEX_FILE).exists() && !dir.join(LIBRARY_FILE).exists());

    std::fs::write(data.join("level0"), unity_without_shaders(41)).unwrap();
    let mut again = Library::load(&dir, true);
    let second = again.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    assert_eq!(second.read, 1);
    assert!(second.index_changed && !second.blobs_changed, "a re-read file with the same shaders");
    let third = again.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    assert!(!third.index_changed && !third.blobs_changed);

    again.blobs.insert([3; 20], Blob::Fresh(vec![1, 2, 3]));
    again.blobs_changed = true;
    again.index_changed = false;
    std::fs::remove_file(dir.join(INDEX_FILE)).unwrap();
    again.save().unwrap();
    assert!(dir.join(LIBRARY_FILE).exists() && dir.join(INDEX_FILE).exists(), "the notes record library.pack's length");
    assert!(!again.blobs_changed);
    let _ = std::fs::remove_dir_all(&dir);
}

fn unity_without_shaders(len: u32) -> Vec<u8> {
    let mut file = vec![0u8; len as usize];
    file[4..8].copy_from_slice(&len.to_be_bytes());
    file[8..12].copy_from_slice(&17u32.to_be_bytes());
    file
}

fn note(library: &mut Library, keys: &[Key]) {
    let groups = vec![keys.iter().map(|key| HexKey(*key)).collect()];
    let entry = FileEntry { size: 40, mtime: 7, state: FileState::Shaders, groups };
    let saved = library.index.library;
    library.index = FileIndex { files: [("level0".to_string(), entry)].into(), library: saved, ..fresh_index() };
    library.index_changed = true;
}

fn add(library: &mut Library, shaders: &[(Key, Vec<u8>)]) {
    for (key, bytes) in shaders {
        library.blobs.insert(*key, Blob::Fresh(bytes.clone()));
    }
    let keys: Vec<Key> = library.blobs.keys().copied().collect();
    note(library, &keys);
    library.blobs_changed = true;
}

fn drop_blob(library: &mut Library, key: &Key) {
    if let Some(Blob::Stored(span)) = library.blobs.remove(key) {
        library.spare.insert(*key, span);
    }
    let keys: Vec<Key> = library.blobs.keys().copied().collect();
    note(library, &keys);
    library.blobs_changed = true;
}

fn encoded(shaders: &[(Key, Vec<u8>)]) -> Vec<u8> {
    shaders.iter().flat_map(|(key, bytes)| pack::encode(&Record::Blob { key: *key, bytes })).collect()
}

#[test]
fn saved_shaders_are_read_back_from_the_mapped_pack_and_only_a_changed_set_writes_it() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-spans-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let shaders: Vec<(Key, Vec<u8>)> = (1u8..=3).map(|b| ([b; 20], vec![b; 40 * b as usize])).collect();
    let mut library = Library::load(&dir, true);
    add(&mut library, &shaders);
    library.save().unwrap();
    assert!(library.blobs.values().all(|blob| matches!(blob, Blob::Stored(_))), "nothing stays in memory");
    for (key, bytes) in &shaders {
        assert_eq!(library.blob(key), Some(&bytes[..]));
    }
    let whole = [pack::header(), encoded(&shaders)].concat();
    assert_eq!(std::fs::read(dir.join(LIBRARY_FILE)).unwrap(), whole);
    assert_eq!(library.index.library, Some(whole.len() as u64));

    let mut again = Library::load(&dir, true);
    assert_eq!(again.blobs, library.blobs, "loaded as the same spans");
    assert_eq!(again.blob(&shaders[2].0), Some(&shaders[2].1[..]));
    let stamp = std::fs::metadata(dir.join(LIBRARY_FILE)).unwrap().modified().unwrap();
    again.index_changed = true;
    again.save().unwrap();
    assert_eq!(std::fs::metadata(dir.join(LIBRARY_FILE)).unwrap().modified().unwrap(), stamp, "only the notes");
    drop_blob(&mut again, &shaders[0].0);
    add(&mut again, &[([9; 20], b"new".to_vec())]);
    again.save().unwrap();
    assert_eq!((again.blob(&shaders[1].0), again.blob(&[9; 20])), (Some(&shaders[1].1[..]), Some(&b"new"[..])));
    let appended = [whole, encoded(&[([9; 20], b"new".to_vec())])].concat();
    assert_eq!(std::fs::read(dir.join(LIBRARY_FILE)).unwrap(), appended, "the new shader is added at the end");
    assert_eq!(again.index.library, Some(appended.len() as u64));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "library.pack and files.json, no temp file");

    let reloaded = Library::load(&dir, true);
    assert_eq!(reloaded.blobs.len(), 3, "the shaders the notes name");
    assert_eq!(reloaded.blob(&shaders[0].0), Some(&shaders[0].1[..]), "a dropped shader is still read until compacted");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_library_a_third_dead_is_written_again_with_only_its_live_shaders() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-compact-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let shaders: Vec<(Key, Vec<u8>)> = (1u8..=3).map(|b| ([b; 20], vec![b; 40])).collect();
    let mut library = Library::load(&dir, true);
    add(&mut library, &shaders);
    library.save().unwrap();
    drop_blob(&mut library, &shaders[0].0);
    library.save().unwrap();
    let whole = [pack::header(), encoded(&shaders)].concat();
    assert_eq!(std::fs::read(dir.join(LIBRARY_FILE)).unwrap(), whole, "a third dead, nothing new: left alone");
    drop_blob(&mut library, &shaders[1].0);
    library.save().unwrap();
    assert_eq!(std::fs::read(dir.join(LIBRARY_FILE)).unwrap(), [pack::header(), encoded(&shaders[2..])].concat());
    assert!(library.spare.is_empty() && library.blob(&shaders[0].0).is_none());
    assert_eq!(library.blob(&shaders[2].0), Some(&shaders[2].1[..]));
    let again = Library::load(&dir, true);
    assert_eq!((again.blobs.len(), again.spare.len()), (1, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dead_space_compacts_past_a_third_of_the_file_it_would_make() {
    let head = pack::HEADER_LEN;
    assert!(!compacts(head, 0, 0), "an empty library");
    assert!(!compacts(head + 300, 200, 0), "exactly a third dead");
    assert!(compacts(head + 300, 199, 0));
    assert!(!compacts(head + 300, 199, 100), "new shaders make the dead share smaller");
    assert!(compacts(head + 1000, 0, 0), "nothing live");
}

#[test]
fn an_interrupted_append_leaves_a_readable_library_that_the_next_save_writes_whole() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-torn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let shaders: Vec<(Key, Vec<u8>)> = [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
        .into_iter()
        .map(|bytes| (key_of(&bytes), bytes))
        .collect();
    let mut library = Library::load(&dir, true);
    add(&mut library, &shaders[..2]);
    library.save().unwrap();
    drop(library);
    let path = dir.join(LIBRARY_FILE);
    let whole = std::fs::read(&path).unwrap();
    let cut = encoded(&shaders[2..]);
    std::fs::write(&path, [&whole[..], &cut[..cut.len() - 2]].concat()).unwrap();

    let mut torn = Library::load(&dir, true);
    assert_eq!((torn.blob(&shaders[0].0), torn.blob(&shaders[1].0)), (Some(&b"one"[..]), Some(&b"two"[..])));
    assert_eq!(torn.blob(&shaders[2].0), None);
    add(&mut torn, &shaders[2..]);
    torn.save().unwrap();
    let mut sorted = shaders.clone();
    sorted.sort();
    assert_eq!(std::fs::read(&path).unwrap(), [pack::header(), encoded(&sorted)].concat(), "the cut tail is gone");
    drop(torn);

    let committed = std::fs::read(&path).unwrap();
    let zeroed = pack::encode(&Record::Blob { key: key_of(b"four"), bytes: &[0; 4] });
    let landed = encoded(&[(key_of(b"five"), b"five".to_vec())]);
    std::fs::write(&path, [&committed[..], &zeroed[..], &landed[..]].concat()).unwrap();
    let after_power_cut = Library::load(&dir, true);
    assert_eq!(after_power_cut.blob(&key_of(b"four")), None, "past the noted length, a shader must match its key");
    assert_eq!(after_power_cut.blob(&key_of(b"five")), Some(&b"five"[..]));
    assert_eq!(after_power_cut.blob(&shaders[2].0), Some(&b"three"[..]));
    let unnoted = stored_blobs(&[&committed[..], &zeroed[..]].concat(), None);
    assert!(unnoted.contains_key(&key_of(b"four")), "notes from before the length was kept trust the whole file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_library_pack_cut_short_keeps_the_shaders_before_the_cut() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-cut-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let shaders: Vec<(Key, Vec<u8>)> = (1u8..=3).map(|b| ([b; 20], vec![b; 40])).collect();
    let mut library = Library::load(&dir, true);
    for (key, bytes) in &shaders {
        library.blobs.insert(*key, Blob::Fresh(bytes.clone()));
    }
    library.blobs_changed = true;
    library.save().unwrap();
    drop(library);
    let path = dir.join(LIBRARY_FILE);
    let whole = std::fs::read(&path).unwrap();
    std::fs::write(&path, &whole[..whole.len() - 10]).unwrap();
    let cut = Library::load(&dir, true);
    assert_eq!(cut.blob(&shaders[0].0), Some(&shaders[0].1[..]));
    assert_eq!(cut.blob(&shaders[1].0), Some(&shaders[1].1[..]));
    assert_eq!(cut.blob(&shaders[2].0), None, "only the shader that was cut is read from the game's files again");
    drop(cut);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_streamed_write_leaves_the_old_file_and_no_temp_behind() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-failed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("warm.pack");
    write_streamed(&path, |out| out.write_all(b"old")).unwrap();
    let failed = write_streamed(&path, |out| {
        out.write_all(b"half of the new")?;
        Err(std::io::Error::other("the disk is full"))
    });
    assert_eq!(failed.unwrap_err().to_string(), "the disk is full");
    assert_eq!(std::fs::read(&path).unwrap(), b"old");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_write_waits_out_a_short_lock_on_the_file_it_replaces() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = std::env::temp_dir().join(format!("peebify-shader-locked-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("state.json");
    write_atomic(&path, b"one").unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(held);
    });
    write_atomic(&path, b"two").unwrap();
    release.join().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"two");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temp file is left");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_atomic_write_leaves_the_file_and_no_temp_behind() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-write-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("state.json");
    write_atomic(&path, b"one").unwrap();
    write_atomic(&path, b"two").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"two");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    assert_ne!(writer_tmp(&path), path.with_extension("json.tmp"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_session_mark_starts_or_extends_the_recording_and_alone_is_not_a_recording() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-mark-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(Library::mark_session(&dir, "1.0", 0).unwrap());
    let mark = pack::session_record("1.0", 0);
    assert_eq!(std::fs::read(dir.join(RECORDING_FILE)).unwrap(), [pack::header(), mark.clone()].concat());
    assert!(!Library::has_recorded_shaders(&dir, true), "a header and a mark hold no shader");

    let mut file = std::fs::read(dir.join(RECORDING_FILE)).unwrap();
    file.extend(pack::encode(&Record::Blob { key: [4; 20], bytes: b"DXBC" }));
    let whole = file.len();
    file.extend(&pack::encode(&Record::Blob { key: [5; 20], bytes: b"cut" })[..7]);
    std::fs::write(dir.join(RECORDING_FILE), &file).unwrap();
    assert!(Library::has_recorded_shaders(&dir, true));
    assert!(Library::mark_session(&dir, "", pack::SESSION_LAYERS).unwrap());
    let after = std::fs::read(dir.join(RECORDING_FILE)).unwrap();
    assert_eq!(after, [&file[..whole], &pack::session_record("", pack::SESSION_LAYERS)].concat(), "the cut tail goes");
    let counted = pack_counted(&dir.join(RECORDING_FILE));
    assert_eq!((counted.shaders, counted.good), (1, after.len() as u64));

    std::fs::write(dir.join(RECORDING_FILE), b"someone's work").unwrap();
    assert!(!Library::mark_session(&dir, "1.0", 0).unwrap(), "the recorder sets an unreadable file aside itself");
    assert_eq!(std::fs::read(dir.join(RECORDING_FILE)).unwrap(), b"someone's work");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_recorded_and_shared_pipelines_are_counted_apart_from_their_shaders() {
    use peebify_helpers::shaders::d3d12::{state, ComputePso, StateObject, Subobject};
    let dir = std::env::temp_dir().join(format!("peebify-shader-pipelines-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pso = |cs: u8| Record::Compute12(ComputePso { root_signature: [9; 20], shader: [cs; 20], node_mask: 0, flags: 0 });
    let mut recording = pack::header();
    recording.extend(pack::encode(&Record::Blob { key: [1; 20], bytes: b"DXBC" }));
    recording.extend(pack::encode(&pso(1)));
    recording.extend(pack::encode(&pso(2)));
    std::fs::write(dir.join(RECORDING_FILE), &recording).unwrap();
    assert_eq!(Library::pack_pipelines(&dir), 2);
    std::fs::write(dir.join(SHARED_FILE), [pack::header(), pack::encode(&pso(3))].concat()).unwrap();
    assert_eq!((Library::pack_pipelines(&dir), Library::pack_shaders(&dir, RECORDING_FILE)), (3, 1));
    assert_eq!((Library::shared_pipelines(&dir), Library::ray_tracing_objects(&dir, true)), (1, 0));

    let object = Record::State12(Box::new(StateObject {
        kind: state::RAYTRACING_PIPELINE,
        grows: None,
        subobjects: vec![Subobject::Library { dxil: [5; 20], exports: Vec::new() }],
    }));
    let layout = Record::Layout11(Box::new(Layout11 { vs: [1; 20], input: Vec::new() }));
    let shared = [pack::header(), pack::encode(&pso(3)), pack::encode(&object), pack::encode(&layout)].concat();
    std::fs::write(dir.join(SHARED_FILE), shared).unwrap();
    assert_eq!(Library::shared_pipelines(&dir), 2, "a state object is a pipeline, a vertex layout isn't");
    assert_eq!((Library::ray_tracing_objects(&dir, true), Library::ray_tracing_objects(&dir, false)), (1, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shared_shaders_count_and_load_only_while_downloading_is_on() {
    use peebify_helpers::shaders::d3d12::ComputePso;
    use super::super::plan::PlanBudget;
    let dir = std::env::temp_dir().join(format!("peebify-shader-shared-off-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pso = |cs: u8| Record::Compute12(ComputePso { root_signature: [9; 20], shader: [cs; 20], node_mask: 0, flags: 0 });
    let blob = |key: u8, bytes: &[u8]| pack::encode(&Record::Blob { key: [key; 20], bytes });
    let shared = [pack::header(), blob(9, b"root"), blob(2, b"shared"), pack::encode(&pso(2))].concat();
    std::fs::write(dir.join(SHARED_FILE), shared).unwrap();
    assert!(!Library::has_recorded_shaders(&dir, false), "only shared shaders, while downloading is off");
    assert!(Library::has_recorded_shaders(&dir, true));

    let own = [pack::header(), blob(9, b"root"), blob(1, b"own"), pack::encode(&pso(1)), pack::encode(&pso(2))];
    std::fs::write(dir.join(RECORDING_FILE), own.concat()).unwrap();
    let mut off = Library::load(&dir, false);
    off.refresh_recorded();
    assert_eq!((off.pipelines().len(), off.own_pipelines()), (2, 2));
    assert_eq!(off.blob(&[2; 20]), None, "a shader only shared.pack holds");
    assert!(off.groups().iter().flatten().all(|key| *key != [2; 20]), "so no D3D11 plan has it");
    let plan = off.plan_d3d12(None, true, &mut PlanBudget::new(&AtomicBool::new(false))).unwrap();
    assert_eq!(plan.items, vec![pso(1)], "a pipeline missing its shared shader is left out");

    drop(off);
    std::fs::write(dir.join(RECORDING_FILE), own[..4].concat()).unwrap();
    let mut on = Library::load(&dir, true);
    on.refresh_recorded();
    assert_eq!((on.pipelines().len(), on.own_pipelines()), (2, 1), "the recording's pipelines come first");
    assert_eq!(on.blob(&[2; 20]), Some(&b"shared"[..]));
    let plan = on.plan_d3d12(None, true, &mut PlanBudget::new(&AtomicBool::new(false))).unwrap();
    assert_eq!(plan.items, vec![pso(1), pso(2)]);
    drop(on);

    let alone = [pack::header(), blob(9, b"root"), blob(1, b"own"), blob(7, b"alone"), pack::encode(&pso(1))];
    std::fs::write(dir.join(RECORDING_FILE), alone.concat()).unwrap();
    let mut mixed = Library::load(&dir, false);
    mixed.refresh_recorded();
    let d3d11: Vec<Key> = mixed.recorded_groups().into_iter().flatten().collect();
    assert_eq!(d3d11, vec![[7; 20]], "shaders recorded only inside D3D12 pipelines stay out of D3D11 plans");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn units_follow_the_vendor_then_the_record() {
    use super::super::gpu::{caps, Vendor};
    use peebify_helpers::shaders::d3d12::{stage_unit, sub, ComputePso};
    let (vs, ps, cs, root) = ([1u8; 20], [2u8; 20], [3u8; 20], [9u8; 20]);
    let nvidia = caps(Vendor::Nvidia);
    assert_eq!(item_units(&Record::Pixel { vs, ps }, nvidia), Some(vec![vs, ps]), "a D3D11 unit per shader");
    assert_eq!(item_units(&Record::Pixel { vs: NONE, ps }, nvidia), Some(vec![ps]), "a pass-through vs is free");
    assert_eq!(item_units(&Record::Vertex { vs }, nvidia), Some(vec![vs]));
    assert_eq!(item_units(&Record::Compute { cs }, nvidia), Some(vec![cs]));
    let compute12 = Record::Compute12(ComputePso { root_signature: root, shader: cs, node_mask: 0, flags: 0 });
    assert_eq!(item_units(&compute12, nvidia), Some(vec![stage_unit(sub::CS as u8, &cs, &root)]));
    assert_eq!(item_units(&Record::Pixel { vs, ps }, caps(Vendor::Amd)), None, "AMD keeps whole-item identity for now");
    assert_eq!(item_units(&compute12, caps(Vendor::Intel)), None, "Intel's stages recompile for state: whole items");
    let intel = caps(Vendor::Intel);
    assert_eq!(item_units(&Record::Pixel { vs, ps }, intel), Some(vec![vs, ps]), "Intel caches each D3D11 shader");
    assert_eq!(item_units(&Record::Compute { cs }, intel), Some(vec![cs]));
    assert_eq!(item_units(&compute12, caps(Vendor::Other)), None);
    assert_eq!(item_units(&Record::Blob { key: vs, bytes: b"x" }, nvidia), None);
}

#[test]
fn a_saved_file_index_reads_its_keys_once_and_writes_back_the_same_json() {
    let (a, b) = (hex::encode([1u8; 20]), hex::encode([0xabu8; 20]));
    let text = format!(
        r#"{{"version":1,"reader":1,"files":{{"a/level0":{{"size":40,"mtime":7,"state":"shaders","groups":[["{a}","{b}"],["{a}"]]}},"b/level1":{{"size":3,"mtime":1,"state":"unreadable"}}}}}}"#
    );
    let index: FileIndex = serde_json::from_str(&text).unwrap();
    assert_eq!(
        index.files["a/level0"].groups,
        vec![vec![HexKey([1; 20]), HexKey([0xab; 20])], vec![HexKey([1; 20])]]
    );
    assert_eq!(serde_json::to_string(&index).unwrap(), text);
    let older: FileIndex = serde_json::from_str(&text.replace(r#""reader":1,"#, "")).unwrap();
    assert_eq!(older.reader, 1, "notes saved before the reader had a version are the first reader's");
    assert_eq!(index.library, None, "notes from before library.pack's length was kept");
    let measured = r#"{"version":1,"reader":1,"files":{},"library":96}"#;
    assert_eq!(serde_json::to_string(&serde_json::from_str::<FileIndex>(measured).unwrap()).unwrap(), measured);
}

#[test]
fn a_plan_made_again_keeps_the_file_notes_and_reads_which_files_held_shaders() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-kept-notes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut library = Library::load(&dir, true);
    library.blobs.insert([1; 20], Blob::Fresh(b"one".to_vec()));
    let entry = |state, groups| FileEntry { size: 40, mtime: 7, state, groups };
    let shaders = entry(FileState::Shaders, vec![vec![HexKey([1; 20])]]);
    let files = [("a/level0".to_string(), shaders), ("b/x".to_string(), entry(FileState::Empty, vec![]))];
    library.index = FileIndex { files: files.into(), ..fresh_index() };
    (library.blobs_changed, library.index_changed) = (true, true);
    library.save().unwrap();

    let kept = Library::load_for_plan(&dir, true, true);
    assert_eq!(kept.groups(), vec![vec![[1; 20]]]);
    assert_eq!(kept.blob(&[1; 20]), Some(&b"one"[..]));
    assert_eq!(kept.shader_files(), vec![("a/level0".to_string(), "40:7".to_string())]);
    assert!(Library::load_for_plan(&dir, false, true).groups().is_empty(), "without a file reader only its packs");

    let mut older = serde_json::from_slice::<FileIndex>(&std::fs::read(dir.join(INDEX_FILE)).unwrap()).unwrap();
    older.reader = unity::READER_VERSION + 1;
    std::fs::write(dir.join(INDEX_FILE), serde_json::to_vec(&older).unwrap()).unwrap();
    assert!(Library::load(&dir, true).index.files.is_empty(), "notes of another reader are read again");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_notes_match_only_while_every_file_a_read_looks_at_is_as_it_was() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-noted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.join("Game_Data");
    std::fs::create_dir_all(data.join("aa")).unwrap();
    std::fs::write(data.join("aa").join("one.bundle"), odd_bundle()).unwrap();
    std::fs::write(data.join("level0"), unity_without_shaders(40)).unwrap();
    std::fs::write(data.join("notes.txt"), b"skipped").unwrap();
    assert!(!Library::index_matches(&dir, &data), "nothing noted yet");
    let mut library = Library::load(&dir, true);
    library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    library.save().unwrap();
    assert!(Library::index_matches(&dir, &data));
    std::fs::write(data.join("notes.txt"), b"a file no read looks at").unwrap();
    assert!(Library::index_matches(&dir, &data));
    std::fs::write(data.join("aa").join("one.bundle"), [&odd_bundle()[..], &[0xee]].concat()).unwrap();
    assert!(!Library::index_matches(&dir, &data), "a bundle-only patch");
    let mut again = Library::load(&dir, true);
    again.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    again.save().unwrap();
    std::fs::write(data.join("aa").join("two.bundle"), odd_bundle()).unwrap();
    assert!(!Library::index_matches(&dir, &data), "a file added");
    std::fs::remove_file(data.join("aa").join("two.bundle")).unwrap();
    std::fs::remove_file(data.join("level0")).unwrap();
    assert!(Library::index_matches(&dir, &data), "a file that held no shaders went");
    std::fs::remove_file(data.join("aa").join("one.bundle")).unwrap();
    assert!(!Library::index_matches(&dir, &data), "a file removed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn files_in_neither_unity_format_change_neither_the_notes_nor_whether_they_match() {
    use super::super::unity::tests::shader_file;
    let (dir, data) = data_folder("not-unity");
    let cache = data.join("webCaches").join("Cache_Data");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("data_0"), [7u8; 40]).unwrap();
    std::fs::write(data.join("level0"), shader_file(1)).unwrap();
    let go = AtomicBool::new(false);
    let mut library = Library::load(&dir, true);
    library.refresh(&data, &go, |_, _| {}).unwrap();
    library.save().unwrap();
    assert_eq!(library.index.files["level0"].state, FileState::Shaders);
    let noted = std::fs::metadata(dir.join(INDEX_FILE)).unwrap().modified().unwrap();

    std::fs::write(cache.join("data_0"), [7u8; 90]).unwrap();
    std::fs::write(cache.join("f_000001"), [8u8; 30]).unwrap();
    assert!(Library::index_matches(&dir, &data), "a cache the game wrote while it ran");
    let mut again = Library::load(&dir, true);
    let report = again.refresh(&data, &go, |_, _| {}).unwrap();
    again.save().unwrap();
    assert_eq!((report.read, report.index_changed), (2, false));
    assert_eq!(std::fs::metadata(dir.join(INDEX_FILE)).unwrap().modified().unwrap(), noted, "files.json is left alone");

    std::fs::write(cache.join("f_000001"), odd_bundle()).unwrap();
    assert!(!Library::index_matches(&dir, &data), "a cache file that became a bundle");
    let report = again.refresh(&data, &go, |_, _| {}).unwrap();
    assert!(report.index_changed && again.index.files["webCaches/Cache_Data/f_000001"].state == FileState::Unreadable);
    again.save().unwrap();
    std::fs::write(data.join("new.bundle"), odd_bundle()).unwrap();
    assert!(!Library::index_matches(&dir, &data), "a new UnityFS file");
    std::fs::remove_file(data.join("new.bundle")).unwrap();
    assert!(Library::index_matches(&dir, &data));
    std::fs::write(data.join("level0"), shader_file(2)).unwrap();
    assert!(!Library::index_matches(&dir, &data), "a changed file that held shaders");
    let _ = std::fs::remove_dir_all(&dir);
}

fn shader_game(tag: &str) -> (PathBuf, PathBuf) {
    let (dir, data) = data_folder(tag);
    for seed in 1..=4u8 {
        std::fs::write(data.join(format!("level{seed}")), super::super::unity::tests::shader_file(seed)).unwrap();
    }
    (dir, data)
}

fn stopped_after_two_parks(tag: &str) -> (PathBuf, PathBuf) {
    let (dir, data) = shader_game(tag);
    let cancel = AtomicBool::new(false);
    let mut library = Library::load(&dir, true);
    library.park_at = 1;
    let stopped = library.refresh(&data, &cancel, |done, _| {
        if done == 2 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert_eq!(stopped.err().as_deref(), Some(CANCELLED));
    (dir, data)
}

#[test]
fn a_read_parks_new_shaders_in_library_pack_as_it_goes_and_ends_as_an_unparked_read_would() {
    let (dir, data) = shader_game("parked");
    let (plain_dir, _) = data_folder("parked-plain");
    let go = AtomicBool::new(false);
    let mut plain = Library::load(&plain_dir, true);
    let whole = plain.refresh(&data, &go, |_, _| {}).unwrap();
    let mut parked = Library::load(&dir, true);
    parked.park_at = 1;
    let report = parked.refresh(&data, &go, |_, _| {}).unwrap();
    let pack = std::fs::metadata(dir.join(LIBRARY_FILE)).unwrap().len();
    assert!(pack > pack::HEADER_LEN as u64, "written before the read ended");
    assert!(parked.blobs.values().all(|blob| matches!(blob, Blob::Stored(_))), "nothing new stays in memory");
    let counts =
        |r: &ScanReport| (r.files, r.read, r.containers, r.with_shaders, r.objects, r.blobs_changed, r.index_changed);
    assert_eq!(counts(&report), counts(&whole));
    assert_eq!((report.containers, parked.groups()), (4, plain.groups()));
    let sorted = |library: &Library| -> BTreeMap<Key, Vec<u8>> {
        library.blobs.keys().map(|key| (*key, library.blob(key).unwrap_or_default().to_vec())).collect()
    };
    assert_eq!(sorted(&parked), sorted(&plain));
    parked.save().unwrap();
    assert_eq!(std::fs::metadata(dir.join(LIBRARY_FILE)).unwrap().len(), pack, "the save appends nothing");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&plain_dir);
}

#[test]
fn a_read_that_ends_without_saving_keeps_the_files_noted_up_to_its_last_whole_park() {
    let go = AtomicBool::new(false);
    let (dir, data) = stopped_after_two_parks("park-exit");
    let mut resumed = Library::load(&dir, true);
    assert_eq!(resumed.refresh(&data, &go, |_, _| {}).unwrap().read, 2, "only the files after the last park");
    drop(resumed);
    let _ = std::fs::remove_dir_all(&dir);

    let (dir, data) = stopped_after_two_parks("park-torn");
    let path = dir.join(LIBRARY_FILE);
    let parked = std::fs::read(&path).unwrap();
    std::fs::write(&path, &parked[..parked.len() - 10]).unwrap();
    let mut torn = Library::load(&dir, true);
    assert_eq!(torn.refresh(&data, &go, |_, _| {}).unwrap().read, 3, "the file whose shaders were cut is read again");
    drop(torn);
    let _ = std::fs::remove_dir_all(&dir);
}

fn data_folder(tag: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("peebify-shader-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    (dir, data)
}

fn odd_bundle() -> Vec<u8> {
    [&b"UnityFS\0"[..], &[0xee; 60]].concat()
}

#[test]
fn a_locked_file_is_named_and_read_again_while_one_peebify_cant_parse_stays_noted() {
    use std::os::windows::fs::OpenOptionsExt;
    let (dir, data) = data_folder("locked-file");
    std::fs::write(data.join("level0"), [7u8; 40]).unwrap();
    std::fs::write(data.join("level1"), [7u8; 40]).unwrap();
    std::fs::write(data.join("odd.bundle"), odd_bundle()).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(data.join("level1")).unwrap();
    let go = AtomicBool::new(false);
    let mut library = Library::load(&dir, true);
    let report = library.refresh(&data, &go, |_, _| {}).unwrap();
    assert_eq!((report.files, report.read, report.unreadable, report.skipped, report.failed), (3, 3, 2, 2, 1));
    let named: Vec<&str> = report.unreadable_files.iter().map(|(rel, _)| rel.as_str()).collect();
    assert_eq!(named, ["level1", "odd.bundle"]);
    assert!(report.unreadable_files.iter().all(|(_, why)| !why.is_empty()));
    assert!(!library.index.files.contains_key("level1"), "a file that couldn't be read isn't noted");
    assert_eq!(library.index.files["odd.bundle"].state, FileState::Unreadable);
    assert!(library.index.files.contains_key("level0"), "the other files are still read");
    drop(held);
    let again = library.refresh(&data, &go, |_, _| {}).unwrap();
    assert_eq!((again.read, again.unreadable, again.skipped), (1, 1, 0), "only the locked file is read again");
    assert!(again.unreadable_files.is_empty() && library.index.files.contains_key("level1"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_that_cant_be_looked_at_or_read_keeps_its_old_note_and_shaders() {
    use std::os::windows::fs::OpenOptionsExt;
    let (dir, data) = data_folder("kept-note");
    std::fs::write(data.join("level0"), [7u8; 41]).unwrap();
    let go = AtomicBool::new(false);
    let mut library = Library::load(&dir, true);
    library.blobs.insert([1; 20], Blob::Fresh(b"one".to_vec()));
    let noted = FileEntry { size: 40, mtime: 7, state: FileState::Shaders, groups: vec![vec![HexKey([1; 20])]] };
    library.index.files.insert("level0".into(), noted.clone());
    let (mut fresh, mut report) = (Fresh::default(), ScanReport::default());
    let lost = || Err(std::io::Error::other("the drive went away"));
    let path = data.join("level0");
    let kept = library.note_file("level0", lost(), &path, &go, &mut fresh, &mut report);
    assert!(matches!(kept, Noted::Entry(entry) if entry == noted));
    assert!(matches!(library.note_file("new", lost(), &path, &go, &mut fresh, &mut report), Noted::Unnoted));
    assert_eq!((report.unreadable, report.read), (2, 0));
    assert_eq!(report.unreadable_files[0], ("level0".to_string(), "the drive went away".to_string()));

    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    let report = library.refresh(&data, &go, |_, _| {}).unwrap();
    drop(held);
    assert_eq!((report.read, report.unreadable), (1, 1), "a changed file that is locked");
    assert!(library.index.files["level0"] == noted, "keeps its old note");
    assert_eq!(library.blob(&[1; 20]), Some(&b"one"[..]), "and its shaders");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_folder_that_cant_be_listed_keeps_its_files_and_their_shaders_and_a_lost_data_folder_changes_nothing() {
    let (dir, data) = data_folder("unlisted");
    let locked = data.join("aa");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(locked.join("one"), [7u8; 40]).unwrap();
    std::fs::write(data.join("level0"), [7u8; 40]).unwrap();
    let go = AtomicBool::new(false);
    let mut library = Library::load(&dir, true);
    library.blobs.insert([1; 20], Blob::Fresh(b"one".to_vec()));
    let entry = |groups| FileEntry { size: 1, mtime: 1, state: FileState::Shaders, groups };
    library.index.files.insert("aa/one".into(), entry(vec![vec![HexKey([1; 20])]]));
    library.index.files.insert("aab/gone".into(), entry(Vec::new()));

    let icacls = |args: &[&str]| std::process::Command::new("icacls").arg(&locked).args(args).output();
    assert!(icacls(&["/deny", "*S-1-1-0:(RD)"]).is_ok_and(|out| out.status.success()));
    let report = library.refresh(&data, &go, |_, _| {});
    let _ = icacls(&["/remove:d", "*S-1-1-0"]);
    let report = report.unwrap();
    assert!(matches!(report.unreadable_folders.as_slice(), [(rel, why)] if rel == "aa" && !why.is_empty()));
    assert_eq!(library.index.files.keys().collect::<Vec<_>>(), ["aa/one", "level0"], "aab isn't under aa");
    assert_eq!(library.blob(&[1; 20]), Some(&b"one"[..]));
    assert_eq!((report.files, report.unreadable), (1, 0));

    let before = library.index.files.len();
    let lost = library.refresh(&dir.join("gone"), &go, |_, _| {});
    assert!(lost.is_err_and(|e| e.starts_with("the game's data folder couldn't be read")));
    assert_eq!((library.index.files.len(), library.blob(&[1; 20]).is_some()), (before, true));
    assert!(under_any("aa/x/y", &["aa/x".into()]) && !under_any("aa/xy", &["aa/x".into()]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn many_unreadable_files_are_all_counted_and_the_first_twenty_named() {
    let (dir, data) = data_folder("many-unreadable");
    for i in 0..25 {
        std::fs::write(data.join(format!("odd{i:02}.bundle")), odd_bundle()).unwrap();
    }
    let mut library = Library::load(&dir, true);
    let report = library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    assert_eq!((report.unreadable, report.skipped, report.unreadable_files.len()), (25, 25, NAMED_SKIPS));
    assert_eq!(report.unreadable_files[0].0, "odd00.bundle");
    let _ = std::fs::remove_dir_all(&dir);
}
