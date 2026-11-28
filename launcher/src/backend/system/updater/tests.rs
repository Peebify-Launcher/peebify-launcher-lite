// ------------ Launcher Updates Tests ------------
// Releases and versions read from GitHub, which update installs and when, the update settings, signatures against
// the release key, and the hosts a download may reach.

use std::path::Path;
use super::*;
use super::install::{boot_action_hides_window, read_attempts, record_attempt, setup_args};
use super::download::{allowed, backoff_until};

fn asset(name: &str) -> GhAsset {
    GhAsset {
        name: name.into(),
        size: 1234,
        browser_download_url: format!(
            "https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/download/v/{name}"
        ),
        digest: None,
    }
}

fn gh(tag: &str, prerelease: bool, names: &[&str]) -> GhRelease {
    GhRelease {
        tag_name: tag.into(),
        draft: false,
        prerelease,
        html_url: format!("https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/tag/{tag}"),
        assets: names.iter().map(|name| asset(name)).collect(),
    }
}

fn release(version: &str) -> Release {
    Release {
        version: version.into(),
        page: RELEASES_PAGE.into(),
        setup_name: format!("Peebify-Launcher-Lite-Setup-{version}.exe"),
        setup_url: String::new(),
        size: 1,
        sha256_hex: None,
        sig_url: None,
    }
}

#[test]
fn the_version_comes_from_the_tag() {
    assert_eq!(version_of_tag("v5.3.3").as_deref(), Some("5.3.3"));
    assert_eq!(version_of_tag("5.3.3").as_deref(), Some("5.3.3"));
    assert_eq!(version_of_tag(" V5.4.0-beta.2 ").as_deref(), Some("5.4.0-beta.2"));
    for bad in ["latest", "v5.3", "vv5.3.3", "", "release-5.3.3"] {
        assert_eq!(version_of_tag(bad), None, "{bad}");
    }
}

#[test]
fn the_setup_and_its_signature_are_picked_by_name_whatever_number_the_setup_carries() {
    let misnamed = gh("v5.2.1", false, &["notes.txt", "Peebify-Launcher-Lite-Setup-5.1.2.exe"]);
    let picked = release_of(&misnamed).unwrap();
    assert_eq!(
        (picked.version.as_str(), picked.setup_name.as_str()),
        ("5.2.1", "Peebify-Launcher-Lite-Setup-5.1.2.exe")
    );
    assert_eq!(picked.sig_url, None, "no .sig asset, so the release counts as unsigned");

    let signed = gh(
        "v5.3.3",
        false,
        &["Peebify-Launcher-Lite-Setup-5.3.3.exe.sig", "Peebify-Launcher-Lite-Setup-5.3.3.exe", "other.sig"],
    );
    let picked = release_of(&signed).unwrap();
    assert!(picked
        .sig_url
        .as_deref()
        .is_some_and(|url| url.ends_with("Peebify-Launcher-Lite-Setup-5.3.3.exe.sig")));

    let two = gh(
        "v5.3.3",
        true,
        &[
            "Peebify-Launcher-Lite-Setup-old.exe",
            "Peebify-Launcher-Lite-Setup-5.3.3.exe",
            "Peebify-Launcher-Lite-Setup-5.3.3.exe.sig",
        ],
    );
    assert!(release_of(&two).is_none(), "a pre-release is never offered");
    let two = GhRelease { prerelease: false, ..two };
    assert_eq!(release_of(&two).unwrap().setup_name, "Peebify-Launcher-Lite-Setup-5.3.3.exe");

    for names in [
        &["Peebify-Launcher-Setup-5.3.3.exe"][..],
        &["Peebify-Launcher-Lite-Setup-.exe"],
        &["Peebify-Launcher-Lite-Setup-5 3.exe"],
        &["Peebify-Launcher-Lite-Setup-5.3.3.zip"],
    ] {
        assert!(release_of(&gh("v5.3.3", false, names)).is_none(), "{names:?}");
    }
    assert!(release_of(&gh("nightly", false, &["Peebify-Launcher-Lite-Setup-5.3.3.exe"])).is_none());
    let draft = GhRelease { draft: true, ..gh("v5.3.3", false, &["Peebify-Launcher-Lite-Setup-5.3.3.exe"]) };
    assert!(release_of(&draft).is_none());
}

