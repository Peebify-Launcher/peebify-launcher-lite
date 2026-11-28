// ------------ Image Tests ------------
// A key for every source, the budget's evictions, the cache's rules, stand-ins and warming, the upload step's events
// and natural sizes over the flush's recording canvas, and the coalesced trim.

use super::*;
use crate::flush::tests::scene;
use crate::thread::seat::{self, TimerCall};

fn embedded(name: &'static str) -> ImageLook {
    ImageLook::of(Source::Embedded { key: name, bytes: &[] })
}

#[test]
fn every_source_has_its_own_key_and_filters_are_part_of_it() {
    let file = |path: &str| ImageLook::of(Source::File(PathBuf::from(path)));
    let bytes = |key| ImageLook::of(Source::Bytes { key, bytes: Arc::from(&b"abc"[..]) });
    let frame = |at_ms| ImageLook::of(Source::Frame { path: PathBuf::from("clip.mp4"), at_ms });
    let key = |look: &ImageLook| Key::of(look, (120, 80), 1.5).unwrap();
    assert_eq!(key(&file("a.png")), key(&file("a.png")));
    assert_ne!(key(&file("a.png")), key(&file("b.png")));
    assert_eq!(key(&bytes(7)), key(&ImageLook::of(Source::Bytes { key: 7, bytes: Arc::from(&b"other"[..]) })));
    assert_ne!(key(&bytes(7)), key(&bytes(8)));
    assert_ne!(key(&embedded("a")), key(&embedded("b")));
    assert_ne!(key(&frame(0)), key(&frame(1000)));
    assert_ne!(key(&frame(0)), key(&file("clip.mp4")));
    assert_eq!(key(&frame(250)).origin, Origin::Frame(PathBuf::from("clip.mp4"), 250));
    let plain = embedded("a");
    assert_ne!(key(&plain), Key::of(&plain, (121, 80), 1.5).unwrap());
    assert_ne!(key(&plain), key(&ImageLook { fit: Fit::Contain, ..plain.clone() }));
    assert_eq!(key(&plain), key(&ImageLook { at: (0.0, 1.0), mirror: true, fade_ms: 200, ..plain.clone() }));
    let gray = ImageLook { gray: true, ..plain.clone() };
    assert_eq!(key(&gray), key(&ImageLook { saturate: 3.0, ..gray.clone() }));
    assert_ne!(key(&gray), key(&plain));
    let blurred = ImageLook { blur: 36.0, saturate: 1.5, ..plain.clone() };
    assert_ne!(Key::of(&blurred, (120, 80), 1.0), Key::of(&blurred, (120, 80), 1.5));
    assert_eq!(key(&blurred).want().filters, Filters { gray: false, saturate: 1.5, blur: 54.0, dim: 0.0 });
    let dimmed = ImageLook { dim: 0.45, crop: Some((0.0, 0.0, 1.4)), ..plain.clone() };
    assert_eq!((key(&dimmed).want().filters.dim, key(&dimmed).want().zoom), (0.45, 1.4));
    assert_eq!(key(&ImageLook { blur: -0.0, ..plain.clone() }), key(&plain));
    assert!(Key::of(&plain, (0, 80), 1.0).is_none() && Key::of(&plain, (80, -1), 1.0).is_none());
}

fn thumb(bytes: u64, used: u64) -> Spare {
    Spare { bytes, large: false, failed: false, used }
}

#[test]
fn spare_pictures_keep_the_newest_64_mib_of_thumbnails_128_mib_of_stills_and_the_newest_failures() {
    let mib = 1024 * 1024;
    let spares = [thumb(20 * mib, 5), thumb(20 * mib, 9), thumb(20 * mib, 1), thumb(8 * mib, 7), thumb(mib, 0)];
    assert_eq!(evictions(&spares), [2, 4]);
    assert!(evictions(&[thumb(THUMBNAILS, 3)]).is_empty());
    assert_eq!(evictions(&[thumb(THUMBNAILS + 1, 3)]), [0]);
    let still = |bytes: u64, used| Spare { bytes: bytes * mib, large: true, failed: false, used };
    assert_eq!(evictions(&[still(50, 1), still(50, 4), thumb(40 * mib, 2), still(50, 3)]), [0]);
    assert!(evictions(&[still(20, 1), still(20, 2), still(20, 3), still(20, 4)]).is_empty());
    assert_eq!(evictions(&[still(200, 1), still(200, 2), still(10, 0)]), [2]);
    let failed = |used| Spare { bytes: 0, large: false, failed: true, used };
    let many: Vec<Spare> = (0..FAILURES as u64 + 2).map(failed).collect();
    assert_eq!(evictions(&many), [0, 1]);
    assert!(evictions(&[]).is_empty());
    assert!(large((512, 512)) && large((1280, 720)) && !large((511, 512)) && !large((414, 162)));
}

