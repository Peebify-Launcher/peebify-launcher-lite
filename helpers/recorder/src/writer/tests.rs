// ------------ Recording Writer Tests ------------
// The keys a shader, root signature or pipeline is saved under, the recording's limit and stop, what counts as
// saved, and threads and full queues that never lose or repeat an entry.

use super::*;
use peebify_helpers::shaders::d3d12::{self, ComputePso, GraphicsPso, InputElement};

static EARLY: AtomicU32 = AtomicU32::new(0);

fn shader(seed: u8) -> Vec<u8> {
    let mut bytes = vec![seed; 3000];
    bytes[..4].copy_from_slice(b"DXBC");
    bytes
}

fn container(code: &[u8]) -> Vec<u8> {
    let size = 36 + 8 + code.len();
    let mut bytes = b"DXBC".to_vec();
    bytes.extend((1..=16).collect::<Vec<u8>>());
    for word in [1u32, size as u32, 1, 36] {
        bytes.extend(word.to_le_bytes());
    }
    bytes.extend(b"SHEX");
    bytes.extend((code.len() as u32).to_le_bytes());
    bytes.extend(code);
    bytes
}

#[test]
fn a_shader_with_data_after_its_container_gets_the_key_of_the_container_alone() {
    let whole = container(&[7u8; 64]);
    let mut padded = whole.clone();
    padded.extend([0xAB; 40]);
    assert_eq!(trimmed(&padded), &whole[..]);
    assert_eq!(sha1_of(trimmed(&padded)), sha1_of(&whole), "the same key a shader read from the game's files gets");
    assert_eq!(seen_key(trimmed(&padded), KIND_SHADER), seen_key(&whole, KIND_SHADER));
    assert_eq!(Container::parse(trimmed(&padded)).map(|c| c.bytes().len()), Some(whole.len()), "so it can be shared");

    let mut bogus = padded.clone();
    bogus[24..28].copy_from_slice(&(padded.len() as u32 + 1).to_le_bytes());
    assert_eq!(trimmed(&bogus), &bogus[..], "a stated size past the end keeps every byte");
    assert_eq!(trimmed(&shader(3)), &shader(3)[..], "and so does a container that does not read");
}

#[test]
fn a_pipeline_loaded_from_a_library_is_saved_without_a_create_time() {
    let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
    assert_eq!(item_in(&seen, pack::encode(&compute(6)), None, true, queued(&queue, usize::MAX)), Ok(()));
    assert!(matches!(locked(&queue).items.front(), Some(entry @ Entry::Item(_, _, None)) if entry.create_time().is_none()));
    let item = pack::encode(&compute(7));
    locked(&seen).file.insert(sha1_of(&item));
    assert_eq!(item_in(&seen, item, None, true, queued(&queue, usize::MAX)), Ok(()));
    assert_eq!(locked(&queue).items.len(), 1, "one already saved adds no time either");
}

fn wait_for(done: impl Fn() -> bool) -> bool {
    for _ in 0..100 {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-recorder-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn compute(seed: u8) -> Record<'static> {
    Record::Compute12(ComputePso { root_signature: [seed; 20], shader: [seed; 20], node_mask: 0, flags: 0 })
}

fn queued(into: &Mutex<Queue>, room: usize) -> impl Fn(Entry) -> Result<(), Refused> + '_ {
    move |entry| locked(into).add(entry, room).map(|_| ())
}

fn empty_queue() -> Mutex<Queue> {
    Mutex::new(Queue { items: VecDeque::new(), bytes: 0, dropped: 0 })
}

