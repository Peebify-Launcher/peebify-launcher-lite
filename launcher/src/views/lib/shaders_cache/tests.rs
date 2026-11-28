// ------------ Shader Cache Tests ------------
// Cache warnings, the limit in words and its dropdown, what the queue adds to the cache, recording limits, the sharing
// line and the sharing settings.

use super::*;
use crate::views::lib::ipc_shaders::ShaderJobKind;
use crate::views::lib::shaders::tests::{game, item, queue};

fn cache(used_bytes: f64, limit: Option<ShaderCacheLimit>) -> ShaderCache {
    ShaderCache { used_bytes, limit, can_change: true, ..ShaderCache::default() }
}

fn amd(cap_used_bytes: f64) -> ShaderCache {
    ShaderCache {
        can_change: false,
        fixed_cap_bytes: Some(16.0 * GIB),
        cap_used_bytes: Some(cap_used_bytes),
        ..cache(cap_used_bytes, None)
    }
}

fn intel(used_bytes: f64) -> ShaderCache {
    ShaderCache { can_change: false, game_cap_bytes: Some(512.0 * MIB), ..cache(used_bytes, None) }
}

fn limit(gb: f64, is_default: bool) -> Option<ShaderCacheLimit> {
    Some(ShaderCacheLimit { raw: gb * 1024.0, is_default, bytes: Some(gb * GIB), off: false })
}

fn unlimited() -> Option<ShaderCacheLimit> {
    Some(ShaderCacheLimit { raw: f64::from(u32::MAX), is_default: false, bytes: None, off: false })
}

fn off() -> Option<ShaderCacheLimit> {
    Some(ShaderCacheLimit { raw: 0.0, is_default: false, bytes: Some(0.0), off: true })
}

fn adds(game_id: &str, growth: f64, estimate: f64) -> ShaderQueueItem {
    ShaderQueueItem { cache_growth: Some(growth), cache_estimate: Some(estimate), ..item(game_id) }
}

fn capped(game_id: &str, growth: f64) -> ShaderQueueItem {
    ShaderQueueItem { cache_capped: true, ..adds(game_id, growth, growth) }
}

fn warn(kind: QueueWarningKind, bytes: f64, limit: Option<f64>, game_id: Option<&str>) -> Option<QueueCacheWarning> {
    Some(QueueCacheWarning { limit, game_id: game_id.map(str::to_string), ..QueueCacheWarning::of(kind, bytes) })
}

fn warned(items: Vec<ShaderQueueItem>, cache: &ShaderCache) -> Option<QueueCacheWarning> {
    queue_cache_warning(&queue(items), cache)
}

fn kind_of(items: Vec<ShaderQueueItem>, cache: &ShaderCache) -> Option<QueueWarningKind> {
    warned(items, cache).map(|warning| warning.kind)
}

// ------------ The Driver's Limit ------------

#[test]
fn warns_about_the_driver_default_and_about_a_cache_that_is_nearly_full() {
    assert_eq!(cache_warning(&cache(GIB, limit(16.0, true))), Some(CacheWarning::Default));
    assert_eq!(cache_warning(&cache(70.0 * GIB, limit(100.0, false))), None);
    assert_eq!(cache_warning(&cache(76.0 * GIB, limit(100.0, false))), Some(CacheWarning::Full));
    let no_bytes = Some(ShaderCacheLimit { raw: 0.0, is_default: false, bytes: None, off: false });
    assert_eq!(cache_warning(&cache(76.0 * GIB, no_bytes)), None);
    assert_eq!(cache_warning(&cache(1.0, None)), None);
}

#[test]
fn knows_when_the_driver_already_has_the_limit_asked_for() {
    let matches = |limit: Option<ShaderCacheLimit>, mode, gb| cache_limit_matches(limit.as_ref(), mode, gb);
    assert!(matches(limit(16.0, true), ShaderCacheMode::Default, 16.0));
    assert!(!matches(limit(16.0, false), ShaderCacheMode::Default, 16.0));
    assert!(matches(unlimited(), ShaderCacheMode::Unlimited, 16.0));
    assert!(!matches(limit(16.0, false), ShaderCacheMode::Unlimited, 16.0));
    assert!(matches(off(), ShaderCacheMode::Off, 16.0));
    assert!(!matches(unlimited(), ShaderCacheMode::Off, 16.0));
    assert!(matches(limit(100.0, false), ShaderCacheMode::Size, 100.0));
    assert!(!matches(limit(100.0, false), ShaderCacheMode::Size, 64.0));
    assert!(!matches(limit(100.0, true), ShaderCacheMode::Size, 100.0));
    assert!(!matches(None, ShaderCacheMode::Default, 16.0));
}

