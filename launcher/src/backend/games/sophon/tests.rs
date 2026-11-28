// ------------ HoYoverse (Sophon) Tests ------------
// Manifest and patch-list decoding, branch parsing, delta selection, voice packs and the requests Sophon makes.

use crate::backend::downloads::manifest::{Base, Patch};
use crate::backend::system::fs_util::{md5_hex, TempDir};
use super::*;
use super::patch::{
    decode_diff, deltas_from, parse_diff, parse_patch_build, patch_source, patched_categories, DiffChunk, DiffFile, PatchBuild,
    PatchCategory, PATCH_BUILD_URL,
};
use super::branches::{parse_branch, parse_build, pre_download_log_key, BRANCH_MAIN, BRANCH_PRE_DOWNLOAD};

#[test]
fn manifests_that_unpack_past_the_limit_are_refused() {
    let packed = zstd::encode_all(&vec![0u8; 4096][..], 3).unwrap();
    assert_eq!(decode_capped(&packed, 4096).unwrap().len(), 4096);
    assert!(decode_capped(&packed, 4095).is_err());
    assert!(decode_capped(b"not zstd", 4096).is_err());
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn a_records_voice_languages_are_its_full_audio_categories() {
    assert_eq!(voice_languages(&strings(&["game", "asb", "ja-jp", "mini-en-us"])), strings(&["ja-jp"]));
    assert!(voice_languages(&strings(&["game", "1234"])).is_empty());
}

#[test]
fn count_present_assets_needs_the_exact_size() {
    let dir = TempDir::new("count-present");
    dir.write("Audio/Japanese/a.pck", b"abcd");
    dir.write("Audio/Japanese/b.pck", b"ab");
    let sized = |name: &str, size: u64| Asset { name: name.to_string(), size, md5: "x".to_string(), ..Asset::default() };
    let assets = vec![
        sized("Audio/Japanese/a.pck", 4),
        sized("Audio/Japanese/b.pck", 4),
        sized("Audio/Japanese/c.pck", 4),
        Asset { name: "Audio/Japanese".to_string(), asset_type: 64, ..Asset::default() },
    ];
    assert_eq!(count_present_assets(&dir.0, &assets), 1);
}

#[test]
fn pick_voice_language_takes_the_pack_with_the_most_files() {
    let counts = |list: &[(&str, usize)]| list.iter().map(|(l, n)| (l.to_string(), *n, 100)).collect::<Vec<_>>();
    assert_eq!(
        pick_voice_language(&counts(&[("en-us", 3), ("ja-jp", 90), ("ko-kr", 0)])),
        Some("ja-jp".to_string())
    );
    assert_eq!(pick_voice_language(&counts(&[("en-us", 40), ("ja-jp", 40)])), Some("en-us".to_string()));
    assert_eq!(pick_voice_language(&counts(&[("en-us", 0), ("ja-jp", 0)])), None);
    assert_eq!(pick_voice_language(&[]), None);
}

fn asset_of(name: &str, parts: &[&[u8]]) -> Asset {
    let mut offset = 0u64;
    let chunks = parts
        .iter()
        .enumerate()
        .map(|(i, bytes)| {
            let chunk = Chunk {
                name: format!("chunk{i}").into(),
                offset,
                compressed_size: bytes.len() as u64,
                size: bytes.len() as u64,
                ..Chunk::default()
            };
            offset += bytes.len() as u64;
            chunk
        })
        .collect();
    Asset { name: name.to_string(), chunks, asset_type: 0, size: offset, md5: md5_hex(&parts.concat()) }
}

fn category(field: &str, prefix: &str) -> Category {
    Category {
        matching_field: field.to_string(),
        manifest_id: String::new(),
        manifest_url: String::new(),
        chunk_prefix: prefix.to_string(),
        chunk_compressed: true,
        manifest_compressed: false,
        total_bytes: 0,
        compressed_bytes: 0,
        file_count: 0,
    }
}

#[test]
fn a_build_becomes_chunked_entries_sharing_one_store_per_category() {
    let game = category("game", "https://a.example.com/chunks");
    let voice = category("ja-jp", "https://a.example.com/audio");
    let folder = Asset { name: "GenshinImpact_Data/Empty".to_string(), asset_type: 64, ..Asset::default() };
    let assets = vec![
        vec![asset_of("a.blk", &[b"aaaa", b"bb"]), asset_of("b.blk", &[b"cc"]), folder],
        vec![asset_of("Audio/ja.pck", &[b"dd"])],
    ];
    let manifest = manifest_of("5.3.0".to_string(), &[&game, &voice], assets);
    assert_eq!(manifest.version, "5.3.0");
    assert_eq!(manifest.entries.iter().map(|e| &*e.path).collect::<Vec<_>>(), ["a.blk", "b.blk", "Audio/ja.pck"]);
    assert_eq!(manifest.dirs, vec![Box::<str>::from("GenshinImpact_Data/Empty")]);
    assert_eq!(manifest.mirrors, strings(&["https://a.example.com"]));
    assert_eq!(manifest.groups, strings(&["game", "ja-jp"]));
    let store = |e: &Entry| match &e.source {
        Source::Chunks { store, .. } => Arc::clone(store),
        _ => unreachable!(),
    };
    assert!(Arc::ptr_eq(&store(&manifest.entries[0]), &store(&manifest.entries[1])));
    assert_eq!(&*store(&manifest.entries[2]).prefix, "https://a.example.com/audio");
    let first = &manifest.entries[0];
    assert_eq!((first.size, first.fetch_size(), first.hash.expected()), (6, 6, md5_hex(b"aaaabb")));
}

fn build_body(manifests: Vec<Value>) -> Value {
    json!({ "data": { "tag": "5.3.0", "manifests": manifests } })
}

fn listed(field: &str) -> Value {
    json!({
        "matching_field": field,
        "manifest": { "id": format!("m-{field}") },
        "manifest_download": { "url_prefix": "https://a.example.com/manifests" },
        "chunk_download": { "url_prefix": "https://a.example.com/chunks" },
    })
}

fn broken(field: &str) -> Value {
    json!({ "matching_field": field, "manifest": { "id": format!("m-{field}") } })
}

fn fields(categories: Result<Vec<&Category>, String>) -> Result<Vec<String>, String> {
    categories.map(|list| list.iter().map(|c| c.matching_field.clone()).collect())
}

#[test]
fn a_selected_category_the_build_lists_but_cannot_be_read_fails_the_job() {
    let build = parse_build(&build_body(vec![listed("game"), broken("en-us"), listed("ja-jp")])).unwrap();
    assert!(selected_categories(&build, "en-us").is_err(), "the installed voice pack would be dropped from the file list");
    assert_eq!(fields(selected_categories(&build, "ja-jp")), Ok(strings(&["game", "ja-jp"])));
    assert_eq!(fields(selected_categories(&build, "ko-kr")), Ok(strings(&["game"])), "a language the build does not offer is no error");

    let extras = parse_build(&build_body(vec![listed("game"), broken("1234"), listed("en-us")])).unwrap();
    assert!(selected_categories(&extras, "en-us").is_err());
    let unnamed = parse_build(&build_body(vec![listed("game"), json!({ "manifest": {} }), listed("en-us")])).unwrap();
    assert!(selected_categories(&unnamed, "en-us").is_err());
    let other_minis = parse_build(&build_body(vec![listed("game"), broken("mini-en-us"), listed("en-us")])).unwrap();
    assert_eq!(fields(selected_categories(&other_minis, "en-us")), Ok(strings(&["game", "en-us"])));
}

#[test]
fn a_manifest_that_lists_no_files_is_an_error_not_an_empty_category() {
    let voice = category("en-us", "https://a.example.com/audio");
    assert!(decode_manifest(&voice, b"").is_err());
}

#[test]
fn a_missing_chunk_offset_reads_as_zero() {
    let chunk = parse_chunk(&[0x0a, 1, b'a', 0x28, 7]).unwrap();
    assert_eq!(&*chunk.name, "a");
    assert_eq!(chunk.offset, 0);
    assert_eq!(chunk.size, 7);
}

#[test]
fn an_empty_file_is_not_a_directory() {
    let empty_file = Asset { name: "marker".to_string(), md5: md5_hex(b""), ..Asset::default() };
    assert!(!empty_file.is_dir());
    let dir = Asset { name: "folder".to_string(), ..Asset::default() };
    assert!(dir.is_dir());
    let typed_dir = Asset { name: "folder".to_string(), asset_type: 64, md5: md5_hex(b""), ..Asset::default() };
    assert!(typed_dir.is_dir());
}

#[test]
fn an_oversized_chunk_is_rejected() {
    let mut asset = asset_of("Data/blob.blk", &[b"aaaa"]);
    asset.chunks[0].size = MAX_CHUNK_BYTES + 1;
    asset.size = MAX_CHUNK_BYTES + 1;
    assert!(validate_asset(&asset).unwrap_err().contains("byte limit"));
}

fn branches_body(pre_download: Value) -> Value {
    serde_json::json!({
        "data": {
            "game_branches": [
                {
                    "game": { "id": "other", "biz": "nap_global" },
                    "main": { "package_id": "p0", "password": "w0", "tag": "1.0.0" },
                    "pre_download": null
                },
                {
                    "game": { "id": "gopR6Cufr3", "biz": "hk4e_global" },
                    "main": {
                        "package_id": "p1",
                        "branch": "main",
                        "password": "w1",
                        "tag": "5.0.0",
                        "diff_tags": ["4.8.0", "", "4.7.0"]
                    },
                    "pre_download": pre_download
                }
            ]
        }
    })
}

#[test]
fn the_main_branch_defaults_its_branch_name_to_main() {
    let body = branches_body(Value::Null);
    let auth = parse_branch(&body, "nap_global", None, BRANCH_MAIN).unwrap();
    assert_eq!(auth.branch, "main");
    assert_eq!(auth.package_id, "p0");
    let auth = parse_branch(&body, "hk4e_global", Some("gopR6Cufr3"), BRANCH_MAIN).unwrap();
    assert_eq!(auth.tag, "5.0.0");
    assert_eq!(auth.branch, "main");
}

#[test]
fn the_pre_download_branch_carries_its_own_branch_name() {
    let body = branches_body(serde_json::json!({
        "package_id": "p2",
        "branch": "predownload",
        "password": "w2",
        "tag": "5.1.0"
    }));
    let auth = parse_branch(&body, "hk4e_global", Some("gopR6Cufr3"), BRANCH_PRE_DOWNLOAD).unwrap();
    assert_eq!(
        auth,
        BranchAuth {
            package_id: "p2".to_string(),
            password: "w2".to_string(),
            tag: "5.1.0".to_string(),
            branch: "predownload".to_string(),
            diff_tags: Vec::new(),
        }
    );
    let (key, message) = pre_download_log_key(&body, "hk4e_global", Some("gopR6Cufr3")).unwrap();
    assert_eq!(key, "hk4e_global:predownload:5.1.0");
    assert!(message.contains("5.1.0"));
    assert!(!message.contains("w2"));
}

#[test]
fn a_closed_pre_download_is_not_reported() {
    let body = branches_body(Value::Null);
    assert!(parse_branch(&body, "hk4e_global", None, BRANCH_PRE_DOWNLOAD).is_err());
    assert!(pre_download_log_key(&body, "hk4e_global", None).is_none());
    assert!(pre_download_log_key(&body, "nap_global", None).is_none());
}

#[test]
fn a_pre_download_without_a_branch_name_is_reported_without_its_secrets() {
    let body = branches_body(serde_json::json!({
        "package_id": "p2",
        "password": "w2",
        "tag": "5.1.0"
    }));
    assert!(parse_branch(&body, "hk4e_global", None, BRANCH_PRE_DOWNLOAD).is_err());
    let (key, message) = pre_download_log_key(&body, "hk4e_global", None).unwrap();
    assert_eq!(key, "hk4e_global:unreadable");
    assert!(message.contains("package_id"));
    assert!(!message.contains("w2"));
}

#[test]
fn a_repair_checks_the_installed_voice_pack_not_one_only_picked() {
    let installed = strings(&["game", "en-us"]);
    assert_eq!(installed_language("ja-jp".to_string(), &installed), "en-us");
    assert_eq!(installed_language("en-us".to_string(), &installed), "en-us");
    let both = strings(&["game", "en-us", "ja-jp"]);
    assert_eq!(installed_language("ja-jp".to_string(), &both), "ja-jp");
    assert_eq!(installed_language("ja-jp".to_string(), &[]), "ja-jp");
    assert_eq!(installed_language("ja-jp".to_string(), &strings(&["game"])), "ja-jp");
}

#[test]
fn hoyoplay_version_comes_from_the_general_section() {
    let ini = "\u{feff}[general]\r\nchannel=1\r\ngame_version = 5.1.0 \r\n[other]\r\ngame_version=9.9.9\r\n";
    assert_eq!(hoyoplay_game_version(ini), Some("5.1.0".to_string()));
}

#[test]
fn hoyoplay_version_ignores_empty_and_foreign_sections() {
    assert_eq!(hoyoplay_game_version("[general]\ngame_version=\n"), None);
    assert_eq!(hoyoplay_game_version("[launcher]\ngame_version=1.0\n"), None);
    assert_eq!(hoyoplay_game_version("GAME_VERSION=2.0"), Some("2.0".to_string()));
    assert_eq!(hoyoplay_game_version(""), None);
}

#[test]
fn diff_tags_are_read_from_the_main_branch() {
    let body = branches_body(Value::Null);
    let auth = parse_branch(&body, "hk4e_global", Some("gopR6Cufr3"), BRANCH_MAIN).unwrap();
    assert_eq!(auth.diff_tags, strings(&["4.8.0", "4.7.0"]));
    assert!(parse_branch(&body, "nap_global", None, BRANCH_MAIN).unwrap().diff_tags.is_empty());
}

fn auth_with(diff_tags: &[&str]) -> BranchAuth {
    BranchAuth {
        package_id: "p1".to_string(),
        password: "w1".to_string(),
        tag: "4.7.0".to_string(),
        branch: "main".to_string(),
        diff_tags: strings(diff_tags),
    }
}

#[test]
fn builds_are_asked_for_by_tag_and_patches_by_branch() {
    let auth = auth_with(&["4.6.0"]);
    assert_eq!(
        build_query(BUILD_URL, &auth, Some("4.6.0")),
        "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getBuild?branch=main&package_id=p1&password=w1&tag=4.6.0"
    );
    assert_eq!(
        build_query(BUILD_URL, &auth, None),
        "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getBuild?branch=main&package_id=p1&password=w1"
    );
    assert_eq!(
        build_query(PATCH_BUILD_URL, &auth, None),
        "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getPatchBuild?branch=main&package_id=p1&password=w1"
    );
}

#[test]
fn only_a_listed_installed_version_is_patched_from() {
    let auth = auth_with(&["4.6.0", "4.5.0"]);
    assert_eq!(patch_source(&auth, Some("4.6.0"), "4.7.0"), Some("4.6.0"));
    assert_eq!(patch_source(&auth, Some("4.5.0"), "4.7.0"), Some("4.5.0"));
    assert_eq!(patch_source(&auth, Some("4.4.0"), "4.7.0"), None);
    assert_eq!(patch_source(&auth, Some("4.7.0"), "4.7.0"), None);
    assert_eq!(patch_source(&auth, None, "4.7.0"), None);
    assert_eq!(patch_source(&auth_with(&[]), Some("4.6.0"), "4.7.0"), None);
}

fn varint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn put_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
    varint((field << 3) | 2, out);
    varint(data.len() as u64, out);
    out.extend_from_slice(data);
}