#[test]
fn a_recording_stops_when_peebify_says_stop_stops_at_its_exact_limit_and_refuses_a_linked_file() {
    static STOP: AtomicU32 = AtomicU32::new(0);
    static SAVED: AtomicU32 = AtomicU32::new(0);
    static STOPPED: AtomicU32 = AtomicU32::new(0);
    let dir = scratch("stop");
    let path = dir.join("recording.pack");
    let saved = |shaders| SAVED.store(shaders, Ordering::Release);
    let stopped_now = || {
        STOPPED.fetch_add(1, Ordering::AcqRel);
    };
    start(&path, 0, &STOP, &EARLY, saved, |_| {}, stopped_now).unwrap();
    assert!(submit(&shader(21)).is_ok() && submit(&shader(22)).is_ok());
    assert!(wait_for(|| SAVED.load(Ordering::Acquire) == 2));
    let kept = std::fs::metadata(&path).unwrap().len();
    STOP.store(COMMAND_STOP, Ordering::Release);
    assert!(stopped());
    assert_eq!(submit(&shader(23)), Err(Refused::Stopped), "nothing is taken once the stop is in the session");
    assert!(wait_for(|| STOPPED.load(Ordering::Acquire) == 1), "the writer reports the stop");
    STOP.store(0, Ordering::Release);
    assert!(stopped() && submit(&shader(24)).is_err(), "a stop is never taken back");
    std::thread::sleep(Duration::from_millis(300));
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len() as u64, kept);
    assert_eq!(pack::parse(&bytes).unwrap().len(), 2, "what was saved before the stop stays");
    let _ = std::fs::remove_dir_all(&dir);

    static LIMIT: AtomicU32 = AtomicU32::new(0);
    let dir = scratch("limit");
    let path = dir.join("recording.pack");
    start(&path, 4096, &LIMIT, &EARLY, |_| {}, |_| {}, || {}).unwrap();
    for seed in 1..=3 {
        assert!(submit(&shader(seed)).is_ok());
    }
    assert!(wait_for(|| FULL.load(Ordering::Acquire)));
    assert!(submit(&shader(9)).is_err());
    std::thread::sleep(Duration::from_millis(500));
    let length = std::fs::metadata(&path).unwrap().len();
    assert_eq!(length, pack::HEADER_LEN as u64 + 2 * (BLOB_HEAD + 3000), "it stops once the file passes the limit");
    let _ = std::fs::remove_dir_all(&dir);

    static LINKED: AtomicU32 = AtomicU32::new(0);
    static REPORTED: Mutex<String> = Mutex::new(String::new());
    let dir = scratch("linked");
    let target = dir.join("protected.dll");
    std::fs::write(&target, b"keep me").unwrap();
    std::fs::hard_link(&target, dir.join("recording.pack")).unwrap();
    let failed_now = |message: &str| *locked(&REPORTED) = message.to_string();
    start(&dir.join("recording.pack"), 0, &LINKED, &EARLY, |_| {}, failed_now, || {}).unwrap();
    assert!(wait_for(failed), "a recording that can't be opened stops the hooks queueing");
    assert!(locked(&REPORTED).starts_with("The recording could not be opened"));
    assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn past_the_limit_only_new_shaders_and_the_pipelines_that_use_them_are_kept() {
    let item = pack::encode(&Record::Compute12(ComputePso { root_signature: [7; 20], shader: [5; 20], node_mask: 0, flags: 0 }));
    let entry = Entry::Item(sha1_of(&item), item, Some(900));
    let blob = Entry::Blob([6; 20], vec![1, 2, 3]);
    let none = HashSet::new();
    assert!(keeps(&entry, false, &none) && keeps(&blob, true, &none), "under the limit everything, past it shaders");
    assert!(!keeps(&entry, true, &none), "a pipeline of shaders already saved is left out past the limit");
    assert!(keeps(&entry, true, &HashSet::from([[5; 20]])), "one that uses a shader saved past the limit stays");
    assert_eq!(hard_limit(1024 << 20), 1280 << 20, "it stops for good a quarter past the limit");
}

