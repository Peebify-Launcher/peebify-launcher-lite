// ------------ Patch Updates ------------
// The binary patches published beside the resource list (`lastdiff.bin`), and the deltas an update takes from them: a
// patch is used when the installed file is the recorded old object and the patch is small next to the new file.
use std::collections::HashMap;

use crate::backend::downloads::extract;
use crate::backend::downloads::manifest::{Base, Delta, Entry, Hash, Patch};
use crate::backend::downloads::members;
use crate::backend::downloads::validator::RecordEntry;
use crate::backend::system::fs_util::{manifest_key, md5_hex};
use super::{attribute, decode_container, object_url, tags, MAX_LIST_BYTES};

const LASTDIFF_MEMBER: &str = "lastdiff.bin";
const MAX_PATCH_SHARE: (u64, u64) = (3, 5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Object {
    pub(super) md5: [u8; 16],
    pub(super) size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Diff {
    pub(super) old: Object,
    pub(super) new: Object,
    pub(super) patch: Object,
    pub(super) section: Option<String>,
}

// Reads an md5-dot-size object name, or None when either half is malformed.
fn object(text: &str) -> Option<Object> {
    let (md5, size) = text.trim().rsplit_once('.')?;
    let mut bytes = [0u8; 16];
    hex::decode_to_slice(md5, &mut bytes).ok()?;
    Some(Object { md5: bytes, size: size.parse().ok()? })
}

// Parses the patch list into diffs with their voice section, skipping unreadable patches.
pub(super) fn parse_lastdiff(xml: &str) -> Vec<Diff> {
    let mut section: Option<String> = None;
    let mut diffs = Vec::new();
    let mut bad = 0usize;
    for (name, body, _, closing) in tags(xml) {
        match (name, closing) {
            ("Section", false) => section = Some(attribute(body, "resversion").unwrap_or_default().to_string()),
            ("Section", true) => section = None,
            ("Patch", false) => {
                let read = |name| attribute(body, name).and_then(object);
                match (read("oldfile"), read("newfile"), read("patch")) {
                    (Some(old), Some(new), Some(patch)) if patch.size > 0 => {
                        diffs.push(Diff { old, new, patch, section: section.clone() })
                    }
                    _ => bad += 1,
                }
            }
            _ => {}
        }
    }
    if bad > 0 {
        log::warn!("nte: {bad} patch(es) in lastdiff.bin could not be read and are not used");
    }
    diffs
}

// Decodes and checks the patch list from the list zip, giving no patches on any failure.
pub(super) fn read_lastdiff(archive: Vec<u8>, key: &[u8; 16], expected: Option<&str>) -> Vec<Diff> {
    let decoded = members::read_member(archive, LASTDIFF_MEMBER, MAX_LIST_BYTES).and_then(|raw| decode_container(&raw, key));
    let xml = match decoded {
        Ok(xml) => xml,
        Err(e) => {
            log::warn!("nte: no patch list, updates download whole files: {e}");
            return Vec::new();
        }
    };
    if let Some(expected) = expected {
        let got = md5_hex(&xml);
        if got != expected {
            log::warn!("nte: the patch list digest {got} does not match the {expected} config.xml gives; patches are not used");
            return Vec::new();
        }
    }
    match String::from_utf8(xml) {
        Ok(text) => parse_lastdiff(&text),
        Err(e) => {
            log::warn!("nte: the patch list is not valid UTF-8 ({e}); patches are not used");
            Vec::new()
        }
    }
}

// Tells whether a patch is at most three fifths of the new file's size.
fn worth_it(patch: u64, size: u64) -> bool {
    patch.saturating_mul(MAX_PATCH_SHARE.1) <= size.saturating_mul(MAX_PATCH_SHARE.0)
}

pub(super) struct Selection {
    pub(super) deltas: Vec<Delta>,
    pub(super) too_big: usize,
}

// Picks a patch for each file whose recorded copy is its old object and whose pack is installed.
pub(super) fn select<'a>(
    diffs: &[Diff],
    sections: &[(String, String)],
    files: impl IntoIterator<Item = (&'a str, &'a Entry)>,
    recorded: &[RecordEntry],
    installed: &[String],
    base: &str,
) -> Selection {
    let mut selection = Selection { deltas: Vec::new(), too_big: 0 };
    if diffs.is_empty() || recorded.is_empty() {
        return selection;
    }
    let old: HashMap<String, &RecordEntry> = recorded.iter().map(|file| (manifest_key(&file.path), file)).collect();
    let voices: HashMap<&str, &str> = sections.iter().map(|(version, tag)| (version.as_str(), tag.as_str())).collect();
    let mut by_new: HashMap<Object, Vec<&Diff>> = HashMap::new();
    for diff in diffs {
        by_new.entry(diff.new).or_default().push(diff);
    }
    let applies = |diff: &Diff, tag: &str| match diff.section.as_deref() {
        None => true,
        Some(version) => voices.get(version) == Some(&tag) && (installed.is_empty() || installed.iter().any(|t| t == tag)),
    };
    for (tag, entry) in files {
        let Hash::Md5(md5) = entry.hash else {
            continue;
        };
        let Some(was) = old.get(&manifest_key(&entry.path)) else {
            continue;
        };
        let Hash::Md5(was_md5) = Hash::parse(&was.hash) else {
            continue;
        };
        let (new, from) = (Object { md5, size: entry.size }, Object { md5: was_md5, size: was.size });
        if new == from {
            continue;
        }
        let Some(diff) = by_new.get(&new).and_then(|found| found.iter().find(|d| d.old == from && applies(d, tag))) else {
            continue;
        };
        if !worth_it(diff.patch.size, entry.size) {
            selection.too_big += 1;
            continue;
        }
        let patch = &diff.patch;
        selection.deltas.push(Delta::single(
            Patch::whole(object_url(base, &hex::encode(patch.md5), patch.size), patch.size, Hash::Md5(patch.md5)),
            Base::new(entry.path.clone(), from.size, Hash::Md5(from.md5)),
            entry.path.clone(),
            extract::hpatchz_patcher(),
        ));
    }
    selection
}

#[cfg(test)]
mod tests {
    use crate::backend::downloads::manifest::Source;
    use super::*;

    const BASE: &str = "https://cdn.example/PC_150";
    const OLD: &str = "d51e240ea0935ae807a6e2bda01705c5";
    const NEW: &str = "2fe7737c5ee0cb465dd214a07d59f372";
    const PATCH: &str = "4b722df4bf5fd4f63b7407734dcabaa1";
    const VOICE_OLD: &str = "e0320e641218a9ecc0fe33a9a0eecae2";
    const VOICE_NEW: &str = "510045ff1a80daf344298da7c3ad2803";
    const VOICE_PATCH: &str = "5566025e41106fc1c36557acf7145fde";

    fn md5(text: &str) -> [u8; 16] {
        let mut bytes = [0u8; 16];
        hex::decode_to_slice(text, &mut bytes).unwrap();
        bytes
    }

    fn entry(path: &str, md5_text: &str, size: u64) -> Entry {
        Entry { path: path.into(), size, hash: Hash::Md5(md5(md5_text)), source: Source::Url("".into()), live: true }
    }

    fn recorded(path: &str, md5_text: &str, size: u64) -> RecordEntry {
        RecordEntry { path: path.to_string(), size, hash: md5_text.to_string(), mtime: Some(1) }
    }

    fn sample() -> String {
        format!(
            r#"<?xml version="1.0" ?>
<PatchList>
	<Patch oldfile="{OLD}.1000" newfile="{NEW}.1100" patch="{PATCH}.100" v="caede9"/>
	<Patch oldfile="{NEW}.1100" newfile="{OLD}.1000" patch="{PATCH}.900" v="caede9">
		<Block index="0" start="0" size="900" md5="{PATCH}"/>
	</Patch>
	<Patch oldfile="broken" newfile="{NEW}.1100" patch="{PATCH}.1" v="x"/>
	<Section resversion="0.104.4">
		<Patch oldfile="{VOICE_OLD}.500" newfile="{VOICE_NEW}.600" patch="{VOICE_PATCH}.50" v="a19166"/>
	</Section>
	<Section resversion="0.103.4"/>
</PatchList>"#
        )
    }

    fn sections() -> Vec<(String, String)> {
        vec![("0.104.4".into(), "pakchunk104".into()), ("0.103.4".into(), "pakchunk103".into())]
    }

    #[test]
    fn the_patch_list_reads_patches_blocks_and_voice_sections() {
        let diffs = parse_lastdiff(&sample());
        assert_eq!(diffs.len(), 3, "the unreadable patch is dropped");
        assert_eq!(diffs[0].old, Object { md5: md5(OLD), size: 1000 });
        assert_eq!(diffs[0].new, Object { md5: md5(NEW), size: 1100 });
        assert_eq!(diffs[0].patch, Object { md5: md5(PATCH), size: 100 });
        assert_eq!(diffs[0].section, None);
        assert_eq!(diffs[1].patch.size, 900);
        assert_eq!(diffs[1].section, None, "blocks inside a patch do not open a section");
        assert_eq!(diffs[2].section.as_deref(), Some("0.104.4"));
        assert!(parse_lastdiff("not xml").is_empty());
    }

    #[test]
    fn a_patch_is_used_when_the_recorded_file_is_its_old_object() {
        let diffs = parse_lastdiff(&sample());
        let files = [entry("Paks/a.pak", NEW, 1100), entry("Paks/b.pak", NEW, 1100), entry("Paks/c.pak", NEW, 1100)];
        let record = [recorded("paks/A.pak", OLD, 1000), recorded("Paks/b.pak", OLD, 999), recorded("Paks/c.pak", NEW, 1100)];
        let listed = files.iter().map(|e| ("baseTag", e));
        let chosen = select(&diffs, &sections(), listed, &record, &[], BASE);
        assert_eq!(chosen.deltas.len(), 1, "only the file whose recorded md5 and size match the old object");
        let delta = &chosen.deltas[0];
        assert_eq!(delta.outputs, vec![Box::<str>::from("Paks/a.pak")]);
        assert_eq!(delta.bases, vec![Base::new("Paks/a.pak", 1000, Hash::Md5(md5(OLD)))]);
        assert_eq!(delta.patch, Patch::whole(format!("{BASE}/Res/4/{PATCH}.100"), 100, Hash::Md5(md5(PATCH))));
    }

    #[test]
    fn a_patch_over_sixty_percent_of_the_new_file_is_not_used() {
        assert!(worth_it(60, 100));
        assert!(!worth_it(61, 100));
        assert!(worth_it(0, 0));
        let diffs = parse_lastdiff(&sample());
        let files = [entry("a.pak", OLD, 1000)];
        let chosen = select(&diffs, &[], files.iter().map(|e| ("baseTag", e)), &[recorded("a.pak", NEW, 1100)], &[], BASE);
        assert!(chosen.deltas.is_empty());
        assert_eq!(chosen.too_big, 1);
    }

    #[test]
    fn no_record_or_no_patch_list_gives_no_delta() {
        let diffs = parse_lastdiff(&sample());
        let files = [entry("a.pak", NEW, 1100)];
        assert!(select(&diffs, &[], files.iter().map(|e| ("baseTag", e)), &[], &[], BASE).deltas.is_empty());
        assert!(select(&[], &[], files.iter().map(|e| ("baseTag", e)), &[recorded("a.pak", OLD, 1000)], &[], BASE).deltas.is_empty());
        let unhashed = [Entry { hash: Hash::None, ..entry("a.pak", NEW, 1100) }];
        assert!(select(&diffs, &[], unhashed.iter().map(|e| ("baseTag", e)), &[recorded("a.pak", OLD, 1000)], &[], BASE).deltas.is_empty());
    }

    #[test]
    fn voice_section_patches_apply_only_to_their_installed_voice_pack() {
        let diffs = parse_lastdiff(&sample());
        let voice = entry("TagPatchPaks/pakchunk104-Windows_0_P.pak", VOICE_NEW, 600);
        let record = [recorded("TagPatchPaks/pakchunk104-Windows_0_P.pak", VOICE_OLD, 500)];
        let run = |tag: &'static str, installed: &[String]| select(&diffs, &sections(), [(tag, &voice)], &record, installed, BASE).deltas.len();
        assert_eq!(run("pakchunk104", &["baseTag".into(), "pakchunk104".into()]), 1);
        assert_eq!(run("pakchunk104", &[]), 1, "a record without groups still matches by tag");
        assert_eq!(run("pakchunk104", &["baseTag".into(), "pakchunk103".into()]), 0, "the pack is not installed");
        assert_eq!(run("pakchunk103", &[]), 0, "the section belongs to another pack");
        assert_eq!(run("baseTag", &[]), 0);
        assert_eq!(select(&diffs, &[], [("pakchunk104", &voice)], &record, &[], BASE).deltas.len(), 0, "an unknown section is never used");
    }

    #[test]
    fn a_patch_object_sits_beside_the_game_files() {
        assert_eq!(object_url(BASE, PATCH, 67985333), format!("{BASE}/Res/4/{PATCH}.67985333"));
        assert_eq!(object(&format!("{PATCH}.67985333")), Some(Object { md5: md5(PATCH), size: 67985333 }));
        assert_eq!(object("nodot"), None);
        assert_eq!(object(&format!("{PATCH}.x")), None);
    }
}