fn put_int(field: u64, v: u64, out: &mut Vec<u8>) {
    varint(field << 3, out);
    varint(v, out);
}

fn encode_chunk(c: &DiffChunk) -> Vec<u8> {
    let mut out = Vec::new();
    put_bytes(1, c.patch_name.as_bytes(), &mut out);
    put_bytes(2, b"4.6.0", &mut out);
    put_bytes(3, b"build", &mut out);
    put_int(4, c.patch_size, &mut out);
    put_bytes(5, b"0123456789abcdef0123456789abcdef", &mut out);
    put_int(6, c.patch_offset, &mut out);
    put_int(7, c.patch_length, &mut out);
    put_bytes(8, c.original_filename.as_bytes(), &mut out);
    put_int(9, c.original_file_length, &mut out);
    put_bytes(10, c.original_md5.as_bytes(), &mut out);
    out
}

fn encode_diff(files: &[DiffFile]) -> Vec<u8> {
    let mut out = Vec::new();
    for f in files {
        let mut file = Vec::new();
        put_bytes(1, f.name.as_bytes(), &mut file);
        put_int(2, f.size, &mut file);
        put_bytes(3, f.md5.as_bytes(), &mut file);
        for (tag, chunk) in &f.chunks {
            let mut entry = Vec::new();
            put_bytes(1, tag.as_bytes(), &mut entry);
            put_bytes(2, &encode_chunk(chunk), &mut entry);
            put_bytes(4, &entry, &mut file);
        }
        put_bytes(1, &file, &mut out);
    }
    let (mut unused, mut list, mut entry) = (Vec::new(), Vec::new(), Vec::new());
    put_bytes(1, b"gone.blk", &mut unused);
    put_int(2, 9, &mut unused);
    put_bytes(1, &unused, &mut list);
    put_bytes(1, b"4.6.0", &mut entry);
    put_bytes(2, &list, &mut entry);
    put_bytes(2, &entry, &mut out);
    out
}