#[test]
fn kin_share_a_source_and_filters_at_any_size_or_fit() {
    let plain = embedded("art");
    let key = |look: &ImageLook, area| Key::of(look, area, 1.0).unwrap();
    assert!(key(&plain, (40, 40)).kin(&key(&ImageLook { fit: Fit::Contain, ..plain.clone() }, (300, 90))));
    assert!(!key(&plain, (40, 40)).kin(&key(&embedded("other"), (40, 40))));
    assert!(!key(&plain, (40, 40)).kin(&key(&ImageLook { gray: true, ..plain.clone() }, (40, 40))));
    let mut images = Images::default();
    images.arrived(key(&plain, (40, 40)), Some((256, 256)), None);
    assert!(images.stand_in(&key(&plain, (80, 80)), None).is_none());
    assert!(!kin_ready(&images.entries, &key(&plain, (80, 80)), None));
    assert!(!ready(&embedded("never decoded"), 1.0));
    assert!(!ready_now(&embedded("never decoded"), 1.0));
}

#[test]
fn the_cache_counts_its_users_and_never_decodes_a_failure_twice() {
    let mut images = Images::default();
    let look = embedded("broken");
    let key = Key::of(&look, (40, 40), 1.0).unwrap();
    assert!(matches!(images.find(&key, Some(1)), Found::Missing));
    images.ask(&key, &look.source);
    assert!(images.entries.is_empty());
    images.pool = Some(Pool::new(Box::new(|| {})));
    images.ask(&key, &look.source);
    assert!(matches!(images.find(&key, Some(1)), Found::Waiting));
    images.arrived(key.clone(), Some((640, 360)), None);
    assert!(matches!(images.find(&key, None), Found::Failed));
    images.ask(&key, &look.source);
    assert!(matches!(images.find(&key, Some(1)), Found::Failed));
    images.hold(&key);
    images.hold(&key);
    images.release(&key);
    assert_eq!(images.entries[&key].users, 1);
    assert!(images.entries[&key].spare().is_none());
    images.release(&key);
    images.release(&key);
    assert_eq!(images.entries[&key].users, 0);
    assert!(images.entries[&key].spare().is_some_and(|spare| spare.failed));
    assert!(!images.purge(Some(2)));
    assert_eq!(images.evict(), (Vec::new(), false));
    assert_eq!(images.entries.len(), 1);
    images.nudge();
    images.nudge();
    assert!(images.nudged);
}

#[test]
fn the_upload_step_raises_each_outcome_once_and_reports_the_natural_size() {
    let (mut scene, _) = scene();
    let look = embedded("icon");
    let icon = scene.add(scene.root(), Content::Image(look.clone()));
    let other = scene.add(scene.root(), Content::Image(embedded("other")));
    for id in [icon, other] {
        let node = crate::scene::found(&mut scene.slots, id).unwrap();
        (node.size, node.dressed) = ((44, 44), true);
    }
    with(|images| images.arrived(Key::of(&look, (44, 44), 1.0).unwrap(), Some((256, 256)), None));
    look_over(&mut scene);
    assert_eq!(scene.raised(), [Event::Image { node: icon, ok: false }]);
    assert_eq!(natural_size(&scene, icon), Some((256, 256)));
    assert_eq!(natural_size(&scene, other), None);
    assert!(!scene.node(icon).unwrap().dressed && scene.node(other).unwrap().dressed);
    crate::scene::found(&mut scene.slots, icon).unwrap().dressed = true;
    look_over(&mut scene);
    assert!(scene.raised().is_empty() && scene.node(icon).unwrap().dressed);
    crate::scene::found(&mut scene.slots, icon).unwrap().size = (88, 88);
    look_over(&mut scene);
    assert!(scene.raised().is_empty());
    assert_eq!(natural_size(&scene, icon), Some((256, 256)));
    scene.remove(icon);
    look_over(&mut scene);
    assert_eq!(natural_size(&scene, icon), None);
}

#[test]
fn a_trim_waits_one_second_after_the_last_call() {
    let calls = seat::take();
    seat::enter(|ui| {
        trim_soon(ui);
        trim_soon(ui);
    });
    let set = calls.borrow().clone();
    let [TimerCall::Set(first, 1000), TimerCall::Kill(killed), TimerCall::Set(second, 1000)] = set[..] else {
        panic!("a second call moves the one trim: {set:?}");
    };
    assert_eq!(killed, first);
    seat::timer_arrives(second);
    assert!(seat::enter(|ui| ui.slot::<Trimming>().0.is_none()));
}
