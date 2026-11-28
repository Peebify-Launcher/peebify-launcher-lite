// ------------ Kuro Tests ------------
// Config parsing, quality bundles, the records a bundle install leaves for the official launcher, patch planning and
// the files an update leaves behind.
use peebify_transfer::Sealed;
use crate::backend::downloads::engine::{required_free_bytes, HEADROOM_INSTALL};
use crate::backend::downloads::validator::update_game_config_file;
use crate::backend::system::fs_util::TempDir;
use super::*;

#[test]
fn kuro_indexes_are_read_under_either_key() {
    let entry = json!({ "dest": "a.pak", "size": 4, "md5": "x" });

    let either = index_entries(&json!({ "resources": [entry] }), "https://cdn.example/zip/");
    assert_eq!(index_entries(&json!({ "resource": [entry] }), "").len(), 1);
    assert_eq!(either.len(), 1);
    assert_eq!(either[0].url(), "https://cdn.example/zip/a.pak");
    assert!(either[0].live, "a Kuro file replaces one the game runs from");
    assert!(index_entries(&json!({ "resource": [] }), "").is_empty());
    assert!(index_entries(&json!({}), "").is_empty());
}

#[test]
fn a_quality_switch_finds_the_packs_only_other_qualities_use() {
    let config = json!({
        "bundles": {
            "SD": { "resourcePacks": ["common", "sd"] },
            "HD": { "resourcePacks": ["common", "hd"] },
            "UHD": { "resourcePacks": ["common", "uhd"] }
        },
        "resourcePacks": {
            "common": { "indexFile": "common.json" },
            "sd": { "indexFile": "sd.json" },
            "hd": { "indexFile": "hd.json" },
            "uhd": { "indexFile": " " }
        }
    });
    let uhd = vec!["common".to_string(), "uhd".to_string()];
    assert_eq!(other_quality_indexes(&config, &uhd), vec!["sd.json", "hd.json"]);
}

#[test]
fn an_update_names_the_files_only_other_qualities_use() {
    let kept = index_entries(&json!({ "resource": [{ "dest": "Client/Content/Paks/shared.pak", "size": 6, "md5": MD5_A }] }), "");
    let theirs = index_entries(
        &json!({ "resource": [
            { "dest": "Client/Content/SD/a-SD.pak", "size": 11, "md5": MD5_A },
            { "dest": "Client/Saved/Resources/3.8.0/Option_Pack_HD/Base/b-HD.pak", "size": "22", "md5": MD5_B },
            { "dest": "client\\content\\paks\\SHARED.pak", "size": 6, "md5": MD5_A },
            { "dest": "Client/Content/SD/a-SD.pak", "size": 11, "md5": MD5_A },
            { "dest": "", "size": 1, "md5": MD5_A },
        ] }),
        "",
    );
    assert_eq!(
        unkept(theirs, &kept),
        vec![
            Leftover::sized("Client/Content/SD/a-SD.pak", 11),
            Leftover::sized("Client/Saved/Resources/3.8.0/Option_Pack_HD/Base/b-HD.pak", 22),
        ],
        "each at the size its own list gives; a file the new build keeps, a repeat and an empty path are not named"
    );
}

#[test]
fn a_pack_whose_file_list_is_empty_fails_the_job_instead_of_dropping_its_files() {
    let listed = json!({ "resource": [{ "dest": "Client/a.pak", "size": 4, "md5": MD5_A }] });
    assert_eq!(listed_entries("Game", "hd", &listed, "https://a.example.com/zip").unwrap().len(), 1);
    for broken in [json!({}), json!({ "resource": [] }), json!({ "code": 404, "msg": "not found" })] {
        let refused = listed_entries("Game", "hd", &broken, "https://a.example.com/zip").unwrap_err();
        assert!(refused.contains("hd"), "{refused}");
    }
}