fn diff_chunk(original: &str) -> DiffChunk {
    DiffChunk {
        patch_name: "blob1".to_string(),
        patch_size: 1000,
        patch_offset: 10,
        patch_length: 50,
        original_filename: original.to_string(),
        original_file_length: 3,
        original_md5: md5_hex(b"old"),
    }
}

fn diff_file(asset: &Asset, chunks: Vec<(&str, DiffChunk)>) -> DiffFile {
    DiffFile {
        name: asset.name.clone(),
        size: asset.size,
        md5: asset.md5.clone(),
        chunks: chunks.into_iter().map(|(tag, c)| (tag.to_string(), c)).collect(),
    }
}

#[test]
fn a_patch_list_decodes_from_zstd_protobuf() {
    let asset = asset_of("StarRail_Data/a.block", &[b"new!"]);
    let files = vec![
        diff_file(&asset, vec![("4.6.0", diff_chunk("StarRail_Data/old.block")), ("4.5.0", diff_chunk(""))]),
        DiffFile { name: "untouched.dat".to_string(), size: 7, md5: md5_hex(b"x"), chunks: Vec::new() },
    ];
    let raw = encode_diff(&files);
    assert_eq!(parse_diff(&raw).unwrap(), files);
    let packed = zstd::encode_all(&raw[..], 3).unwrap();
    assert_eq!(decode_diff("m", true, &packed).unwrap(), files);
    assert_eq!(decode_diff("m", false, &raw).unwrap(), files);
    assert!(decode_diff("m", true, b"not zstd").is_err());
    assert!(parse_diff(&raw[..raw.len() - 3]).is_err());
}

