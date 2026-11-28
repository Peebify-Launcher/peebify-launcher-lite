// ------------ Install, Repair and Clean-up Engine Tests ------------
// Error wording and failure kinds, disk space and headroom, and mirror routing and failover.

use crate::backend::downloads::manifest::Publisher;
use crate::backend::games::{bd2, bluepoch, hypergryph, sophon, yostar};
use super::*;

#[test]
fn raw_transfer_errors_reach_the_user_as_plain_advice() {
    let http =
        user_facing_error("HTTP Error: 404 Not Found for URL https://cdn.example.com/a.pak")
            .unwrap();
    assert!(http.contains("HTTP 404"), "{http}");
    assert!(!http.contains("cdn.example.com"), "{http}");
    let short = user_facing_error("HTTP 404 for https://x/y").unwrap();
    assert!(short.contains("HTTP 404"), "{short}");
    assert!(!short.contains("https://x/y"), "{short}");
    let network = user_facing_error("Stream error: error decoding response body").unwrap();
    assert!(network.contains("press Retry"), "{network}");
    assert_eq!(
        user_facing_error(
            "a.pak is in use and could not be replaced. Close PGR and press Update again. (Finalize error for a.pak: Could not replace a.pak. Is the game running? [os:32])"
        ),
        None
    );
    assert_eq!(user_facing_error("Validation failed: 2 file(s) are still corrupt."), None);
    for text in [http, short, network] {
        assert!(!text.contains(" \u{2014} ") && !text.contains(" \u{2013} ") && !text.contains(" - "));
    }
}

#[test]
fn a_host_outage_is_passed_on_as_it_is_and_never_read_as_a_network_blip() {
    let message = peebify_transfer::files::host_unreachable_message("cdn.example.com");
    assert_ne!(
        crate::backend::system::fs_util::classify(&message),
        crate::backend::system::fs_util::FailureKind::Network
    );
    assert_eq!(user_facing_error(&message), None);
}

#[test]
fn a_full_disk_is_recognized_from_the_os_and_from_the_space_check() {
    use crate::backend::system::fs_util::is_disk_full;
    assert!(is_disk_full(
        "Not enough disk space in D:\\Games. This needs about 3.0 GB free but only 1.0 GB is available. Free up space and try again."
    ));
    assert!(is_disk_full("Write error: x (os error 112)"));
    assert!(!is_disk_full("range request failed: connection reset"));
}

#[test]
fn replaced_files_count_their_growth_and_the_copies_waiting_beside_their_parts() {
    let gib = 1u64 << 30;
    let mib = 1u64 << 20;
    let cap = peebify_transfer::ledger::CHECKPOINT_BYTES;
    let paks: Vec<(u64, u64)> = (0..10).map(|_| (2 * gib, 2 * gib - 100 * mib)).collect();
    let needed = replacement_bytes(&paks, 4, cap);
    let growth = 10 * 100 * mib;
    let in_flight = 4 * (2 * gib - 100 * mib);
    assert_eq!(needed, growth + in_flight + cap);
    assert!(needed < 20 * gib);

    assert_eq!(replacement_bytes(&[(gib, 0), (10 * mib, 0)], 24, cap), gib + 10 * mib);
    assert_eq!(replacement_bytes(&[(10 * mib, 50 * mib)], 24, cap), 10 * mib);

    let small: Vec<(u64, u64)> = (0..40).map(|_| (mib, mib)).collect();
    assert_eq!(replacement_bytes(&small, 24, cap), 40 * mib);
    assert_eq!(replacement_bytes(&[], 24, cap), 0);

    let hashed = [(10u64 << 30, 10u64 << 30), (10 << 30, 10 << 30)];
    assert_eq!(replacement_bytes(&hashed, 1, 0), 10 << 30);
    assert_eq!(replacement_bytes(&hashed, 24, 0), 20 << 30);
    assert_eq!(replacement_bytes(&[(500, 0)], 24, 0), 500);
    assert_eq!(replacement_bytes(&[(500, 200)], 24, 0), 300 + 200);
    assert_eq!(replacement_bytes(&[(100, 400)], 24, 0), 100);

    assert_eq!(replacement_bytes(&[(12, 0), (12, 4), (12, 12)], 0, 0), 20);
}

#[test]
fn nothing_to_write_needs_nothing() {
    assert_eq!(required_free_bytes(0, 2.1, HEADROOM_INSTALL), 0);
}