#[test]
fn every_cdn_serves_the_patches_as_well_as_the_files() {
    use crate::backend::downloads::engine::{mirror_covers, mirror_rebase};
    let cdns = vec!["https://a.example.com/".to_string(), "https://b.example.com/".to_string()];
    let mirrors = mirrors_from(&cdns, 1);
    assert_eq!(mirrors, ["https://b.example.com/", "https://a.example.com/"], "the CDN that answered comes first");
    let file = combine_url(&combine_url(&mirrors[0], "launcher/game/G153/zip"), "Client/a.pak");
    let patch = combine_url(&combine_url(&cdns[1], "launcher/game/G153/uhd/3.7.2/resources"), "3.7.2_3.8.0_group_3.krpdiff");
    for url in [&file, &patch] {
        assert!(mirror_covers(url, &mirrors), "{url}");
        let moved = mirror_rebase(url, &mirrors, &mirrors[1]).unwrap();
        assert_eq!(moved, url.replace("https://b.example.com", "https://a.example.com"));
    }
}

#[test]
fn each_kuro_game_records_its_own_app_id() {
    let wuwa = json!({ "gameConfigUrl": "https://cdn.example.com/launcher/game/G153/50004_obOH/index.json" });
    let pgr = json!({ "gameConfigUrl": "https://cdn.example.com/launcher/game/G143/50015_LWdk/index.json" });
    assert_eq!(app_id(&wuwa), Some("50004"));
    assert_eq!(app_id(&pgr), Some("50015"));
    assert_eq!(app_id(&json!({ "installMode": "gf2" })), None);
    assert_eq!(app_id(&json!({ "gameConfigUrl": "https://x.example.com/a/index.json" })), None);
    let bundled = json!({ "gameConfigUrl": "https://cdn.example.com/launcher/game/50004_P7xc/G153/official/index.json" });
    assert_eq!(app_id(&bundled), Some("50004"));

    let dir = TempDir::new("game-config");
    write_config(&Sealed::nothing_written(), dir.path(), " 2.4.0 ", app_id(&pgr), None).unwrap();
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join(GAME_CONFIG_FILE)).unwrap())
            .unwrap();
    assert_eq!(written["version"], json!("2.4.0"));
    assert_eq!(written["appId"], json!("50015"));
    update_game_config_file(&Sealed::nothing_written(), dir.path(), "3.0").unwrap();
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join(GAME_CONFIG_FILE)).unwrap())
            .unwrap();
    assert_eq!(written["version"], json!("3.0"));
    assert!(written.get("appId").is_none());
    assert!(!dir.path().join(format!("{GAME_CONFIG_FILE}.tmp")).exists());
}

fn bundle_config() -> Value {
    let pack = |name: &str, size: u64| {
        json!({
            "version": "3.7.0",
            "indexFile": format!("launcher/game/G153/50004/3.7.0/abc/{name}/indexFile.json"),
            "baseUrl": "launcher/game/G153/50004/3.7.0/abc/zip/",
            "size": size,
            "unCompressSize": size,
        })
    };
    json!({
        "cdnList": [{ "url": "https://cdn.example.com/" }],
        "resourcePacks": {
            "common": pack("common", 40), "sd": pack("sd", 22), "hd": pack("hd", 46), "uhd": pack("uhd", 66)
        },
        "bundles": {
            "SD": { "resourcePacks": ["common", "sd"] },
            "HD": { "resourcePacks": ["common", "hd"] },
            "UHD": { "resourcePacks": ["common", "uhd"] }
        }
    })
}

#[test]
fn a_bundle_config_resolves_each_quality_to_its_packs() {
    let config = bundle_config();
    assert!(is_bundle_config(&config));
    assert!(!is_bundle_config(&json!({ "default": { "version": "3.7.0" } })));
    assert_eq!(bundle_packs(&config, &bundle_name("uhd")).unwrap(), ["common", "uhd"]);
    assert!(bundle_packs(&config, "8K").is_err());
    assert_eq!(bundle_config_version(&config).as_deref(), Some("3.7.0"));
    assert_eq!(bundle_bytes(&config, "SD"), Some((62, 62)));
    assert_eq!(bundle_bytes(&config, "UHD"), Some((106, 106)));
}