fn patch_category(field: &str, from: &[&str]) -> PatchCategory {
    PatchCategory {
        matching_field: field.to_string(),
        manifest_id: format!("manifest_{field}"),
        manifest_url: format!("https://m.example.com/manifest_{field}"),
        manifest_compressed: true,
        diff_prefix: format!("https://d.example.com/diffs/{field}/"),
        diff_suffix: String::new(),
        from: strings(from),
    }
}

#[test]
fn a_changed_file_is_patched_from_the_old_file_it_names() {
    let renamed = asset_of("StarRail_Data/new.block", &[b"new!"]);
    let same = asset_of("GameAssembly.dll", &[b"code", b"more"]);
    let assets = vec![renamed.clone(), same.clone()];
    let files = vec![
        diff_file(&renamed, vec![("4.6.0", diff_chunk("StarRail_Data/old.block"))]),
        diff_file(&same, vec![("4.5.0", diff_chunk("GameAssembly.dll")), ("4.6.0", diff_chunk("GameAssembly.dll"))]),
    ];
    let deltas = deltas_from(&assets, &files, "4.6.0", &patch_category("game", &["4.6.0"]));
    assert_eq!(deltas.len(), 2);
    assert_eq!(deltas[0].patch, Patch::range("https://d.example.com/diffs/game/blob1", 10, 50));
    assert_eq!(deltas[0].bases, vec![Base::new("StarRail_Data/old.block", 3, Hash::parse(&md5_hex(b"old")))]);
    assert_eq!(deltas[0].outputs, vec![Box::<str>::from("StarRail_Data/new.block")]);
    assert_eq!(&*deltas[1].bases[0].path, "GameAssembly.dll");
    assert_eq!(deltas[1].outputs, vec![Box::<str>::from("GameAssembly.dll")]);
}