#[test]
fn small_writes_use_the_headroom_floor() {
    let gib = 1u64 << 30;
    assert_eq!(required_free_bytes(gib, 1.0, HEADROOM_INSTALL), gib + HEADROOM_INSTALL);
}

#[test]
fn large_writes_scale_the_headroom() {
    let write = 100u64 << 30;
    assert_eq!(
        required_free_bytes(write, SPLIT_ARCHIVE_MULTIPLIER, HEADROOM_INSTALL),
        (write as f64 * SPLIT_ARCHIVE_MULTIPLIER) as u64 + write / 20
    );
}

#[test]
fn rebase_moves_a_url_onto_another_mirror() {
    let bases: Vec<String> = vec!["https://a.example.com/game".into(), "https://b.example.com/game".into()];
    assert_eq!(
        mirror_rebase("https://a.example.com/game/data/x.pak", &bases, "https://b.example.com/game").as_deref(),
        Some("https://b.example.com/game/data/x.pak")
    );
    assert_eq!(mirror_rebase("https://a.example.com/gamex/x.pak", &bases, "https://b.example.com/game"), None);
    assert_eq!(mirror_rebase("https://other.example.com/game/x", &bases, "https://b.example.com/game"), None);
    assert!(mirror_covers("https://b.example.com/game/x", &bases));
    assert!(!mirror_covers("https://b.example.com/gamex", &bases));
}

#[test]
fn rebase_prefers_the_longest_base() {
    let bases: Vec<String> = vec!["https://a.example.com".into(), "https://a.example.com/deep".into()];
    assert_eq!(
        mirror_rebase("https://a.example.com/deep/f", &bases, "https://b.example.com/x").as_deref(),
        Some("https://b.example.com/x/f")
    );
}

#[test]
fn a_mirror_set_routes_to_the_active_server_and_moves_on_when_one_fails() {
    let moved = |switch: Switch| !matches!(switch, Switch::Stuck);
    let mirrors = MirrorSet::new(
        vec!["https://a.example.com/game".into(), "https://b.example.com/game".into()],
        Some(1),
    );
    assert_eq!(mirrors.route("https://a.example.com/game/x.pak"), "https://b.example.com/game/x.pak");
    assert_eq!(mirrors.route("https://other.example.com/x.pak"), "https://other.example.com/x.pak");

    assert!(moved(mirrors.switch_from("https://b.example.com/game/x.pak")));
    assert_eq!(mirrors.epoch(), 1);
    assert_eq!(mirrors.route("https://a.example.com/game/x.pak"), "https://a.example.com/game/x.pak");
    assert!(moved(mirrors.switch_from("https://b.example.com/game/y.pak")), "already moved off b");
    assert!(!moved(mirrors.switch_from("https://a.example.com/game/x.pak")), "every server failed");
    assert!(!moved(mirrors.switch_from("https://other.example.com/x.pak")));

    let publisher_only = MirrorSet::new(vec!["https://a.example.com/pkg".into()], Some(0));
    assert_eq!(publisher_only.route("https://a.example.com/pkg/full.zip"), "https://a.example.com/pkg/full.zip");
    assert!(!moved(publisher_only.switch_from("https://a.example.com/pkg/full.zip")));

    let untouched = MirrorSet::new(vec!["https://a.example.com/game".into()], None);
    assert_eq!(untouched.route("https://a.example.com/game/x.pak"), "https://a.example.com/game/x.pak");
}

const GIB: u64 = 1 << 30;

fn required(game: impl Publisher, download: u64, install: u64) -> u64 {
    let (write_bytes, multiplier) = game.write_space(download, install);
    required_free_bytes(write_bytes, multiplier, HEADROOM_INSTALL)
}

#[test]
fn each_kind_of_install_needs_room_for_what_it_writes() {
    let archives = (50 * GIB) as f64 * SPLIT_ARCHIVE_MULTIPLIER;
    let archives = archives as u64 + (50 * GIB / 20).max(HEADROOM_INSTALL);
    assert_eq!(required(hypergryph::Hypergryph, 50 * GIB, 0), archives);
    assert_eq!(required(bluepoch::Bluepoch, 50 * GIB, 60 * GIB), archives);
    assert_eq!(required(hypergryph::Hypergryph, 50 * GIB, 60 * GIB), 110 * GIB + (110 * GIB / 20).max(HEADROOM_INSTALL));
    assert_eq!(required(bd2::Bd2::default(), 4 * GIB, 6 * GIB), 10 * GIB + HEADROOM_INSTALL);
    assert_eq!(required(sophon::Sophon, 20 * GIB, 30 * GIB), 30 * GIB + HEADROOM_INSTALL);
    assert_eq!(required(yostar::Yostar, 30 * GIB, 0), 30 * GIB + HEADROOM_INSTALL);
    assert_eq!(required(yostar::Yostar, 0, 0), 0, "unknown sizes need nothing");
}