#[test]
fn words_the_drivers_limit_and_says_why_it_cant_be_shown() {
    let size = |bytes: f64| [("size", Arg::Text(fmt_bytes(bytes)))];
    assert_eq!(limit_text(None), "");
    assert_eq!(limit_text(off().as_ref()), t("shaders.cache.off"));
    assert_eq!(limit_text(limit(16.0, true).as_ref()), tv("shaders.cache.driverDefault", &size(16.0 * GIB)));
    let default_unlimited = ShaderCacheLimit { raw: 0.0, is_default: true, bytes: None, off: false };
    assert_eq!(limit_text(Some(&default_unlimited)), t("shaders.cache.driverDefaultUnlimited"));
    assert_eq!(limit_text(unlimited().as_ref()), t("shaders.cache.noLimit"));
    assert_eq!(limit_text(limit(100.0, false).as_ref()), tv("shaders.cache.limit", &size(100.0 * GIB)));
    assert_eq!(cache_note_key(&cache(GIB, None)), "shaders.cache.cantRead");
    assert_eq!(cache_note_key(&ShaderCache { can_change: false, ..cache(GIB, None) }), "shaders.cache.cantChange");
}

#[test]
fn the_cache_size_dropdown_shows_the_limit_set_and_asks_for_the_one_picked() {
    let values = |value: &str| cache_size_options(value).into_iter().map(|(value, _)| value).collect::<Vec<_>>();
    assert_eq!(values("default"), ["default", "10240", "51200", "102400", "unlimited"]);
    assert_eq!(
        values("24576"),
        ["default", "10240", "24576", "51200", "102400", "unlimited"],
        "another size in its place"
    );
    assert_eq!(cache_size_options("51200")[2].1, record_limit_text(51_200.0));
    assert_eq!(cache_size_value(limit(16.0, true).as_ref()), "default");
    assert_eq!(cache_size_value(unlimited().as_ref()), "unlimited");
    assert_eq!(cache_size_value(limit(24.0, false).as_ref()), "24576");
    assert_eq!(cache_size_value(off().as_ref()), t("shaders.cache.mode.off"), "Off shows but isn't offered");
    assert!(!values(&t("shaders.cache.mode.off")).contains(&t("shaders.cache.mode.off")));
    assert_eq!(cache_size_value(None), "–");
    assert_eq!(cache_size_request("default"), Some((ShaderCacheMode::Default, None)));
    assert_eq!(cache_size_request("unlimited"), Some((ShaderCacheMode::Unlimited, None)));
    assert_eq!(cache_size_request("51200"), Some((ShaderCacheMode::Size, Some(50.0))));
    assert_eq!(cache_size_request("–"), None);
    assert!(cache_limit_matches(limit(50.0, false).as_ref(), ShaderCacheMode::Size, 50.0));
}

#[test]
fn draws_amds_dxccache_against_its_fixed_16_gb_and_warns_from_90_percent() {
    assert_eq!(cache_limit_bytes(&amd(GIB)), Some(16.0 * GIB));
    assert_eq!(cache_limit_bytes(&cache(GIB, limit(100.0, false))), Some(100.0 * GIB));
    assert_eq!(cache_limit_bytes(&cache(GIB, None)), None);
    assert_eq!(cache_warning(&amd(14.4 * GIB)), Some(CacheWarning::FixedFull));
    assert_eq!(cache_warning(&amd(14.4 * GIB - 1.0)), None);
    assert!(!can_raise_limit(&amd(GIB)));
}

#[test]
fn offers_to_raise_the_limit_only_when_it_can_be_raised() {
    assert!(can_raise_limit(&cache(GIB, limit(16.0, false))));
    assert!(can_raise_limit(&cache(GIB, None)));
    assert!(can_raise_limit(&cache(GIB, off())));
    assert!(!can_raise_limit(&cache(GIB, unlimited())));
    assert!(!can_raise_limit(&ShaderCache { can_change: false, ..cache(GIB, limit(16.0, false)) }));
}

