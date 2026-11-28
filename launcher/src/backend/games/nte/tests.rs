// ------------ Neverness to Everness Tests ------------
// The resource list read into whole files, blocks written in place and pak ranges, update patches, the launcher
// feed, and branch redirects.

use super::*;

const BASE: &str = "https://cdn.example/publish_PC";
const MD5_A: &str = "0cc175b9c0f1b6a831c399e269772661";
const MD5_B: &str = "92eb5ffee6ae2fec3ad71c777531578f";

fn parsed(xml: &str) -> Vec<(String, Entry)> {
    parse_reslist(xml, BASE).unwrap().items
}

#[test]
fn files_belong_to_the_group_they_are_listed_in_not_the_one_they_are_nested_in() {
    let xml = format!(
        r#"<ResList version="7">
            <Res filename="Base/a.pak" filesize="1" md5="{MD5_A}"/>
            <BaseVersion>
                <Res filename="Base/b.pak" filesize="2" md5="{MD5_A}"/>
            </BaseVersion>
            <BaseVersion tag="baseTag">
                <Res filename="Base/c.pak" filesize="3" md5="{MD5_A}"/>
            </BaseVersion>
            <BaseVersion tag="pakchunk102">
                <Res filename="Voice/en.pak" filesize="4" md5="{MD5_A}"/>
                <BaseVersion>
                    <Res filename="Voice/en2.pak" filesize="5" md5="{MD5_A}"/>
                </BaseVersion>
            </BaseVersion>
        </ResList>"#
    );
    let list = parse_reslist(&xml, BASE).unwrap();
    let tagged: Vec<(&str, &str)> = list.items.iter().map(|(tag, e)| (&*e.path, tag.as_str())).collect();
    assert_eq!(
        tagged,
        vec![
            ("Base/a.pak", BASE_TAG),
            ("Base/b.pak", BASE_TAG),
            ("Base/c.pak", BASE_TAG),
            ("Voice/en.pak", "pakchunk102"),
            ("Voice/en2.pak", "pakchunk102"),
        ]
    );
    assert_eq!(list.tag_totals(), vec![(BASE_TAG.to_string(), 6, 3), ("pakchunk102".to_string(), 9, 2)]);

    let picks = |picked: Option<&[String]>| manifest_of("7".into(), vec![], &list, vec![], picked);
    let all = picks(None);
    assert_eq!((all.entries.len(), all.groups.as_slice()), (5, &[BASE_TAG.to_string(), "pakchunk102".to_string()][..]));
    let base_only = picks(Some(&[]));
    assert_eq!((base_only.entries.len(), base_only.groups.as_slice()), (3, &[BASE_TAG.to_string()][..]));
}

#[test]
fn an_update_patches_recorded_files_of_the_packs_it_keeps() {
    let xml = format!(
        r#"<ResList version="2">
            <Res filename="a.pak" filesize="10" md5="{MD5_B}"/>
            <BaseVersion version="0.102.4" tag="pakchunk102">
                <Res filename="v.pak" filesize="10" md5="{MD5_B}"/>
            </BaseVersion>
        </ResList>"#
    );
    let mut list = parse_reslist(&xml, BASE).unwrap();
    assert_eq!(list.sections, vec![("0.102.4".to_string(), "pakchunk102".to_string())]);
    list.diffs = patch::parse_lastdiff(&format!(
        r#"<PatchList><Patch oldfile="{MD5_A}.8" newfile="{MD5_B}.10" patch="{MD5_A}.2"/>
            <Section resversion="0.102.4"><Patch oldfile="{MD5_A}.9" newfile="{MD5_B}.10" patch="{MD5_B}.3"/></Section></PatchList>"#
    ));
    let record: Record = serde_json::from_value(json!({
        "format": "test", "version": "1", "groups": [BASE_TAG, "pakchunk102"],
        "files": [{ "path": "a.pak", "size": 8, "hash": MD5_A }, { "path": "v.pak", "size": 9, "hash": MD5_A }]
    }))
    .unwrap();
    let outputs = |picked: Option<&[String]>| {
        let manifest = manifest_of("2".into(), vec![], &list, vec![], picked);
        update_patches(&list, &manifest, &record, BASE).into_iter().flat_map(|d| d.outputs).collect::<Vec<_>>()
    };
    assert_eq!(outputs(None), vec![Box::<str>::from("a.pak"), "v.pak".into()]);
    assert_eq!(outputs(Some(&[])), vec![Box::<str>::from("a.pak")], "a pack the update drops gets no patch");
    assert!(update_patches(&list, &manifest_of("2".into(), vec![], &list, vec![], None), &Record::default(), BASE).is_empty());
}