#[test]
fn a_bundle_install_is_recorded_the_way_the_official_launcher_reads_it() {
    let dir = TempDir::new("bundle-config");
    let records = dir.path().join(PACK_RECORD_DIR);
    std::fs::create_dir_all(&records).unwrap();
    std::fs::write(records.join("hd.json"), "{}").unwrap();

    let sd = Bundle {
        name: "SD".into(),
        packs: vec!["common".into(), "sd".into()],
        ..Bundle::default()
    };
    write_config(&Sealed::nothing_written(), dir.path(), "3.7.0", Some("50004"), Some(&sd)).unwrap();
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join(GAME_CONFIG_FILE)).unwrap())
            .unwrap();
    assert_eq!(written["appId"], json!("50004"));
    assert_eq!(written["bundles"]["SD"]["resourcePacks"], json!(["common", "sd"]));
    assert!(written.get("reUseVersion").is_none());
    assert!(records.join("common.json").is_file());
    assert!(records.join("sd.json").is_file());
    assert!(!records.join("hd.json").exists());

    write_config(&Sealed::nothing_written(), dir.path(), "3.8.0", None, None).unwrap();
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join(GAME_CONFIG_FILE)).unwrap())
            .unwrap();
    assert_eq!(written["version"], json!("3.8.0"));
    assert_eq!(written["bundles"]["SD"]["version"], json!("3.8.0"));
}