#[test]
fn files_without_an_agreeing_old_file_stay_on_chunks() {
    let asset = asset_of("a.blk", &[b"new!"]);
    let category = patch_category("game", &["4.6.0"]);
    let none = |file: DiffFile| deltas_from(std::slice::from_ref(&asset), &[file], "4.6.0", &category).is_empty();
    let named = || diff_file(&asset, vec![("4.6.0", diff_chunk("a.blk"))]);

    assert!(none(diff_file(&asset, vec![("4.6.0", diff_chunk(""))])));
    assert!(none(diff_file(&asset, vec![("4.5.0", diff_chunk("a.blk"))])));
    assert!(none(DiffFile { md5: md5_hex(b"other"), ..named() }));
    assert!(none(DiffFile { size: 5, ..named() }));
    assert!(none(DiffFile { name: "b.blk".to_string(), ..named() }));
    assert!(none(diff_file(&asset, vec![("4.6.0", DiffChunk { original_md5: String::new(), ..diff_chunk("a.blk") })])));
    assert!(none(diff_file(&asset, vec![("4.6.0", DiffChunk { patch_offset: 990, ..diff_chunk("a.blk") })])));
    assert!(none(diff_file(&asset, vec![("4.6.0", DiffChunk { patch_length: 0, ..diff_chunk("a.blk") })])));
    assert!(!none(named()));
}