#[test]
fn only_client_errors_are_permanent_for_a_transfer() {
    let status = http::permanent_client_status;
    for code in [403, 404, 410] {
        assert_eq!(status(&format!("HTTP {code} for https://cdn/x.pak")), Some(code));
    }
    for transient in ["HTTP 408 for https://cdn/x.pak", "HTTP 429 for https://cdn/x.pak", "HTTP 503 for https://cdn/x.pak", "HTTP 206 for https://cdn/x.pak"] {
        assert_eq!(status(transient), None, "{transient}");
    }
    let refused = "The server could not continue a.pak from where it stopped, so it starts over.";
    for other in ["Request error: timed out", "failed verification after re-download (got a, expected b)", "Write error: HTTP 404", refused] {
        assert_eq!(status(other), None, "{other}");
    }
    assert_eq!(
        crate::backend::system::fs_util::classify(refused),
        crate::backend::system::fs_util::FailureKind::Other
    );
    assert!(status("HTTP Error: 404 for URL https://cdn/a.pak").is_some());
}

#[test]
fn a_download_whose_bytes_are_all_in_but_still_hashing_shows_as_checking_with_no_speed() {
    let app = App::new();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let log = Arc::clone(&seen);
    app.subscribe(move |event| {
        if let Some(job) = event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "pgr")) {
            log.lock().push(job.clone());
        }
    });
    let latest = || seen.lock().last().cloned().unwrap();
    for kind in [JobKind::Install, JobKind::Repair] {
        let core = JobCore::new(app.clone(), kind, game_profiles::profile("pgr"));
        let tracker = &core.tracker;
        tracker.begin("downloading", 1000.0, 1, Some([("a.pak".to_string(), 1000.0)].into()));
        tracker.queue_read_back(800);
        tracker.add_bytes("a.pak", 600);
        tracker.add_network(600);
        core.report_transfer();
        assert_eq!(latest()["phase"], core.transfer_phase().as_str(), "bytes are still coming");

        tracker.add_bytes("a.pak", 400);
        tracker.read_back(200);
        core.report_transfer();
        let job = latest();
        assert_eq!((job["speed"].as_f64(), job["networkSpeed"].as_f64()), (Some(0.0), Some(0.0)));
        match kind {
            JobKind::Repair => assert_eq!(job["phase"], "repairing", "a repair stays on its replace stage"),
            _ => assert_eq!((job["phase"].as_str(), job["percent"].as_f64()), (Some("verifying"), Some(READ_BACK_SHARE / 4.0))),
        }

        core.gate.pause();
        core.publish(Phase::Downloading, json!({ "status": status::PAUSED }));
        assert_eq!((latest()["phase"].as_str(), latest()["paused"].as_bool()), (Some(job["phase"].as_str().unwrap()), Some(true)));
        core.gate.resume();

        tracker.read_back(600);
        core.report_transfer();
        if kind == JobKind::Install {
            assert_eq!((latest()["phase"].as_str(), latest()["percent"].as_f64()), (Some("verifying"), Some(READ_BACK_SHARE)));
        }
        core.publish(Phase::Cancelled, json!({ "status": status::CANCELLED }));
    }
}