#[test]
fn only_new_shader_and_root_signature_blobs_count_as_saved_shaders() {
    let (mut out, mut keys) = (Vec::new(), HashSet::new());
    let (a, root) = (shader(5), vec![7u8; 64]);
    let item = pack::encode(&Record::Compute12(ComputePso { root_signature: sha1_of(&root), shader: [5; 20], node_mask: 0, flags: 0 }));
    let batch = [
        Entry::Blob(sha1_of(&a), a.clone()),
        Entry::Blob(sha1_of(&root), root.clone()),
        Entry::Blob(sha1_of(&a), a),
        Entry::Item(sha1_of(&item), item.clone(), Some(900)),
        Entry::Item(sha1_of(&item), item.clone(), Some(900)),
        Entry::Time(sha1_of(&item), 900),
    ];
    assert_eq!(claim(&mut keys, &batch), [true, true, false, true, false, false], "each key is written once");
    assert_eq!(write_entry(&mut out, &batch[0]).unwrap(), Wrote::Shader);
    assert_eq!(write_entry(&mut out, &batch[1]).unwrap(), Wrote::Shader);
    assert_eq!(write_entry(&mut out, &batch[3]).unwrap(), Wrote::Item, "not a shader");
    assert_eq!(write_entry(&mut out, &batch[5]).unwrap(), Wrote::Nothing);
    let on_disk: u64 = [&batch[0], &batch[1], &batch[3]].iter().map(|e| e.on_disk()).sum();
    assert_eq!(out.len() as u64, on_disk, "the limit counts exactly what reaches the file");
    assert_eq!(batch[3].on_disk(), item.len() as u64, "an item's encoding already has its header");
}

#[test]
fn a_dxbc_checksum_is_the_seen_key_unless_it_is_blank_or_a_bypass_value() {
    let mut bytes = shader(9);
    bytes[4..20].copy_from_slice(&(1..=16).collect::<Vec<u8>>());
    let key = seen_key(&bytes, KIND_SHADER);
    assert_eq!((key.hash, key.kind), (u128::from_le_bytes(bytes[4..20].try_into().unwrap()), KIND_SHADER | KIND_CHECKSUM));
    let mut changed = bytes.clone();
    changed[100] ^= 1;
    assert_eq!(seen_key(&changed, KIND_SHADER), key, "the bytes past the checksum are not hashed");
    assert_ne!(seen_key(&bytes, KIND_BLOB), key);
    for fill in [0u8, 1, 2] {
        let mut blank = bytes.clone();
        blank[4..20].fill(fill);
        let key = seen_key(&blank, KIND_SHADER);
        assert_eq!((key.hash, key.kind), (word_hash(&blank), KIND_SHADER), "checksum filled with {fill}");
    }
    assert_eq!(seen_key(b"DXBC1234", KIND_SHADER).kind, KIND_SHADER, "too short to hold a checksum");
}

#[test]
fn the_word_hash_tells_apart_inputs_that_differ_only_in_the_tail_or_the_length() {
    let base = vec![3u8; 21];
    let mut tail = base.clone();
    tail[20] = 4;
    assert_ne!(word_hash(&base), word_hash(&tail));
    assert_ne!(word_hash(&base), word_hash(&base[..20]));
    assert_ne!(word_hash(&[0u8; 8]), word_hash(&[0u8; 16]));
    assert_ne!(word_hash(&[]), word_hash(&[0]));
    assert_eq!(word_hash(&base), word_hash(&base.clone()));
}

#[test]
fn threads_racing_on_shared_shaders_leave_each_one_seen_once() {
    let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
    std::thread::scope(|scope| {
        for thread in 0..8u32 {
            let (seen, queue) = (&seen, &queue);
            scope.spawn(move || {
                for i in 0..1000u32 {
                    let owner = if i < 500 { u32::MAX } else { thread };
                    let mut bytes = vec![0u8; 64];
                    bytes[..4].copy_from_slice(&i.to_le_bytes());
                    bytes[4..8].copy_from_slice(&owner.to_le_bytes());
                    blob_in(seen, &bytes, KIND_BLOB, queued(queue, usize::MAX)).unwrap();
                }
            });
        }
    });
    let seen = locked(&seen);
    assert_eq!(seen.blobs.len(), 500 + 8 * 500);
    assert_eq!(seen.blobs.values().collect::<HashSet<_>>().len(), seen.blobs.len());
    assert!(locked(&queue).items.len() >= seen.blobs.len(), "a race may queue one twice, never drop one");
}