#[test]
fn a_list_becomes_whole_files_blocks_written_in_place_and_ranges_of_a_pak() {
    let xml = format!(
        r#"<ResList version="1">
            <Res filename="whole.bin" filesize="10" md5="{MD5_A}"/>
            <Res filename="empty.bin" filesize="0" md5="{MD5_A}"/>
            <Res filename="blocks.pak" filesize="10" md5="{MD5_A}">
                <Block start="5" size="5" md5="{MD5_B}"/>
                <Block start="0" size="5" md5="{MD5_A}"/>
            </Res>
            <Res filename="gap.pak" filesize="10" md5="{MD5_A}">
                <Block start="0" size="5" md5="{MD5_A}"/>
            </Res>
            <Pak md5="{MD5_B}" filesize="1000">
                <Entry name="\Content\x.uasset" offset="40" size="7" md5="{MD5_A}"/>
            </Pak>
        </ResList>"#
    );
    let sources: Vec<Source> = parsed(&xml).into_iter().map(|(_, e)| e.source).collect();
    let whole = format!("{BASE}/Res/0/{MD5_A}.10");
    assert_eq!(sources[0], Source::Url(whole.clone().into()));
    assert!(matches!(&sources[1], Source::Segments { parts, .. } if parts.is_empty()));
    match &sources[2] {
        Source::Segments { object, parts } => {
            assert_eq!(**object, *whole);
            assert_eq!(parts.iter().map(|p| (p.src, p.dst, p.size)).collect::<Vec<_>>(), vec![(0, 0, 5), (5, 5, 5)]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(sources[3], Source::Url(whole.into()), "blocks that leave a gap fall back to the whole file");
    let Source::Segments { object, parts } = &sources[4] else { panic!() };
    assert_eq!(**object, *format!("{BASE}/Res/9/{MD5_B}.1000"));
    assert_eq!((parts[0].src, parts[0].dst, parts[0].size), (40, 0, 7));
    assert_eq!(&*parsed(&xml)[4].1.path, "Content/x.uasset");
}

#[test]
fn the_launcher_feed_lists_one_zip_per_runtime_file() {
    let xml = format!(
        r#"<Manifest><Url BaseUrl="https://dl.example/launcher/"/><ProductVersion Version="2.1"/>
            <File Path="bin\cef.dll" Size="9" Checksum="{MD5_A}" ZipSize="4" ZipChecksum="{MD5_B}"/>
            <File Path="qml/Flat/plugins.qmltypes" Size="0" Checksum="{MD5_A}" ZipSize="158" ZipChecksum="{MD5_B}"/></Manifest>"#
    );
    let files = parse_launcher_manifest(&xml).unwrap();
    assert_eq!(&*files[0].path, "NTEGlobal/bin/cef.dll");
    assert_eq!(files[0].url(), "https://dl.example/launcher/2.1/bin/cef.dll.zip");
    assert_eq!((files[0].size, files[0].fetch_size()), (9, 4));
    assert_eq!(files[0].hash, Hash::Md5(md5_bytes(MD5_A, "test").unwrap()));
    assert_eq!(files[1].hash, Hash::None, "an empty runtime file is checked by size, its listed checksum is wrong");
    assert!(parse_launcher_manifest("<Manifest/>").is_err());
}

#[test]
fn a_pinned_container_still_decodes() {
    let raw = hex::decode(
        "50617463686572584d4c300017000000f396f7631f828281094c269cf67fd3ee745c86fb8d0e846fcf1e681eca909320",
    )
    .unwrap();
    assert_eq!(decode_container(&raw, &[0x11; 16]).unwrap(), b"<ResourceList kat='1'/>".to_vec());
    assert!(decode_container(&raw, &[0x12; 16]).is_err());
}

fn encoded(json: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(json)
}

#[test]
fn an_old_branch_points_at_the_one_now_published() {
    let config = encoded(
        r#"{"appVersion":"0.0","gameResUrl":["https://ntecdn1.perfectworld.com/clientRes","https://ntecdn2.perfectworld.com/clientRes/"],"branchName":"PC_140","appId":"3000001"}"#,
    );
    let xml = format!(
        "<config><ResVersion>1.3.10</ResVersion><ResConfig>{config}</ResConfig><Extra><listHash>{MD5_A}</listHash></Extra></config>"
    );
    let feed = parse_config(&xml);
    assert_eq!(feed.res_version.as_deref(), Some("1.3.10"));
    assert_eq!(feed.list_hash.as_deref(), Some(MD5_A));
    assert_eq!(
        feed.redirect,
        Some(Redirect {
            branch: "PC_140".into(),
            roots: vec![
                "https://ntecdn1.perfectworld.com/clientRes".into(),
                "https://ntecdn2.perfectworld.com/clientRes".into()
            ],
        })
    );
    assert_eq!(
        bases_of(&feed.redirect.unwrap().roots, "PC_140"),
        vec![
            "https://ntecdn1.perfectworld.com/clientRes/PC_140".to_string(),
            "https://ntecdn2.perfectworld.com/clientRes/PC_140".to_string()
        ]
    );
}

#[test]
fn the_published_branch_has_no_redirect_and_bad_ones_are_ignored() {
    let feed = parse_config(&format!("<config><ResVersion>1.4.5</ResVersion><listHash>{MD5_B}</listHash><diffHash>{MD5_A}</diffHash></config>"));
    assert_eq!(
        feed,
        Feed { res_version: Some("1.4.5".into()), list_hash: Some(MD5_B.into()), diff_hash: Some(MD5_A.into()), redirect: None }
    );
    for json in [
        r#"{"branchName":"../../etc"}"#,
        r#"{"branchName":""}"#,
        r#"{"gameResUrl":["https://x.example"]}"#,
    ] {
        assert_eq!(parse_redirect(&encoded(json)), None, "{json}");
    }
    assert_eq!(parse_redirect("not base64!"), None);
    let insecure = parse_redirect(&encoded(r#"{"branchName":"PC_150","gameResUrl":["http://x.example/clientRes"]}"#)).unwrap();
    assert!(insecure.roots.is_empty(), "only https roots are taken");
    assert_eq!(parse_config("<config/>"), Feed { res_version: None, list_hash: None, diff_hash: None, redirect: None });
}