#[test]
fn shows_intels_fixed_share_per_game_instead_of_a_limit_on_the_whole_cache() {
    let c = intel(30.0 * GIB);
    assert_eq!(cache_limit_bytes(&c), None);
    assert_eq!(cache_warning(&c), None);
    assert!(!can_raise_limit(&c));
    assert_eq!(per_game_text(&c), tv("shaders.cache.perGame", &[("size", Arg::Text(fmt_bytes(512.0 * MIB)))]));
    assert_eq!(per_game_text(&cache(GIB, None)), "");
    assert_eq!(per_game_text(&amd(GIB)), "");
}

// ------------ What The Queue Adds ------------

#[test]
fn first_warns_when_one_game_alone_needs_more_than_the_limit() {
    let c = cache(GIB, limit(16.0, false));
    let wuwa = warn(QueueWarningKind::TooBig, 32.0 * GIB, Some(16.0 * GIB), Some("wuwa"));
    assert_eq!(warned(vec![adds("wuwa", 32.0 * GIB, 32.0 * GIB)], &c), wuwa);
    let both = vec![adds("a", GIB, GIB), adds("wuwa", 20.0 * GIB, 80.0 * GIB)];
    let w = warned(both, &cache(15.0 * GIB, limit(16.0, false)));
    assert_eq!(
        w.map(|w| (w.kind, w.game_id, w.bytes)),
        Some((QueueWarningKind::TooBig, Some("wuwa".into()), 80.0 * GIB))
    );
    assert_eq!(warned(vec![adds("a", GIB, GIB)], &c), None);
    assert_eq!(warned(vec![adds("a", 0.0, 20.0 * GIB)], &c), None);
}

#[test]
fn then_warns_when_the_queue_passes_the_limit_adds_a_lot_or_nearly_fills_it() {
    let over = warn(QueueWarningKind::Over, 20.0 * GIB, Some(50.0 * GIB), None);
    assert_eq!(warned(vec![adds("a", 20.0 * GIB, 20.0 * GIB)], &cache(40.0 * GIB, limit(50.0, false))), over);
    let big = warn(QueueWarningKind::Big, 20.0 * GIB, None, Some("a"));
    assert_eq!(warned(vec![adds("a", 20.0 * GIB, 20.0 * GIB)], &cache(10.0 * GIB, limit(100.0, false))), big);
    assert_eq!(warned(vec![adds("a", 16.0 * GIB, 16.0 * GIB)], &cache(10.0 * GIB, limit(100.0, false))), None);
    let close = warn(QueueWarningKind::Close, GIB / 2.0, Some(16.0 * GIB), None);
    assert_eq!(warned(vec![adds("a", GIB / 2.0, GIB / 2.0)], &cache(15.0 * GIB, limit(16.0, false))), close);
    assert_eq!(warned(vec![adds("a", GIB / 2.0, GIB / 2.0)], &cache(12.0 * GIB, limit(16.0, false))), None);
    assert_eq!(warned(vec![item("a")], &cache(15.9 * GIB, limit(16.0, false))), None);
}

#[test]
fn does_not_call_a_game_that_is_already_compiled_big() {
    assert_eq!(warned(vec![adds("a", 0.0, 20.0 * GIB)], &cache(10.0 * GIB, limit(100.0, false))), None);
}

#[test]
fn keeps_the_exact_size_so_a_small_queue_never_reads_as_0_gb() {
    let close = warn(QueueWarningKind::Close, 400.0 * MIB, Some(100.0 * GIB), None);
    assert_eq!(warned(vec![adds("a", 400.0 * MIB, 400.0 * MIB)], &cache(99.8 * GIB, limit(100.0, false))), close);
}