#[test]
fn github_digests_and_pages_are_read_only_when_well_formed() {
    let hex = "ab".repeat(32);
    assert_eq!(sha256_of_digest(&format!("sha256:{}", hex.to_uppercase())), Some(hex.clone()));
    assert_eq!(sha256_of_digest(&format!("sha512:{hex}")), None);
    assert_eq!(sha256_of_digest("sha256:abc"), None);
    let mut odd = gh("v5.3.3", false, &["Peebify-Launcher-Lite-Setup-5.3.3.exe"]);
    odd.html_url = "https://evil.example/releases".into();
    assert_eq!(release_of(&odd).unwrap().page, RELEASES_PAGE);
}

#[test]
fn the_latest_release_is_read_and_older_ones_are_offered_only_as_allowed_rollbacks() {
    assert_eq!(feed_url(), format!("{RELEASES_API}/latest"));
    let body = serde_json::to_vec(&json!({ "tag_name": "v5.3.3", "prerelease": true, "assets": [] })).unwrap();
    assert_eq!(parse_feed(&body).unwrap(), None);
    assert!(parse_feed(b"[]").is_err());
    assert_eq!(compare_versions("5.3.3", "5.3.2"), VersionOrder::RemoteNewer);
    assert_eq!(compare_versions("5.2.1", "5.3.2"), VersionOrder::RemoteOlder);
    assert_eq!(compare_versions("5.3.2", "5.3.2"), VersionOrder::Same);
    assert_eq!(compare_versions("nightly", "5.3.2"), VersionOrder::Same);
    assert!(offerable(VersionOrder::RemoteNewer, false));
    assert!(offerable(VersionOrder::RemoteOlder, true));
    assert!(!offerable(VersionOrder::RemoteOlder, false));
    assert!(!offerable(VersionOrder::Same, true));
}

#[test]
fn an_automatic_update_only_installs_a_newer_build() {
    assert!(auto_order_allowed(true, VersionOrder::RemoteNewer));
    assert!(!auto_order_allowed(true, VersionOrder::Same));
    assert!(!auto_order_allowed(true, VersionOrder::RemoteOlder));
    assert!(auto_order_allowed(false, VersionOrder::RemoteOlder));
}

#[test]
fn an_update_found_at_start_installs_at_once_only_with_automatic_updates_and_nothing_running() {
    let newer = VersionOrder::RemoteNewer;
    assert_eq!(found_update(true, true, newer, None), FoundUpdate::InstallNow);
    assert_eq!(found_update(false, true, newer, None), FoundUpdate::Offer, "already open, the countdown asks");
    assert_eq!(found_update(true, false, newer, None), FoundUpdate::Offer);
    assert_eq!(found_update(true, true, VersionOrder::RemoteOlder, None), FoundUpdate::Offer);
    assert_eq!(found_update(true, true, VersionOrder::Same, None), FoundUpdate::Offer);
    let game = auto_install_deferral(true, false);
    assert_eq!(found_update(true, true, newer, game), FoundUpdate::WaitFor("a game is running or launching"));
    let queue = auto_install_deferral(false, true);
    assert_eq!(found_update(true, true, newer, queue), FoundUpdate::WaitFor("a download job is running"));
}

#[test]
fn only_the_auto_install_setting_counts_and_a_malformed_rollback_setting_refuses() {
    assert!(auto_install_chosen(&json!("auto-install")));
    assert!(!auto_install_chosen(&json!("notify")));
    assert!(!auto_install_chosen(&json!("auto")));
    assert!(!auto_install_chosen(&Value::Null));
    assert!(rollback_setting_allows(&json!(true)) && rollback_setting_allows(&json!("true")));
    for refused in [Value::Null, json!(1), json!("yes"), json!(false), json!("false")] {
        assert!(!rollback_setting_allows(&refused), "{refused}");
    }
    assert!(boot_action_hides_window(&json!(true), &json!("tray")));
    assert!(!boot_action_hides_window(&json!(false), &json!("tray")));
    assert!(!boot_action_hides_window(&json!(true), &json!("open")));
}