#[test]
fn a_refused_push_leaves_nothing_seen_and_a_repeat_at_a_full_queue_is_not_dropped() {
    let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
    let a = shader(1);
    assert_eq!(blob_in(&seen, &a, KIND_SHADER, queued(&queue, 0)), Err(Refused::Full));
    assert!(locked(&seen).blobs.is_empty());
    assert_eq!(item_in(&seen, pack::encode(&compute(1)), Some(5), false, queued(&queue, 0)), Err(Refused::Full));
    assert!(locked(&seen).items.is_empty());
    assert_eq!(locked(&queue).dropped, 2);

    assert_eq!(blob_in(&seen, &a, KIND_SHADER, queued(&queue, usize::MAX)), Ok(sha1_of(&a)));
    assert_eq!(blob_in(&seen, &a, KIND_SHADER, queued(&queue, 0)), Ok(sha1_of(&a)));
    assert_eq!(locked(&queue).dropped, 2, "a shader already taken is no drop");
}

#[test]
fn what_the_recording_already_holds_is_never_queued_again() {
    let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
    let (old, new) = (shader(1), shader(2));
    let item = pack::encode(&compute(3));
    locked(&seen).file.extend([sha1_of(&old), sha1_of(&item)]);
    assert_eq!(blob_in(&seen, &old, KIND_SHADER, queued(&queue, usize::MAX)), Ok(sha1_of(&old)));
    assert_eq!(item_in(&seen, item.clone(), Some(7), false, queued(&queue, usize::MAX)), Ok(()));
    assert!(locked(&queue).items.is_empty(), "a later session queues nothing it already has");
    assert_eq!(blob_in(&seen, &new, KIND_SHADER, queued(&queue, usize::MAX)), Ok(sha1_of(&new)));
    assert_eq!(locked(&queue).items.len(), 1, "a new shader still is");

    let (seen, timed) = (Mutex::new(Seen::default()), empty_queue());
    locked(&seen).file.insert(sha1_of(&item));
    assert_eq!(item_in(&seen, item.clone(), Some(7), true, queued(&timed, usize::MAX)), Ok(()));
    assert_eq!(item_in(&seen, item.clone(), Some(8), true, queued(&timed, usize::MAX)), Ok(()));
    let queue = locked(&timed);
    assert!(matches!(queue.items.front(), Some(Entry::Time(key, 7)) if *key == sha1_of(&item)));
    assert_eq!(queue.items.len(), 1, "only a pipeline's first create in a session is timed");
}

#[test]
fn an_input_layout_is_queued_once_and_keying_its_shader_hands_nothing_over() {
    use peebify_helpers::shaders::pack::Layout11;
    let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
    let vs = container(&[5u8; 48]);
    let key = shader_key(&vs).unwrap();
    assert_eq!(key, sha1_of(&vs));
    assert!(locked(super::seen()).blobs.values().all(|known| *known != key), "the shader isn't marked as saved");
    let element = InputElement { name: "POSITION".into(), semantic_index: 0, format: 6, slot: 0, offset: 0, class: 0, step: 0 };
    let layout = pack::encode(&Record::Layout11(Box::new(Layout11 { vs: key, input: vec![element] })));
    assert_eq!(item_in(&seen, layout.clone(), None, true, queued(&queue, usize::MAX)), Ok(()));
    assert_eq!(item_in(&seen, layout.clone(), None, true, queued(&queue, usize::MAX)), Ok(()));
    assert_eq!(locked(&queue).items.len(), 1, "the same layout made again is saved once");
    assert!(matches!(locked(&queue).items.front(), Some(Entry::Item(k, _, None)) if *k == sha1_of(&layout)));

    let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
    locked(&seen).file.insert(sha1_of(&layout));
    assert_eq!(item_in(&seen, layout, None, true, queued(&queue, usize::MAX)), Ok(()));
    assert!(locked(&queue).items.is_empty(), "nor once more when the recording holds it");
    assert_eq!(shader_key(b"DXBC too short"), None);
}