#[test]
fn counts_what_the_running_compile_still_adds_but_not_scans() {
    let c = cache(95.0 * GIB, limit(100.0, false));
    let running = ShaderQueueItem { running: true, waiting_for: None, ..adds("a", 3.0 * GIB, 8.0 * GIB) };
    let close = |bytes| warn(QueueWarningKind::Close, bytes, Some(100.0 * GIB), None);
    assert_eq!(warned(vec![running.clone()], &c), close(3.0 * GIB));
    assert_eq!(warned(vec![running.clone(), adds("b", 3.0 * GIB, 3.0 * GIB)], &c), close(6.0 * GIB));
    let large = adds("b", 17.0 * GIB, 17.0 * GIB);
    let w = warned(vec![running, large], &cache(85.0 * GIB, limit(100.0, false)));
    assert_eq!(w.map(|w| (w.kind, w.bytes)), Some((QueueWarningKind::Over, 20.0 * GIB)));
    let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..adds("s", 20.0 * GIB, 20.0 * GIB) };
    assert_eq!(warned(vec![scan], &c), None);
}

#[test]
fn knows_only_big_without_a_byte_limit_and_says_when_the_cache_is_off() {
    let big = warn(QueueWarningKind::Big, 80.0 * GIB, None, Some("wuwa"));
    assert_eq!(warned(vec![adds("wuwa", 80.0 * GIB, 80.0 * GIB)], &cache(GIB, unlimited())), big);
    assert_eq!(warned(vec![adds("a", 15.0 * GIB, 15.0 * GIB)], &cache(GIB, None)), None);
    assert_eq!(
        warned(vec![adds("a", GIB, GIB)], &cache(GIB, off())),
        warn(QueueWarningKind::CacheOff, 0.0, None, None)
    );
    assert_eq!(warned(Vec::new(), &cache(GIB, off())), None);
}

#[test]
fn a_big_nvidia_compile_says_when_half_its_cache_and_the_game_wont_fit_in_ram() {
    let kind = |grows: f64, whole: f64, vendor, ram_gb| {
        let queued = queue(vec![adds("wuwa", grows, whole)]);
        let found = queue_cache_warning(&queued, &cache(GIB, unlimited()));
        with_game_memory(found, &queued, vendor, ram_gb).map(|warning| warning.kind)
    };
    let nvidia = Some(ShaderVendor::Nvidia);
    assert_eq!(kind(20.0 * GIB, 32.0 * GIB, nvidia, 32.0), Some(QueueWarningKind::BigRam), "16 + 16 GiB > 28.8 GiB");
    assert_eq!(kind(20.0 * GIB, 20.0 * GIB, nvidia, 64.0), Some(QueueWarningKind::Big), "26 GiB fits");
    assert_eq!(kind(20.0 * GIB, 32.0 * GIB, Some(ShaderVendor::Amd), 32.0), Some(QueueWarningKind::Big));
    assert_eq!(kind(20.0 * GIB, 32.0 * GIB, nvidia, 0.0), Some(QueueWarningKind::Big), "RAM unknown");
    assert_eq!(kind(15.0 * GIB, 32.0 * GIB, nvidia, 16.0), None, "only where the big warning shows");
    assert_eq!(QueueWarningKind::BigRam.as_str(), "bigRam");
}

#[test]
fn on_amd_names_each_game_and_the_overshoot_once_the_queue_passes_the_room_left() {
    let room = 4.0 * GIB;
    let used = 16.0 * GIB - room;
    assert_eq!(warned(vec![capped("a", 3.0 * GIB), capped("b", GIB)], &amd(used)), None);
    let dx11 = vec![capped("a", 3.0 * GIB), capped("b", GIB), adds("d", 8.0 * GIB, 8.0 * GIB)];
    assert_eq!(warned(dx11, &amd(used)), None);
    let over = vec![capped("a", 3.0 * GIB), capped("b", GIB + 1.0), capped("c", 0.0), adds("d", GIB, GIB)];
    let games =
        vec![GameBytes { game_id: "a".into(), bytes: 3.0 * GIB }, GameBytes { game_id: "b".into(), bytes: GIB + 1.0 }];
    let expected = QueueCacheWarning {
        limit: Some(room),
        over: Some(1.0),
        games,
        ..QueueCacheWarning::of(QueueWarningKind::AmdOver, 4.0 * GIB + 1.0)
    };
    assert_eq!(warned(over, &amd(used)), Some(expected));
    let full = warned(vec![capped("a", GIB)], &amd(20.0 * GIB));
    assert_eq!(full.map(|w| (w.kind, w.limit, w.over)), Some((QueueWarningKind::AmdOver, Some(0.0), Some(GIB))));
    let big = warn(QueueWarningKind::AmdBig, 17.0 * GIB, Some(16.0 * GIB), Some("w"));
    assert_eq!(warned(vec![capped("w", 17.0 * GIB)], &amd(0.0)), big);
    assert_eq!(warned(vec![capped("w", 16.0 * GIB)], &amd(0.0)), None);
    assert_eq!(warned(vec![adds("w", 17.0 * GIB, 17.0 * GIB)], &amd(0.0)), None);
    assert_eq!(warned(Vec::new(), &amd(used)), None);
}