#[test]
fn the_installed_quality_comes_from_the_recorded_bundles() {
    let wuwa = game_profiles::profile("wuwa");
    let dir = TempDir::new("installed-quality");
    assert!(qualities_on_disk(wuwa, dir.path()).is_empty());
    assert_eq!(installed_quality(wuwa, dir.path(), Some("sd")), None);

    std::fs::write(dir.path().join(GAME_CONFIG_FILE), r#"{"version":"3.6.1"}"#).unwrap();
    assert_eq!(qualities_on_disk(wuwa, dir.path()), ["hd"]);

    std::fs::write(
        dir.path().join(GAME_CONFIG_FILE),
        r#"{"version":"3.7.0","bundles":{"HD":{},"UHD":{}}}"#,
    )
    .unwrap();
    assert_eq!(installed_quality(wuwa, dir.path(), Some("uhd")).as_deref(), Some("uhd"));
    assert_eq!(installed_quality(wuwa, dir.path(), Some("sd")).as_deref(), Some("hd"));
    assert!(qualities_on_disk(game_profiles::profile("pgr"), dir.path()).is_empty());
}

#[test]
fn steam_pins_the_quality_its_launch_entry_passes() {
    assert_eq!(steam_pinned_quality(game_profiles::profile("wuwa")), None);
    let pinned = json!({ "steamLaunchArgs": ["-krqlv=hd"], "resourceQualityArgs": { "hd": ["-krqlv=hd"] } });
    assert_eq!(steam_pinned_quality(&pinned).as_deref(), Some("hd"));
    assert_eq!(steam_pinned_quality(game_profiles::profile("pgr")), None);
    let unpinned = json!({ "steamLaunchArgs": ["-dx12"], "resourceQualityArgs": { "hd": ["-krqlv=hd"] } });
    assert_eq!(steam_pinned_quality(&unpinned), None);
}

fn quality_folder(root: &Path, quality: &str, files: &[&str]) {
    let dir = root.join("Client/Content").join(quality);
    std::fs::create_dir_all(&dir).unwrap();
    for file in files {
        std::fs::write(dir.join(file), b"x").unwrap();
    }
}

#[test]
fn a_copy_nothing_recorded_is_read_from_its_quality_folders() {
    let wuwa = game_profiles::profile("wuwa");
    let dir = TempDir::new("steam-copy");
    quality_folder(dir.path(), "UHD", &["pakchunk1-UHD-WindowsNoEditor.pak", "pakchunk1-UHD-WindowsNoEditor.sig"]);
    quality_folder(dir.path(), "HD", &["pakchunk1-HD-WindowsNoEditor.pak", "pakchunk2-HD-WindowsNoEditor.pak.part"]);
    quality_folder(dir.path(), "SD", &[]);
    assert_eq!(qualities_on_disk(wuwa, dir.path()), ["uhd"], "an unfinished download or an empty folder is not a quality");
    assert_eq!(launch_quality(wuwa, dir.path(), "hd"), "uhd", "the quality that is there beats the one that is selected");
    assert_eq!(launch_quality(wuwa, dir.path(), "uhd"), "uhd");
}

#[test]
fn a_record_for_a_quality_that_is_not_on_disk_is_not_believed() {
    let wuwa = game_profiles::profile("wuwa");
    let dir = TempDir::new("wrong-record");
    std::fs::write(dir.path().join(GAME_CONFIG_FILE), r#"{"version":"3.7.1","bundles":{"UHD":{}}}"#).unwrap();
    quality_folder(dir.path(), "HD", &["pakchunk1-HD-WindowsNoEditor.pak"]);
    assert_eq!(qualities_on_disk(wuwa, dir.path()), ["hd"]);
    assert_eq!(launch_quality(wuwa, dir.path(), "uhd"), "hd", "the game is launched at what it has");

    let empty = TempDir::new("record-only");
    std::fs::write(empty.path().join(GAME_CONFIG_FILE), r#"{"version":"3.7.1","bundles":{"UHD":{}}}"#).unwrap();
    assert_eq!(qualities_on_disk(wuwa, empty.path()), ["uhd"], "folders that say nothing leave the record standing");
}

#[test]
fn a_recorded_quality_wins_over_a_half_finished_switch() {
    let wuwa = game_profiles::profile("wuwa");
    let dir = TempDir::new("half-switch");
    std::fs::write(dir.path().join(GAME_CONFIG_FILE), r#"{"version":"3.7.1","bundles":{"HD":{}}}"#).unwrap();
    quality_folder(dir.path(), "HD", &["pakchunk1-HD-WindowsNoEditor.pak"]);
    quality_folder(dir.path(), "UHD", &["pakchunk1-UHD-WindowsNoEditor.pak"]);
    assert_eq!(qualities_on_disk(wuwa, dir.path()), ["hd"], "UHD is not recorded, so its files are not yet the install");
}

#[test]
fn a_quality_is_checked_against_the_packs_only_it_uses() {
    let config = bundle_config();
    assert_eq!(exclusive_packs(&config, "UHD").unwrap(), ["uhd"]);
    assert_eq!(exclusive_packs(&config, "SD").unwrap(), ["sd"]);
    assert!(exclusive_packs(&config, "8K").is_err());

    let dir = TempDir::new("count-present");
    std::fs::create_dir_all(dir.path().join("Client/Content/UHD")).unwrap();
    std::fs::write(dir.path().join("Client/Content/UHD/a.pak"), b"1234").unwrap();
    std::fs::write(dir.path().join("Client/Content/UHD/b.pak"), b"12").unwrap();
    let entries = index_entries(
        &json!({ "resource": [
            { "dest": "Client/Content/UHD/a.pak", "size": 4, "md5": "x" },
            { "dest": "Client/Content/UHD/b.pak", "size": 9, "md5": "x" },
            { "dest": "Client/Content/UHD/c.pak", "size": 1, "md5": "x" }
        ]}),
        "",
    );
    assert_eq!(count_present(dir.path(), &entries), (1, 3), "a file of the wrong size or a missing one is not in place");
}

#[test]
fn an_install_with_no_version_file_is_checked_by_checksum_and_recorded() {
    let dir = TempDir::new("kuro-policy");
    let policy = Kuro::default().policy(dir.path());
    assert!(policy.checksums && policy.records, "a Steam copy learns its version from its first repair");
    std::fs::write(dir.path().join(GAME_CONFIG_FILE), r#"{"version":"3.7.0"}"#).unwrap();
    let policy = Kuro::default().policy(dir.path());
    assert!(!policy.checksums && !policy.records && !policy.latest);
}

#[test]
fn the_latest_version_is_the_live_channels_then_the_feeds_then_the_bundles() {
    let kuro = Kuro::default();
    assert_eq!(kuro.latest_version(&json!({ "default": { "version": "2.1" }, "version": "1.0" })).as_deref(), Some("2.1"));
    assert_eq!(kuro.latest_version(&json!({ "default": { "version": null }, "version": "2.2" })).as_deref(), Some("2.2"));
    assert_eq!(kuro.latest_version(&bundle_config()).as_deref(), Some("3.7.0"));
    assert_eq!(kuro.latest_version(&json!({})), None);
}

#[test]
fn kuro_needs_room_for_the_larger_of_its_download_and_install() {
    const GIB: u64 = 1 << 30;
    let required = |download, install| {
        let (write_bytes, multiplier) = Kuro::default().write_space(download, install);
        required_free_bytes(write_bytes, multiplier, HEADROOM_INSTALL)
    };
    assert_eq!(required(30 * GIB, 0), 30 * GIB + HEADROOM_INSTALL);
    assert_eq!(required(0, 0), 0, "unknown sizes need nothing");
}

#[test]
fn a_null_channel_version_is_empty_not_the_word_null() {
    assert_eq!(channel_version(&json!({ "version": null })), "");
    assert_eq!(channel_version(&json!({})), "");
    assert_eq!(channel_version(&json!({ "version": "2.5.1" })), "2.5.1");
    assert_eq!(channel_version(&json!({ "version": 3 })), "3");
    assert!(live_channel(&json!({ "default": null })).is_err());
    assert!(live_channel(&json!({ "predownload": {} })).is_err());
    assert!(live_channel(&json!({ "default": {} })).is_ok());
}

#[test]
fn every_kuro_cdn_is_kept_in_order_without_repeats() {
    let channel = json!({ "cdnList": [
        { "url": "https://a.example.com/" },
        { "url": "" },
        { "url": "https://b.example.com/" },
        { "url": "https://a.example.com/" },
        { "K": 1 },
    ]});
    assert_eq!(
        cdn_urls(&channel),
        vec!["https://a.example.com/".to_string(), "https://b.example.com/".to_string()]
    );
    assert!(cdn_urls(&json!({})).is_empty());
}

// ------------ Patch Updates ------------
// Which patchConfig entry a pack patches from, how a patch index becomes deltas, the patch's own file lists, and the
// files an update names as left behind.
use peebify_transfer::krdiff::{Info, KrFile};
use crate::backend::downloads::manifest::{Base, Hash, Patch, PatchFile, PatchJob, Patcher};
use super::patch::{self, arrange, delete_leftovers, group_deltas, offer, pack_version, same_version, KrPatch, Offer};

const MD5_A: &str = "0123456789abcdef0123456789abcdef";
const MD5_B: &str = "11111111111111111111111111111111";
const MD5_C: &str = "22222222222222222222222222222222";
const MD5_D: &str = "33333333333333333333333333333333";
const MD5_P: &str = "44444444444444444444444444444444";

#[test]
fn a_pack_patches_only_from_its_own_version_with_real_patches() {
    let config = json!({ "patchConfig": [
        { "version": "3.7.0", "indexFile": "uhd/3.7.0/indexFile.json", "baseUrl": "zip/", "ext": {} },
        { "version": "3.7.2", "indexFile": "uhd/3.7.2/indexFile.json", "baseUrl": "uhd/3.7.2/resources",
          "ext": { "requiredDiskSpace": 30906574943u64, "deltaSize": 1 } },
        { "version": "3.7.1", "indexFile": " ", "ext": { "requiredDiskSpace": 1 } }
    ]});
    let listed = config["patchConfig"].as_array().unwrap();
    assert_eq!(offer(&config, "3.7.2"), Offer::Patches(&listed[1]));
    assert_eq!(offer(&config, " 3.7.0 "), Offer::Files(&listed[0]), "an entry with no disk space lists whole files");
    assert_eq!(offer(&config, "3.7.1"), Offer::Nothing, "an entry with no index is no offer");
    assert_eq!(offer(&config, "3.6.0"), Offer::Nothing);
    assert_eq!(offer(&config, ""), Offer::Nothing);
    assert_eq!(offer(&json!({}), "3.7.2"), Offer::Nothing);

    let pgr = json!({ "patchConfig": [{ "version": "4.8.0.0", "indexFile": "4.8.0/indexFile.json", "ext": { "maxFileSize": 981592563 } }] });
    assert_eq!(offer(&pgr, "4.8.0"), Offer::Files(&pgr["patchConfig"][0]), "Punishing: Gray Raven offers only whole files");
    assert!(same_version("4.8.0.0", "4.8") && !same_version("4.8.1", "4.8") && !same_version("", ""));
}

#[test]
fn the_version_a_pack_patches_from_is_its_own_record() {
    let dir = TempDir::new("pack-version");
    assert_eq!(pack_version(dir.path(), "common"), None);
    write_pack_records(dir.path(), &["common".into(), "uhd".into()], "3.7.2").unwrap();
    assert_eq!(pack_version(dir.path(), "uhd").as_deref(), Some("3.7.2"));
    assert_eq!(pack_version(dir.path(), "hd"), None, "a quality being switched to has no old files");
    std::fs::write(dir.path().join(PACK_RECORD_DIR).join("sd.json"), r#"{"packName":"hd","version":"3.7.2"}"#).unwrap();
    assert_eq!(pack_version(dir.path(), "sd"), None);

    let config = bundle_config();
    let uhd = Bundle {
        name: "UHD".into(),
        packs: vec!["common".into(), "uhd".into()],
        cdns: vec!["https://cdn.example.com/".into()],
        ..Bundle::default()
    };
    let (cdns, packs) = patch::packs(&config, Some(&uhd), dir.path(), Some("3.8.0"));
    assert_eq!(cdns, uhd.cdns);
    let versions: Vec<_> = packs.iter().map(|p| (p.name.as_str(), p.installed.as_deref())).collect();
    assert_eq!(versions, [("common", Some("3.7.2")), ("uhd", Some("3.7.2"))], "not the game's version");

    let pgr = json!({ "default": { "cdnList": [{ "url": "https://p.example.com/" }], "config": { "patchConfig": [] } } });
    let (cdns, packs) = patch::packs(&pgr, None, dir.path(), Some("4.8.0"));
    assert_eq!(cdns, ["https://p.example.com/"]);
    assert_eq!(packs[0].installed.as_deref(), Some("4.8.0"));
    assert!(packs[0].config["patchConfig"].is_array());
}

fn full_list() -> Vec<Entry> {
    index_entries(
        &json!({ "resource": [
            { "dest": "Client/Content/UHD/a.pak", "size": 100, "md5": MD5_A },
            { "dest": "Client/Content/UHD/a.sig", "size": 10, "md5": MD5_B },
            { "dest": "Client/Saved/Resources/3.8.0/Option_Pack_X/Base/m.pak", "size": 50, "md5": MD5_C },
            { "dest": "Client/Content/UHD/c.pak", "size": 70, "md5": MD5_D },
            { "dest": "Client/Content/UHD/new.pak", "size": 5, "md5": MD5_D }
        ]}),
        "https://cdn.example.com/zip/",
    )
}

fn patch_index() -> Value {
    let file = |dest: &str, size: u64, md5: &str| json!({ "dest": dest, "size": size, "md5": md5 });
    json!({
        "resource": [
            { "dest": "g0.krpdiff", "size": 9, "md5": MD5_P },
            { "dest": "g1.krpdiff", "size": "4", "md5": MD5_P },
            { "dest": "g2.krpdiff", "size": 3, "md5": MD5_P },
            { "dest": "g3.krpdiff", "size": 3, "md5": MD5_P },
            { "dest": "Client/Content/UHD/new.pak", "size": 5, "md5": MD5_D, "fromFolder": "launcher/zip/" }
        ],
        "groupInfos": [
            { "dest": "g0.krpdiff",
              "srcFiles": [file("Client/Content/UHD/a.pak", 90, MD5_C), file("Client/Content/UHD/a.sig", 10, MD5_D)],
              "dstFiles": [file("Client/Content/UHD/a.pak", 100, MD5_A), file("Client/Content/UHD/a.sig", 10, MD5_B)] },
            { "dest": "g1.krpdiff",
              "srcFiles": [file("Client/Content/UHD/m.pak", 50, MD5_A)],
              "dstFiles": [file("Client/Saved/Resources/3.8.0/Option_Pack_X/Base/m.pak", 50, MD5_C)] },
            { "dest": "g2.krpdiff",
              "srcFiles": [file("Client/Content/UHD/c.pak", 70, MD5_A)],
              "dstFiles": [file("Client/Content/UHD/c.pak", 70, MD5_B)] },
            { "dest": "g3.krpdiff",
              "srcFiles": [file("Client/Content/UHD/a.sig", 10, MD5_B)],
              "dstFiles": [file("Client/Content/UHD/c.pak", 70, MD5_D)] },
            { "dest": "absent.krpdiff",
              "srcFiles": [file("Client/Content/UHD/c.pak", 70, MD5_A)],
              "dstFiles": [file("Client/Content/UHD/c.pak", 70, MD5_D)] }
        ],
        "deleteFiles": ["Client/Content/UHD/m.pak", "Client/Content/UHD/gone.pak", "client/content/uhd/M.pak", ""]
    })
}

#[test]
fn each_group_the_full_list_agrees_with_becomes_one_delta() {
    let (deltas, refused) = group_deltas(&patch_index(), "https://cdn.example.com/uhd/3.7.2/resources", &full_list());
    assert_eq!(deltas.len(), 2);
    assert_eq!(refused, 3, "a checksum the full list disagrees with, a base another patch writes, and a missing patch");

    let several = &deltas[0];
    assert_eq!(several.patch, Patch::whole("https://cdn.example.com/uhd/3.7.2/resources/g0.krpdiff", 9, Hash::parse(MD5_P)));
    assert_eq!(
        several.bases,
        [Base::new("Client/Content/UHD/a.pak", 90, Hash::parse(MD5_C)), Base::new("Client/Content/UHD/a.sig", 10, Hash::parse(MD5_D))]
    );
    assert_eq!(&*several.outputs, [Box::from("Client/Content/UHD/a.pak"), Box::from("Client/Content/UHD/a.sig")]);

    let moved = &deltas[1];
    assert_eq!(moved.patch.size, 4);
    assert_eq!(moved.bases, [Base::new("Client/Content/UHD/m.pak", 50, Hash::parse(MD5_A))]);
    assert_eq!(&*moved.outputs, [Box::from("Client/Saved/Resources/3.8.0/Option_Pack_X/Base/m.pak")], "an output may move");

    assert!(group_deltas(&json!({ "resource": [] }), "", &full_list()).0.is_empty());
    let (none, _) = group_deltas(&patch_index(), "https://cdn.example.com/", &[]);
    assert!(none.is_empty(), "a file the full list does not have gets no patch");
}

#[test]
fn an_update_names_the_paths_its_patches_moved_away_from() {
    assert_eq!(
        delete_leftovers(&patch_index()),
        [Leftover::sized("Client/Content/UHD/m.pak", 50), Leftover::new("Client/Content/UHD/gone.pak")],
        "sized from the old file the patch read, once each"
    );
    assert!(delete_leftovers(&json!({})).is_empty());
}

#[test]
fn a_file_list_is_refused_when_its_checksum_is_not_the_published_one() {
    let text = r#"{"resource":[]}"#;
    let md5 = crate::backend::system::fs_util::md5_hex(text.as_bytes());
    assert!(read_index(text, Some(&md5.to_uppercase()), "u").is_ok());
    assert!(read_index(text, None, "u").is_ok());
    assert!(read_index(text, Some(MD5_A), "u").unwrap_err().contains("MD5"));
}

fn kr(path: &str, size: u64) -> KrFile {
    KrFile { path: path.into(), size }
}

fn job_file(rel: &str, size: u64) -> PatchFile {
    PatchFile { rel: rel.into(), path: PathBuf::from(format!("X:/game/{rel}")), size, hash: Hash::None }
}

#[test]
fn a_patch_is_applied_in_its_own_order_and_refused_when_its_files_differ() {
    let info = Info {
        old: vec![kr("Client/a.pak", 90), kr("Client/a.sig", 10)],
        new: vec![kr("Client/a.sig", 10), kr("Client/a.pak", 100)],
        new_dirs: Vec::new(),
        old_size: 100,
        new_size: 110,
        covers: 0,
    };
    let bases = [job_file("Client/a.pak", 90), job_file("client\\A.sig", 10)];
    let outputs = [job_file("Client/a.pak", 100), job_file("Client/a.sig", 10)];
    let arranged = arrange(&info, &bases, &outputs).unwrap();
    assert_eq!(arranged.bases, [bases[0].path.clone(), bases[1].path.clone()]);
    assert_eq!(arranged.outputs, [outputs[1].path.clone(), outputs[0].path.clone()]);
    assert_eq!(
        arranged.hashes(&[MD5_B.to_string(), MD5_A.to_string()]),
        [Some(Hash::parse(MD5_A)), Some(Hash::parse(MD5_B))],
        "each written checksum goes back to its own file"
    );

    let renamed = [job_file("Client/a.pak", 90), job_file("Client/b.sig", 10)];
    assert!(arrange(&info, &renamed, &outputs).unwrap_err().contains("not in the file list"));
    assert!(arrange(&info, &bases[..1], &outputs).unwrap_err().contains("names 1"));
    let resized = [job_file("Client/a.pak", 100), job_file("Client/a.sig", 11)];
    assert!(arrange(&info, &bases, &resized).unwrap_err().contains("bytes"));
    let twice = [job_file("Client/a.pak", 90), job_file("Client/A.pak", 90)];
    assert!(arrange(&info, &twice, &outputs).unwrap_err().contains("twice"));
}

struct Running;

impl peebify_transfer::control::Control for Running {
    fn is_cancelled(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn kr_patch_refuses_a_real_patch_made_for_other_files_before_writing() {
    let patch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../_agent-work/p7/samples/kuro/indexes/g0.krpdiff");
    if !patch.is_file() {
        eprintln!("skipped: the Kuro samples are not on disk");
        return;
    }
    let dir = TempDir::new("kr-refuse");
    let output = PatchFile {
        path: dir.path().join("out.peebify-new"),
        ..job_file("Client/Content/UHD/pakchunk101-UHD-WindowsNoEditor.pak", 491_153_791)
    };
    let job = PatchJob {
        patch,
        bases: vec![job_file("Client/Content/UHD/pakchunk7-UHD-WindowsNoEditor.pak", 491_153_791)],
        outputs: vec![output.clone()],
        control: Arc::new(Running),
        progress: Arc::new(|_| {}),
    };
    let refused = KrPatch.apply(&job).await.unwrap_err();
    assert!(refused.contains("not in the file list"), "{refused}");
    assert!(!output.path.exists());
}