#[test]
fn patching_shows_its_own_phase_with_no_speed_and_stays_put_while_paused() {
    let app = App::new();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let log = Arc::clone(&seen);
    app.subscribe(move |event| {
        if let Some(job) = event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "hsr")) {
            log.lock().push(job.clone());
        }
    });
    let latest = || seen.lock().last().cloned().unwrap();
    let core = JobCore::new(app.clone(), JobKind::Install, game_profiles::profile("hsr"));
    core.tracker.begin("patching", 400.0, 2, None);
    core.tracker.update_validation_progress(100.0);
    core.report_patching();
    let job = latest();
    assert_eq!((job["phase"].as_str(), job["percent"].as_f64()), (Some("patching"), Some(25.0)));
    assert_eq!((job["speed"].as_f64(), job["networkSpeed"].as_f64(), job["etaSecs"].as_f64()), (Some(0.0), Some(0.0), Some(0.0)));

    core.gate.pause();
    core.send_progress(Phase::Downloading, status::PAUSED, json!({}));
    assert_eq!((latest()["phase"].as_str(), latest()["paused"].as_bool()), (Some("patching"), Some(true)));
    core.gate.resume();
    core.send_progress(Update::new(Phase::Downloading).resumed(), &core.transfer_status(), json!({}));
    assert_eq!((latest()["phase"].as_str(), latest()["paused"].as_bool()), (Some("patching"), Some(false)));

    let done = json!({ "percentage": 100, "freedBytes": 4096, "freedFiles": 3, "unknownBytes": 10, "unknownFiles": 1 });
    core.send_progress(Phase::Done, status::COMPLETED, done);
    let ended = seen.lock().iter().rev().find(|job| job["phase"] == "done").cloned().unwrap();
    assert_eq!((ended["freedBytes"].as_f64(), ended["freedFiles"].as_f64()), (Some(4096.0), Some(3.0)));
    assert_eq!((ended["unknownBytes"].as_f64(), ended["unknownFiles"].as_f64()), (Some(10.0), Some(1.0)));
    assert_eq!(job["freedBytes"].as_f64(), Some(0.0), "a job that is still running has freed nothing yet");
}

#[test]
fn the_rounds_of_a_patched_update_report_one_download_stage() {
    let app = App::new();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let log = Arc::clone(&seen);
    app.subscribe(move |event| {
        if let Some(job) = event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "hsr")) {
            log.lock().push(job.clone());
        }
    });
    let latest = || {
        let job = seen.lock().last().cloned().unwrap();
        (job["phase"].as_str().unwrap().to_string(), job["percent"].as_f64().unwrap())
    };
    let at = |phase: &str, percent: f64| (phase.to_string(), percent);
    let core = JobCore::new(app.clone(), JobKind::Install, game_profiles::profile("hsr"));

    core.stage_round(Some(20.0));
    core.tracker.begin("downloading", 1000.0, 1, Some([("p".to_string(), 1000.0)].into()));
    core.tracker.queue_read_back(1000);
    core.tracker.add_bytes("p", 500);
    core.report_transfer();
    assert_eq!(latest(), at("downloading", 10.0));
    core.tracker.add_bytes("p", 500);
    core.report_transfer();
    assert_eq!(latest(), at("downloading", 20.0), "fetched patches are checked inside the download stage");
    assert_eq!(seen.lock().last().unwrap()["speed"].as_f64(), Some(0.0));

    core.stage_round(Some(60.0));
    core.tracker.begin("patching", 400.0, 2, None);
    core.tracker.update_validation_progress(100.0);
    core.report_patching();
    assert_eq!(latest(), at("patching", 30.0));
    core.gate.pause();
    core.send_progress(Phase::Downloading, status::PAUSED, json!({}));
    assert_eq!(latest(), at("patching", 30.0), "a pause leaves the bar where it stood");
    core.gate.resume();
    core.send_progress(Update::new(Phase::Downloading).resumed(), &core.transfer_status(), json!({}));
    assert_eq!(latest(), at("patching", 30.0));

    core.stage_round(Some(100.0));
    core.report_transfer();
    assert_eq!(latest(), at("downloading", 30.0), "the last round starts where the bar stood, not at its end");
    core.tracker.begin("downloading", 200.0, 1, Some([("c".to_string(), 200.0)].into()));
    core.tracker.queue_read_back(200);
    core.tracker.add_bytes("c", 100);
    core.report_transfer();
    assert_eq!(latest(), at("downloading", 65.0));
    core.tracker.add_bytes("c", 100);
    core.report_transfer();
    assert_eq!(latest().0, "verifying", "the read-back after the last round is the verify stage");

    core.stage_round(None);
    let plain = JobCore::new(app.clone(), JobKind::Install, game_profiles::profile("hsr"));
    plain.tracker.begin("downloading", 100.0, 1, Some([("f".to_string(), 100.0)].into()));
    plain.tracker.add_bytes("f", 40);
    plain.report_transfer();
    assert_eq!(latest(), at("downloading", 40.0), "a job with one round reports that round as it is");
}

#[test]
fn checksum_failures_classify_as_validation() {
    assert_eq!(
        crate::backend::system::fs_util::classify(
            "failed verification after re-download (got a, expected b)"
        ),
        crate::backend::system::fs_util::FailureKind::Validation
    );
}