#[test]
fn on_intel_warns_about_the_game_whose_shaders_come_to_more_than_its_share_and_about_nothing_else() {
    assert_eq!(warned(vec![adds("a", 100.0 * MIB, 400.0 * MIB)], &intel(90.0 * GIB)), None);
    assert_eq!(warned(vec![adds("a", 100.0 * MIB, 512.0 * MIB)], &intel(0.0)), None);
    let both = vec![
        adds("a", 100.0 * MIB, 600.0 * MIB),
        adds("b", 50.0 * MIB, 900.0 * MIB),
        adds("c", 10.0 * MIB, 700.0 * MIB),
    ];
    let b = warn(QueueWarningKind::GameTooBig, 900.0 * MIB, Some(512.0 * MIB), Some("b"));
    assert_eq!(warned(both, &intel(0.0)), b);
    assert_eq!(warned(vec![adds("done", 0.0, 900.0 * MIB)], &intel(0.0)), None);
    let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..adds("s", 0.0, 900.0 * MIB) };
    assert_eq!(warned(vec![scan], &intel(0.0)), None);
    assert_eq!(kind_of(vec![adds("huge", 20.0 * GIB, 20.0 * GIB)], &intel(0.0)), Some(QueueWarningKind::GameTooBig));
    assert_eq!(warned(vec![capped("a", 100.0 * MIB)], &intel(0.0)), None);
    assert_eq!(QueueWarningKind::GameTooBig.as_str(), "gameTooBig");
}

// ------------ Recordings ------------

#[test]
fn names_the_recording_limits_as_the_round_sizes_they_are() {
    let named: Vec<String> = RECORD_LIMITS_MB.iter().filter(|mb| **mb > 0.0).map(|mb| record_limit_text(*mb)).collect();
    assert_eq!(named, ["256 MB", "512 MB", "1 GB", "2 GB", "4 GB", "8 GB"]);
    assert_eq!(record_limit_text(1536.0), "1.5 GB");
    assert_eq!(record_limit_text(100.0), "100 MB");
}

#[test]
fn a_recording_limit_is_reached_once_the_recording_is_as_large_as_it_without_what_was_set_aside() {
    let at =
        |bytes: f64, aside: f64| ShaderGameStatus { recording_bytes: bytes, recording_aside_bytes: aside, ..game() };
    assert!(record_limit_reached(&at(1024.0 * MIB, 0.0), 1024.0));
    assert!(!record_limit_reached(&at(1024.0 * MIB - 1.0, 0.0), 1024.0));
    assert!(!record_limit_reached(&at(90_000.0 * MIB, 0.0), 0.0));
    assert!(!record_limit_reached(&at(1200.0 * MIB, 900.0 * MIB), 1024.0));
    assert!(record_limit_reached(&at(1924.0 * MIB, 900.0 * MIB), 1024.0));
}

// ------------ Sharing Status ------------

const NOW: f64 = 1_700_000_000_000.0;
const MIN: f64 = 60_000.0;

fn cloud(state: CloudState) -> CloudStatus {
    CloudStatus { state, retry_at_ms: None, have: 12.0, uploading: false, error: None }
}

fn retry(state: CloudState, retry_at_ms: Option<f64>) -> CloudStatus {
    CloudStatus { retry_at_ms, ..cloud(state) }
}

fn said(c: &CloudStatus) -> String {
    let line = cloud_line(c, NOW);
    tv(line.key, &line.vars)
}