#[test]
fn a_pipeline_that_would_not_read_back_is_refused_before_it_is_queued() {
    let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
    let pso = GraphicsPso {
        root_signature: [1; 20],
        shaders: [[2; 20], [3; 20], d3d12::NONE, d3d12::NONE, d3d12::NONE],
        blend: d3d12::default_blend(),
        sample_mask: u32::MAX,
        rasterizer: d3d12::default_rasterizer(),
        depth_stencil: d3d12::default_depth_stencil(),
        input: vec![InputElement { name: "A".repeat(200), semantic_index: 0, format: 6, slot: 0, offset: 0, class: 0, step: 0 }],
        ib_strip_cut: 0,
        topology: 3,
        num_render_targets: 1,
        rtv_formats: [28, 0, 0, 0, 0, 0, 0, 0],
        dsv_format: 0,
        sample_count: 1,
        sample_quality: 0,
        node_mask: 0,
        flags: 0,
    };
    let poison = pack::encode(&Record::Graphics12(Box::new(pso)));
    assert_eq!(item_in(&seen, poison, Some(1), false, queued(&queue, usize::MAX)), Err(Refused::Invalid));
    assert!(locked(&queue).items.is_empty() && locked(&seen).items.is_empty());
    assert_eq!(item_in(&seen, pack::encode(&compute(4)), Some(1), false, queued(&queue, usize::MAX)), Ok(()));
}

#[test]
fn root_signatures_still_fit_when_the_queue_is_full_and_only_the_first_push_wakes_the_writer() {
    let mut queue = Queue { items: VecDeque::new(), bytes: MAX_QUEUE - 64, dropped: 0 };
    let root = vec![1u8; 512];
    assert_eq!(queue.add(Entry::Blob([1; 20], shader(1)), MAX_QUEUE), Err(Refused::Full));
    assert_eq!(queue.add(Entry::Blob([2; 20], root.clone()), MAX_QUEUE + BLOB_HEADROOM), Ok(true));
    assert_eq!(queue.add(Entry::Blob([3; 20], root), MAX_QUEUE + BLOB_HEADROOM), Ok(false));
    assert_eq!((queue.items.len(), queue.dropped), (2, 1));
}

