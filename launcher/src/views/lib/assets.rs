// ------------ Assets ------------
// The files of the crate's assets folder built into the launcher, found by the path the views write.
// The AVIF stills ship as WebP files of the same name, so an AVIF path still finds them.

use peebify_ui::image::Source;

macro_rules! embedded {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/", $path)) as &[u8])),*]
    };
}

const FILES: &[(&str, &[u8])] = embedded![
    "icons/about-banner.webp",
    "icons/app.png",
    "icons/arknights.webp",
    "icons/bd2.webp",
    "icons/bluearchive.webp",
    "icons/credits/acheuy.webp",
    "icons/credits/blackwolf.webp",
    "icons/credits/blueheisenberg.webp",
    "icons/credits/leotorrez.webp",
    "icons/credits/mrflashstudio.webp",
    "icons/credits/spectrumqt.webp",
    "icons/dna.webp",
    "icons/endfield.webp",
    "icons/genshin.webp",
    "icons/gf1.webp",
    "icons/gfl2.webp",
    "icons/honkai3d.webp",
    "icons/honkaistarrail.webp",
    "icons/nte.webp",
    "icons/punishing.webp",
    "icons/re1999.webp",
    "icons/socials/accounts.webp",
    "icons/socials/lunite.webp",
    "icons/taimanin.webp",
    "icons/wallpaper_arknights_noneanimated.webp",
    "icons/wallpaper_bd2_noneanimated.webp",
    "icons/wallpaper_bluearchive_noneanimated.webp",
    "icons/wallpaper_dna_noneanimated.webp",
    "icons/wallpaper_endfield_noneanimated.webp",
    "icons/wallpaper_genshin_noneanimated.webp",
    "icons/wallpaper_gf1_noneanimated.webp",
    "icons/wallpaper_gfl2_noneanimated.webp",
    "icons/wallpaper_hi3_noneanimated.webp",
    "icons/wallpaper_honkaistarrail_noneanimated.webp",
    "icons/wallpaper_nte_noneanimated.webp",
    "icons/wallpaper_pgr_noneanimated.webp",
    "icons/wallpaper_re1999_noneanimated.webp",
    "icons/wallpaper_taimanin_noneanimated.webp",
    "icons/wallpaper_wuwa_noneanimated.webp",
    "icons/wallpaper_zzz_noneanimated.webp",
    "icons/wuwa.webp",
    "icons/zzz.webp",
];

// Finds a built-in file by path, with or without a leading slash, trying the WebP twin of an AVIF name.
fn entry(path: &str) -> Option<(&'static str, &'static [u8])> {
    let path = path.strip_prefix('/').unwrap_or(path);
    let found = |wanted: &str| FILES.iter().find(|(name, _)| *name == wanted).copied();
    found(path).or_else(|| path.strip_suffix(".avif").and_then(|stem| found(&format!("{stem}.webp"))))
}

// Returns the bytes of a built-in file, or nothing when no such file is built in.
pub fn get(path: &str) -> Option<&'static [u8]> {
    entry(path).map(|(_, bytes)| bytes)
}

// Returns a built-in file as an image source keyed by its name, or nothing when it is missing.
pub fn source(path: &str) -> Option<Source> {
    entry(path).map(|(key, bytes)| Source::Embedded { key, bytes })
}

// ------------ Tests ------------
// The table holds every file of launcher/assets and nothing else, byte for byte, and a path is found with or
// without its leading slash and by its AVIF name.

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    fn collect(root: &Path, folder: &Path, found: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(root, &path, found);
            } else {
                let relative = path.strip_prefix(root).unwrap();
                let parts: Vec<String> = relative.iter().map(|part| part.to_string_lossy().into_owned()).collect();
                found.insert(parts.join("/"));
            }
        }
    }

    #[test]
    fn every_public_file_is_built_in_unchanged() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let mut on_disk = BTreeSet::new();
        collect(&root, &root, &mut on_disk);
        let listed: BTreeSet<String> = FILES.iter().map(|(name, _)| name.to_string()).collect();
        assert_eq!(listed.len(), FILES.len(), "a file is listed twice");
        assert_eq!(on_disk, listed);
        for (name, bytes) in FILES {
            assert_eq!(std::fs::read(root.join(name)).unwrap(), *bytes, "{name}");
        }
    }

    #[test]
    fn a_path_is_found_as_the_web_writes_it() {
        assert_eq!(get("/icons/app.png"), get("icons/app.png"));
        assert!(get("/icons/app.png").is_some_and(|bytes| bytes.starts_with(b"\x89PNG")));
        let still = get("/icons/wallpaper_dna_noneanimated.avif");
        assert!(still.is_some() && still == get("icons/wallpaper_dna_noneanimated.webp"));
        assert_eq!(get("/icons/about-banner.avif"), get("/icons/about-banner.webp"));
        assert_eq!(get("/icons/missing.webp"), None);
        assert_eq!(get("//icons/app.png"), None);
        let Some(Source::Embedded { key, bytes }) = source("/icons/wuwa.webp") else {
            panic!("the wuwa icon is not built in");
        };
        assert_eq!((key, bytes), ("icons/wuwa.webp", get("icons/wuwa.webp").unwrap()));
    }
}