#[test]
fn just_says_it_is_synced() {
    assert_eq!(cloud_line(&cloud(CloudState::Synced), NOW), CloudLine::plain(ShaderTone::Good, "shaders.cloud.synced"));
    assert_eq!(said(&CloudStatus { have: 2197.0, ..cloud(CloudState::Synced) }), "Synced with peebify.net");
}

#[test]
fn counts_only_the_shared_shaders_this_pc_has_when_offline() {
    let offline = CloudStatus { have: 3.0, ..retry(CloudState::Offline, Some(NOW + 5.0 * MIN)) };
    assert!(said(&offline).contains("Using the 3 shared shaders"));
}

#[test]
fn shows_a_check_that_is_running_as_busy_and_says_when_it_sends_this_pcs_recording() {
    assert_eq!(
        cloud_line(&cloud(CloudState::Checking), NOW),
        CloudLine::plain(ShaderTone::Busy, "shaders.cloud.checking")
    );
    let sending = CloudStatus { uploading: true, ..cloud(CloudState::Checking) };
    assert_eq!(cloud_line(&sending, NOW), CloudLine::plain(ShaderTone::Busy, "shaders.cloud.uploading"));
    assert_eq!(said(&sending), "Sending your recorded shaders to peebify.net…");
}

#[test]
fn tells_a_pause_by_peebify_net_from_sharing_the_player_switched_off() {
    let paused = cloud(CloudState::Paused);
    assert_eq!(cloud_line(&paused, NOW), CloudLine::plain(ShaderTone::Idle, "shaders.cloud.paused"));
    assert_eq!(said(&paused), "peebify.net has paused shader sharing.");
    assert!(!offers_check_now(&paused) && !offers_check_now(&cloud(CloudState::Off)));
}

#[test]
fn offers_a_check_now_only_when_nothing_is_checking_or_holding_peebify_off() {
    for state in [CloudState::Synced, CloudState::Offline, CloudState::Error] {
        assert!(offers_check_now(&cloud(state)), "{state:?}");
    }
    for state in [CloudState::Checking, CloudState::Waiting, CloudState::Unavailable] {
        assert!(!offers_check_now(&cloud(state)), "{state:?}");
    }
    assert!(!offers_check_now(&CloudStatus { uploading: true, ..cloud(CloudState::Checking) }));
}

#[test]
fn shows_sharing_only_when_it_is_in_trouble() {
    let trouble =
        [CloudState::Offline, CloudState::Error, CloudState::Paused, CloudState::Waiting, CloudState::Unavailable];
    for state in trouble {
        assert!(sharing_trouble(&cloud(state)), "{state:?}");
    }
    for state in [CloudState::Synced, CloudState::Checking, CloudState::Off] {
        assert!(!sharing_trouble(&cloud(state)), "{state:?}");
    }
}

#[test]
fn stays_calm_offline_with_the_shaders_still_in_use_and_when_it_checks_again() {
    let offline = retry(CloudState::Offline, Some(NOW + 5.0 * MIN));
    assert_eq!(cloud_line(&offline, NOW).tone, ShaderTone::Idle);
    assert_eq!(
        said(&offline),
        "peebify.net is offline right now. Using the 12 shared shaders you already have; checking again in about 5 min."
    );
    assert!(said(&retry(CloudState::Offline, Some(NOW + 90.0 * MIN))).contains("in about 1 h 30 min"));
    assert!(said(&retry(CloudState::Offline, Some(NOW - MIN))).contains("in about 1 min"));
    assert!(said(&retry(CloudState::Offline, None)).contains("in about 5 min"));
    let empty = CloudStatus { have: 0.0, ..offline };
    assert_eq!(cloud_line(&empty, NOW).key, "shaders.cloud.offlineEmpty");
}

#[test]
fn names_a_server_without_sharing_and_sharing_that_is_switched_off() {
    let unavailable = cloud_line(&cloud(CloudState::Unavailable), NOW);
    assert_eq!(unavailable, CloudLine::plain(ShaderTone::Idle, "shaders.cloud.unavailable"));
    assert_eq!(cloud_line(&cloud(CloudState::Off), NOW), CloudLine::plain(ShaderTone::Idle, "shaders.cloud.off"));
}