#[test]
fn only_installed_categories_with_stats_for_the_version_are_patched() {
    let (game, added, voice, other_voice) =
        (category("game", "c"), category("10126", "c"), category("en-us", "c"), category("ja-jp", "c"));
    let categories = [&game, &added, &voice, &other_voice];
    let build = PatchBuild {
        tag: "4.7.0".to_string(),
        categories: vec![
            patch_category("game", &["4.6.0", "4.5.0"]),
            patch_category("10126", &["4.6.0"]),
            patch_category("en-us", &["4.5.0"]),
            patch_category("ja-jp", &["4.6.0"]),
        ],
    };
    let fields =
        |picked: Vec<(usize, PatchCategory)>| picked.into_iter().map(|(i, p)| (i, p.matching_field)).collect::<Vec<_>>();
    let recorded = strings(&["game", "en-us"]);
    assert_eq!(fields(patched_categories(&categories, &recorded, &build, "4.6.0")), vec![(0, "game".to_string())]);
    assert_eq!(
        fields(patched_categories(&categories, &recorded, &build, "4.5.0")),
        vec![(0, "game".to_string()), (2, "en-us".to_string())]
    );
    assert_eq!(
        fields(patched_categories(&categories, &[], &build, "4.6.0")),
        vec![(0, "game".to_string()), (1, "10126".to_string()), (3, "ja-jp".to_string())]
    );
    let empty = PatchBuild { tag: String::new(), categories: Vec::new() };
    assert!(patched_categories(&categories, &recorded, &empty, "4.6.0").is_empty());
}

#[test]
fn a_patch_build_lists_its_categories_and_source_versions() {
    let body = serde_json::json!({
        "retcode": 0,
        "data": {
            "tag": "4.7.0",
            "manifests": [
                {
                    "manifest": { "id": "manifest_a" },
                    "diff_download": { "compression": 1, "url_prefix": "https://d.example.com/diffs/10049", "url_suffix": "" },
                    "manifest_download": { "compression": 1, "url_prefix": "https://m.example.com/manifests/", "url_suffix": "" },
                    "matching_field": "game",
                    "stats": { "4.6.0": { "compressed_size": "10" } }
                },
                {
                    "manifest": { "id": "manifest_b" },
                    "diff_download": { "url_prefix": "https://d.example.com/diffs/10050" },
                    "manifest_download": { "compression": 0, "url_prefix": "https://m.example.com/manifests" },
                    "matching_field": "10126",
                    "stats": {}
                },
                { "manifest": { "id": "broken" }, "matching_field": "en-us" }
            ]
        }
    });
    let build = parse_patch_build(&body).unwrap();
    assert_eq!(build.tag, "4.7.0");
    assert_eq!(build.categories.len(), 2);
    let game = &build.categories[0];
    assert_eq!(game.manifest_url, "https://m.example.com/manifests/manifest_a");
    assert!(game.manifest_compressed);
    assert_eq!(game.diff_prefix, "https://d.example.com/diffs/10049");
    assert_eq!(game.from, strings(&["4.6.0"]));
    assert!(!build.categories[1].manifest_compressed);
    assert!(build.categories[1].from.is_empty());

    let none = parse_patch_build(&serde_json::json!({ "data": { "tag": "", "manifests": [] } })).unwrap();
    assert!(none.categories.is_empty());
    assert!(parse_patch_build(&serde_json::json!({ "retcode": -1, "message": "nope", "data": null })).is_err());
}