#[test]
fn creation_times_go_only_into_a_file_the_launcher_left_and_stop_at_its_cap() {
    let dir = scratch("times");
    assert!(Times::open(&dir).is_none(), "no file, no times");
    std::fs::write(dir.join(CREATES_NAME), []).unwrap();
    let mut times = Times::open(&dir).unwrap();
    assert!(times.add(&create_record(&[1; 20], 42_000)));
    drop(times);
    let sessions = peebify_helpers::shaders::session::parse_creates(&std::fs::read(dir.join(CREATES_NAME)).unwrap());
    assert_eq!((sessions.len(), sessions[0].times.clone()), (1, vec![([1; 20], 42_000)]));
    let mut nearly = Times::open(&dir).unwrap();
    nearly.room = CREATE_RECORD as u64;
    assert!(nearly.add(&create_record(&[2; 20], 1)));
    assert!(!nearly.add(&create_record(&[3; 20], 1)), "past the cap");
    drop(nearly);
    std::fs::write(dir.join(CREATES_NAME), vec![0u8; CREATES_LIMIT as usize]).unwrap();
    assert!(Times::open(&dir).is_none(), "a full file takes nothing more");
    std::fs::remove_file(dir.join(CREATES_NAME)).unwrap();
    std::fs::write(dir.join("elsewhere.bin"), b"keep me").unwrap();
    std::fs::hard_link(dir.join("elsewhere.bin"), dir.join(CREATES_NAME)).unwrap();
    assert!(Times::open(&dir).is_none(), "a linked file takes nothing");
    assert_eq!(std::fs::read(dir.join("elsewhere.bin")).unwrap(), b"keep me");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_oversized_log_becomes_the_older_file_and_a_small_one_is_kept() {
    let dir = scratch("log");
    let path = dir.join("recorder.log");
    let older = dir.join(DLL_LOG_OLDER);

    assert_eq!(reset_if_large(&path).unwrap().1, 0);
    std::fs::write(&path, vec![b'x'; 1024]).unwrap();
    let (mut file, used) = reset_if_large(&path).unwrap();
    assert_eq!(used, 1024);
    file.write_all(b"next\n").unwrap();
    drop(file);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 1029, "new lines go after the kept ones");
    std::fs::write(&older, b"the one before").unwrap();
    std::fs::write(&path, vec![b'x'; DLL_LOG_KEPT as usize + 1]).unwrap();
    let (file, used) = reset_if_large(&path).unwrap();
    let mut log = LineLog::new(file, used as usize, LOG_LIMIT);
    log.write_at(0, "the newest line");
    drop(log);
    assert_eq!(used, 0);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "1970-01-01T00:00:00.000Z the newest line\n");
    assert_eq!(std::fs::metadata(&older).unwrap().len(), DLL_LOG_KEPT + 1, "one older file is kept, replacing the last");
    std::fs::remove_file(&path).unwrap();
    let target = dir.join("protected.txt");
    std::fs::write(&target, vec![b'y'; DLL_LOG_KEPT as usize + 1]).unwrap();
    std::fs::hard_link(&target, &path).unwrap();
    assert!(reset_if_large(&path).is_err(), "a linked log is refused, not moved or cut");
    assert_eq!(std::fs::metadata(&target).unwrap().len(), DLL_LOG_KEPT + 1);
    assert_eq!(std::fs::metadata(&older).unwrap().len(), DLL_LOG_KEPT + 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_log_stops_taking_lines_at_its_cap_counting_what_the_file_held() {
    let dir = scratch("log-cap");
    let path = dir.join("recorder.log");
    std::fs::write(&path, vec![b'x'; 1000]).unwrap();
    let (file, used) = reset_if_large(&path).unwrap();
    let mut log = LineLog::new(file, used as usize, 2000);
    for number in 0..100 {
        log.write_at(0, &format!("{number} new entries saved, {number} in the recording"));
    }
    drop(log);
    let text = std::fs::read(&path).unwrap();
    assert!(text.len() <= 2000);
    assert_eq!(String::from_utf8_lossy(&text).matches("size limit").count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn progress_is_logged_at_the_first_save_then_at_most_every_five_seconds_unless_forced() {
    let start = Instant::now();
    let mut progress = Progress { known: 0, logged: 0, early: &EARLY, early_logged: 0, at: None };
    assert!(!progress.due(0, 0, start, true), "nothing saved, nothing to say");
    assert!(progress.due(1, 0, start, false), "the first save is logged at once");
    assert!(progress.due(0, 3, start, false), "and so are the first pipelines left out for an early root signature");
    progress.logged = 1;
    progress.at = Some(start);
    let burst = (2..2000).filter(|saved| progress.due(*saved, 0, start + Duration::from_millis(*saved as u64), false)).count();
    assert_eq!(burst, 0, "a loading burst within five seconds adds no lines");
    assert!(!progress.due(1, 9, start + Duration::from_secs(1), false), "nor does a growing count left out");
    assert!(progress.due(5, 0, start + PROGRESS_EVERY, false));
    assert!(progress.due(1, 4, start + PROGRESS_EVERY, false));
    assert!(progress.due(5, 0, start + Duration::from_secs(1), true), "the limit, a failure or a stop logs it at once");
    assert!(!progress.due(1, 0, start + PROGRESS_EVERY, true), "an unchanged count is not logged again");
}

#[test]
fn a_recording_with_a_damaged_header_is_kept_aside_not_truncated() {
    let dir = scratch("test");
    let path = dir.join("recording.pack");

    let (_, scan) = open_recording(&path).unwrap();
    assert_eq!(scan.good, 0);
    assert!(!dir.join("recording.pack.bad").exists());

    std::fs::write(&path, b"not a pack at all, but someone's work").unwrap();
    let (file, scan) = open_recording(&path).unwrap();
    assert_eq!(scan.good, 0);
    assert_eq!(file.metadata().unwrap().len(), 0);
    assert_eq!(std::fs::read(dir.join("recording.pack.bad")).unwrap(), b"not a pack at all, but someone's work");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_recording_in_a_junctioned_folder_is_refused_and_a_plain_one_opens() {
    let dir = scratch("junction");
    let real = dir.join("real");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("recording.pack"), b"not a pack, and not ours to set aside").unwrap();
    let junction = dir.join("shaders");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&real)
        .output()
        .is_ok_and(|out| out.status.success());
    if made {
        assert!(open_recording(&junction.join("recording.pack")).is_err());
        assert_eq!(std::fs::read(real.join("recording.pack")).unwrap(), b"not a pack, and not ours to set aside");
        assert!(!real.join("recording.pack.bad").exists());
    }
    assert!(open_recording(&dir.join("recording.pack")).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn records_after_a_run_of_zeros_are_kept_and_only_a_zero_tail_is_cut() {
    let dir = scratch("zeros");
    let path = dir.join("recording.pack");
    let (a, b) = (shader(1), shader(2));
    let mut pack = pack::header();
    pack::write_blob(&mut pack, &sha1_of(&a), &a).unwrap();
    pack.extend([0u8; 5 * 819]);
    pack::write_blob(&mut pack, &sha1_of(&b), &b).unwrap();
    std::fs::write(&path, &pack).unwrap();

    let (mut file, keys) = resume_recording(&path).unwrap();
    assert_eq!(file.stream_position().unwrap(), pack.len() as u64, "new entries go after the last one");
    assert_eq!(file.metadata().unwrap().len(), pack.len() as u64, "nothing after the zeros is cut off");
    assert_eq!(keys, [sha1_of(&a), sha1_of(&b)].into_iter().collect());
    drop(file);

    std::fs::write(&path, [&pack[..], &[0u8; 4096]].concat()).unwrap();
    let (file, _) = resume_recording(&path).unwrap();
    assert_eq!(file.metadata().unwrap().len(), pack.len() as u64, "a zero-filled tail is cut");
    drop(file);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_recording_that_ends_in_a_session_mark_keeps_it_and_new_entries_go_after_it() {
    let dir = scratch("mark");
    let path = dir.join("recording.pack");
    let (a, b) = (shader(3), shader(4));
    let mut pack = pack::header();
    pack::write_blob(&mut pack, &sha1_of(&a), &a).unwrap();
    pack.extend(pack::session_record("2.1", 0));
    std::fs::write(&path, &pack).unwrap();

    let (_, scan) = open_recording(&path).unwrap();
    assert_eq!(scan.good, pack.len() as u64);
    let (mut file, mut keys) = resume_recording(&path).unwrap();
    assert_eq!(file.stream_position().unwrap(), pack.len() as u64);
    let entry = [Entry::Blob(sha1_of(&b), b.clone())];
    assert_eq!(claim(&mut keys, &entry), [true]);
    assert_eq!(write_entry(&mut file, &entry[0]).unwrap(), Wrote::Shader);
    drop(file);
    let bytes = std::fs::read(&path).unwrap();
    let records = pack::parse(&bytes).unwrap();
    assert!(matches!(records[1], Record::Other { tag: pack::TAG_SESSION, .. }), "the mark is kept");
    assert_eq!(records[2], Record::Blob { key: sha1_of(&b), bytes: &b });
    let _ = std::fs::remove_dir_all(&dir);
}