#[test]
fn stays_calm_while_peebify_net_asks_for_a_wait_with_when_it_checks_again() {
    let waiting = retry(CloudState::Waiting, Some(NOW + 45.0 * MIN));
    assert_eq!(cloud_line(&waiting, NOW).tone, ShaderTone::Idle);
    assert_eq!(said(&waiting), "peebify.net asked Peebify to wait. Checking again in about 45 min.");
    assert!(said(&retry(CloudState::Waiting, Some(NOW + 12.0 * 60.0 * MIN))).contains("in about 12 h"));
    assert!(said(&retry(CloudState::Waiting, None)).contains("in about 1 min"));
}

#[test]
fn gives_the_error_without_a_doubled_full_stop_or_a_plain_line_without_one() {
    let error = |text: &str| CloudStatus { error: Some(text.into()), ..cloud(CloudState::Error) };
    assert_eq!(said(&error("bad gateway.")), "Couldn't check peebify.net: bad gateway. Trying again soon.");
    assert_eq!(cloud_line(&error("  "), NOW), CloudLine::plain(ShaderTone::Warn, "shaders.cloud.errorUnknown"));
}

fn values(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
}

#[test]
fn names_sharing_whenever_this_pcs_own_upload_setting_is_on() {
    let on = [("shaderPrecompile", "true"), ("shaderShareUpload", "true")];
    assert_eq!(record_consent_key(&values(&on), None), "shaders.record.confirmMessage");
    let local = [("shaderPrecompile", "true"), ("shaderShareUpload", "false")];
    assert_eq!(record_consent_key(&values(&local), None), "shaders.record.confirmMessageLocal");
    let master_off = [("shaderPrecompile", "false"), ("shaderShareUpload", "true")];
    assert_eq!(record_consent_key(&values(&master_off), None), "shaders.record.confirmMessageLocal");
}

#[test]
fn calls_sharing_off_only_when_this_pcs_own_download_setting_or_the_master_switch_is_off() {
    assert!(shares_download(&values(&[("shaderPrecompile", "true"), ("shaderShareDownload", "true")])));
    assert!(!shares_download(&values(&[("shaderPrecompile", "true"), ("shaderShareDownload", "false")])));
    assert!(!shares_download(&values(&[("shaderPrecompile", "false"), ("shaderShareDownload", "true")])));
    assert!(shares_download(&HashMap::new()));
}

#[test]
fn describes_sharing_on_an_intel_pc_as_keeping_its_recordings_here() {
    assert_eq!(share_upload_key(Some(ShaderVendor::Intel)), "shaders.options.shareUpload.descriptionIntel");
    let intel = t(share_upload_key(Some(ShaderVendor::Intel)));
    assert!(intel.contains("Intel") && !intel.contains("without your name"));
    for vendor in [Some(ShaderVendor::Nvidia), Some(ShaderVendor::Amd), Some(ShaderVendor::Other), None] {
        assert_eq!(share_upload_key(vendor), "shaders.options.shareUpload.description");
    }
}

#[test]
fn tells_an_intel_pc_its_recordings_stay_on_it_and_leaves_the_sharing_clause_out_of_the_local_message() {
    let on = values(&[("shaderPrecompile", "true"), ("shaderShareUpload", "true")]);
    let local = values(&[("shaderPrecompile", "true"), ("shaderShareUpload", "false")]);
    assert_eq!(record_consent_key(&on, Some(ShaderVendor::Intel)), "shaders.record.confirmMessageIntel");
    assert_eq!(record_consent_key(&local, Some(ShaderVendor::Intel)), "shaders.record.confirmMessageIntel");
    assert_eq!(record_consent_key(&on, Some(ShaderVendor::Nvidia)), "shaders.record.confirmMessage");
    assert_eq!(record_consent_key(&on, Some(ShaderVendor::Amd)), "shaders.record.confirmMessage");
    let game = [("game", Arg::Text("Brown Dust 2".into()))];
    let intel = tv(record_consent_key(&on, Some(ShaderVendor::Intel)), &game);
    assert!(intel.contains("stay on this PC") && !intel.contains("shares them with other"));
    assert!(tv(record_consent_key(&on, None), &game).contains("shares them with other"));
    assert!(!tv(record_consent_key(&local, None), &game).contains("shares them with other"));
}