#[test]
fn one_failed_attempt_stops_further_automatic_updates_to_that_build() {
    let dir = std::env::temp_dir().join(format!("peebify-lite-attempts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let build = Ready { release: release("9.9.9"), sha512_base64: "c2hh".into(), signature: String::new() };
    assert!(read_attempts(&dir).is_none());
    record_attempt(&dir, &build, "9.9.8").unwrap();
    let stored = read_attempts(&dir).unwrap();
    assert!(stored.covers(&build, "9.9.8") && stored.exhausted());
    assert!(!stored.covers(&build, "9.9.7"), "a different launcher build gets a fresh automatic attempt");
    let rebuilt = Ready { sha512_base64: "bmV3".into(), ..build };
    assert!(!stored.covers(&rebuilt, "9.9.8"), "a re-signed build gets its own attempt");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unannounced_offer_is_dropped_only_while_it_is_still_the_one_on_offer() {
    let startup = Ready { release: release("9.9.9"), sha512_base64: "c2hh".into(), signature: String::new() };
    *OFFER.write() = Some(startup.clone());
    drop_unannounced_offer(&startup);
    assert!(OFFER.read().is_none());
    let newer = Ready { release: release("9.9.10"), ..startup.clone() };
    *OFFER.write() = Some(newer.clone());
    drop_unannounced_offer(&startup);
    assert_eq!(OFFER.read().as_ref(), Some(&newer));
    *OFFER.write() = None;
}

#[test]
fn the_update_settings_map_between_the_config_and_the_interface() {
    let mut behavior = serde_json::Map::new();
    behavior.insert("updateBranch".into(), json!("beta"));
    behavior.insert("updateBehavior".into(), json!("sometimes"));
    heal_update_settings(&mut behavior);
    assert!(!behavior.contains_key("updateBranch"));
    assert_eq!(behavior["updateBehavior"], json!("auto-install"));
    let mut flat = serde_json::Map::new();
    settings_view(&behavior, &mut flat);
    assert_eq!(flat["updateBehavior"], json!("auto"));
    assert_eq!(setting_delta("updateBehavior", "auto").unwrap()["updateBehavior"], json!("auto-install"));
    assert_eq!(setting_delta("updateBehavior", "notify").unwrap()["updateBehavior"], json!("notify"));
    assert!(setting_delta("allowRollback", "true").is_none());
}

fn test_key(seed: u8) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
}

fn sign(key: &ed25519_dalek::SigningKey, version: &str, filename: &str, size: u64, sha: &str) -> String {
    use ed25519_dalek::Signer;
    let signature = key.sign(&signing_payload(version, filename, size, sha));
    base64::engine::general_purpose::STANDARD.encode(signature.to_bytes())
}

#[test]
fn the_signing_payload_matches_the_release_signer() {
    assert_eq!(
        signing_payload("5.3.3", "Peebify-Launcher-Lite-Setup-5.3.3.exe", 1234, "c2hh"),
        b"peebify-release-v1\n5.3.3\nPeebify-Launcher-Lite-Setup-5.3.3.exe\n1234\nc2hh".to_vec()
    );
}

#[test]
fn a_good_signature_passes_and_a_tampered_field_fails() {
    let key = test_key(7);
    let keys = [key.verifying_key()];
    let name = "Peebify-Launcher-Lite-Setup-5.1.2.exe";
    let sig = sign(&key, "5.2.1", name, 1234, "c2hh");
    let verify = |version: &str, filename: &str, size: u64, sha: &str| {
        verify_with_keys(&keys, version, filename, size, sha, Some(&sig))
    };
    assert!(verify("5.2.1", name, 1234, "c2hh").is_ok());
    assert!(verify("5.1.2", name, 1234, "c2hh").is_err(), "the tag's version is what is signed");
    assert!(verify("5.2.1", "Peebify-Launcher-Lite-Setup-5.2.1.exe", 1234, "c2hh").is_err());
    assert!(verify("5.2.1", name, 1235, "c2hh").is_err());
    assert!(verify("5.2.1", name, 1234, "c2hi").is_err());
    let stranger = sign(&test_key(9), "5.2.1", name, 1234, "c2hh");
    assert!(verify_with_keys(&keys, "5.2.1", name, 1234, "c2hh", Some(&stranger)).is_err());
    assert!(verify_with_keys(&[], "5.2.1", name, 1234, "c2hh", Some(&sig)).is_err(), "no key fails closed");
}

#[test]
fn a_missing_or_malformed_signature_is_refused() {
    let keys = [test_key(7).verifying_key()];
    let check = |sig: Option<&str>| verify_with_keys(&keys, "5.3.3", "setup.exe", 1, "c2hh", sig);
    assert!(check(None).unwrap_err().contains("not signed"));
    assert!(check(Some(" \n")).unwrap_err().contains("not signed"));
    assert!(check(Some("not base64!")).unwrap_err().contains("malformed"));
    let short = base64::engine::general_purpose::STANDARD.encode([0u8; 63]);
    assert!(check(Some(&short)).unwrap_err().contains("wrong length"));
}

#[test]
fn the_compiled_release_key_decodes() {
    assert_eq!(trusted_release_keys().len(), RELEASE_PUBLIC_KEYS.len());
    assert!(!RELEASE_PUBLIC_KEYS.is_empty());
}

#[test]
fn only_https_github_hosts_are_reached() {
    for good in [
        "https://api.github.com/repos/Peebify-Launcher/peebify-launcher-lite/releases/latest",
        "https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/download/v5.3.3/x.exe",
        "https://objects.githubusercontent.com/github-production-release-asset/x",
        "https://release-assets.githubusercontent.com/x",
        "https://GitHub.com:443/x",
    ] {
        assert!(allowed(good), "{good}");
    }
    for bad in [
        "http://github.com/x",
        "https://github.com.evil.com/x",
        "https://evilgithubusercontent.com/x",
        "https://githubusercontent.com.evil.com/x",
        "https://github.com:8443/x",
        "https://user@github.com/x",
        "https://gist.github.io/x",
        "file:///C:/x.exe",
        "not a url",
    ] {
        assert!(!allowed(bad), "{bad}");
    }
    assert!(is_release_page("https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/tag/v5.3.3"));
    assert!(!is_release_page("https://objects.githubusercontent.com/x"));
}

fn headers(pairs: &[(&'static str, &str)]) -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, value) in pairs {
        map.insert(*name, value.parse().unwrap());
    }
    map
}

#[test]
fn a_rate_limit_backs_off_until_github_says() {
    let now = 1_700_000_000_000;
    let spent = headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1700000600")]);
    assert_eq!(backoff_until(403, &spent, now), Some(1_700_000_600_000));
    assert_eq!(backoff_until(429, &headers(&[("retry-after", "30")]), now), Some(now + 30_000));
    assert_eq!(backoff_until(403, &headers(&[("retry-after", "90")]), now), Some(now + 90_000));
    assert_eq!(backoff_until(429, &headers(&[]), now), Some(now + DEFAULT_BACKOFF_MS));
    assert_eq!(
        backoff_until(403, &headers(&[("x-ratelimit-remaining", "12")]), now),
        None,
        "a plain 403 is no limit"
    );
    assert_eq!(backoff_until(200, &spent, now), None);
    let past = headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1")]);
    assert_eq!(backoff_until(403, &past, now), Some(now + 1000));
    assert_eq!(backoff_until(429, &headers(&[("retry-after", "99999999")]), now), Some(now + MAX_BACKOFF_MS));

    assert_eq!(next_wait(now, 0), CHECK_INTERVAL);
    assert_eq!(next_wait(now, now + 600_000), Duration::from_millis(601_000));
    assert_eq!(next_wait(now, now + MAX_BACKOFF_MS), CHECK_INTERVAL);
}

#[test]
fn only_a_signed_check_failure_reads_as_refused() {
    assert_eq!(CheckError::Limited(String::new()).user_facing(), RATE_LIMITED);
    assert_eq!(CheckError::Refused(String::new()).user_facing(), REFUSED);
    assert_eq!(CheckError::from("x".to_string()).user_facing(), CHECK_FAILED);
}

#[test]
fn setup_gets_the_update_switches() {
    let text = |headless| -> Vec<String> {
        let args = setup_args(42, Path::new(r"D:\Peebify"), headless);
        args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    };
    assert_eq!(text(false), ["/UPDATE", "--pid", "42", "--install-dir", r"D:\Peebify"]);
    assert_eq!(text(true).last().map(String::as_str), Some("/S"), "a hidden boot launch updates without a window");
}

#[test]
fn a_ready_record_round_trips_and_a_mismatched_hash_fails_its_check() {
    let key = test_key(7);
    let name = "Peebify-Launcher-Lite-Setup-5.3.3.exe";
    let signature = sign(&key, "5.3.3", name, 1, "c2hh");
    let ready = Ready { release: release("5.3.3"), sha512_base64: "c2hh".into(), signature };
    let parsed: Ready = serde_json::from_slice(&serde_json::to_vec(&ready).unwrap()).unwrap();
    assert_eq!(parsed, ready);
    assert!(verify_ready(&ready).is_err(), "signed by a test key, not the release key");
}
