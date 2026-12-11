// ------------ Assets And Motion ------------
// Every picture the views show (built-in files, icons, a game's wallpaper, pictures from the web), and the
// shared springs, eases, timings, Interface size phases and drag-to-reorder rules.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use peebify_ui::event::{Event, Hit, Input, Key, LayerId};
use peebify_ui::image::Source;
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{BoxLook, Content, Dim, Edges, Fill, Position, Style};
use peebify_ui::motion::{self, Timed};
use peebify_ui::scene::{NodeId, Property};
use peebify_ui::spring::{Driven, Motion, Spring};
use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;
use peebify_ui::{window, Curve};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};

use crate::backend::system::fs_util::ui_may_open;
use crate::views::VEIL;
use crate::views::app::{self, Cx, Screens};
use crate::views::data::{game, GameId};
use crate::views::ipc::{MediaSlice, MediaType, RemoteMedia};

// ------------ Pictures ------------
// Every picture the views show: the built-in files, the Lucide icons and brand marks, which icon or wallpaper a
// game wears, and pictures fetched from the web.

// ------------ Built-in Files ------------
// The files of the crate's assets folder built into the launcher, found by the path the views write.
// The AVIF stills ship as WebP files of the same name, so an AVIF path still finds them.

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
    "icons/petitplanet.webp",
    "icons/punishing.webp",
    "icons/re1999.webp",
    "icons/silverpalace.webp",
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
    "icons/wallpaper_petitplanet_noneanimated.webp",
    "icons/wallpaper_pgr_noneanimated.webp",
    "icons/wallpaper_re1999_noneanimated.webp",
    "icons/wallpaper_silverpalace_noneanimated.webp",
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

// ------------ Lucide Icons ------------
// Path data for every Lucide icon the views draw, under ISC (some Feather icons under MIT, see lucide-LICENSE.txt).
// Also the overlay's capture marks and the filled brand marks of Home and About.

// ------------ Lucide ------------
// One const per icon, stroked and never filled, in the 24 view with width 2 and round caps and joins.
// Circles, rects, lines and polylines are written as path data, one string per element.

pub const ACTIVITY: &[&str] = &[
    "M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2",
];
pub const ALERT_TRIANGLE: &[&str] = &[
    "m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3",
    "M12 9v4",
    "M12 17h.01",
];
pub const APP_WINDOW: &[&str] = &[
    "M4 4H20a2 2 0 0 1 2 2V18a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V6a2 2 0 0 1 2 -2Z",
    "M10 4v4",
    "M2 8h20",
    "M6 4v4",
];
pub const ARCHIVE: &[&str] = &[
    "M3 3H21a1 1 0 0 1 1 1V7a1 1 0 0 1 -1 1H3a1 1 0 0 1 -1 -1V4a1 1 0 0 1 1 -1Z",
    "M4 8v11a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8",
    "M10 12h4",
];
pub const ARROW_DOWN_TO_LINE: &[&str] = &["M12 17V3", "m6 11 6 6 6-6", "M19 21H5"];
pub const ARROW_LEFT: &[&str] = &["m12 19-7-7 7-7", "M19 12H5"];
pub const ARROW_RIGHT: &[&str] = &["M5 12h14", "m12 5 7 7-7 7"];
pub const ARROW_UP_CIRCLE: &[&str] = &["M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0Z", "m16 12-4-4-4 4", "M12 16V8"];
pub const ARROW_UP_RIGHT: &[&str] = &["M7 7h10v10", "M7 17 17 7"];
pub const ARROW_UP_TO_LINE: &[&str] = &["M5 3h14", "m18 13-6-6-6 6", "M12 7v14"];
pub const BELL: &[&str] = &[
    "M10.268 21a2 2 0 0 0 3.464 0",
    "M3.262 15.326A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326",
];
pub const BOOK_OPEN: &[&str] = &[
    "M12 5v16",
    "M20.001 19A2 2 0 0022 17V5a2 2 0 00-1.999-2L16 3.002A5 5 0 0012 5a5 5 0 00-4-2H4a2 2 0 00-2 2v12a2 2 0 001.999 2H8a5 5 0 014 2 5 5 0 014-2z",
];
pub const CALENDAR_CLOCK: &[&str] = &[
    "M16 14v2.2l1.6 1",
    "M16 2v3",
    "M21 7.338V5a2 2 0 00-2-2H5a2 2 0 00-2 2v14a2 2 0 002 2h2.338",
    "M3 9h5.859",
    "M8 2v3",
    "M10 16a6 6 0 1 0 12 0a6 6 0 1 0 -12 0Z",
];
pub const CHECK: &[&str] = &["M20 6 9 17l-5-5"];
pub const CHECK_CIRCLE_2: &[&str] = &["M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0Z", "m16 9-5.5 5.5L8 12"];
pub const CHECK_SQUARE: &[&str] = &[
    "M21 10.656V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h12.344",
    "m9 11 3 3L22 4",
];
pub const CHEVRON_DOWN: &[&str] = &["m6 9 6 6 6-6"];
pub const CHEVRON_LEFT: &[&str] = &["m15 18-6-6 6-6"];
pub const CHEVRON_RIGHT: &[&str] = &["m9 18 6-6-6-6"];
pub const CHEVRON_UP: &[&str] = &["m18 15-6-6-6 6"];
pub const CHEVRONS_UP: &[&str] = &["m17 11-5-5-5 5", "m17 18-5-5-5 5"];
pub const CIRCLE_DASHED: &[&str] = &[
    "M10.1 2.182a10 10 0 0 1 3.8 0",
    "M13.9 21.818a10 10 0 0 1-3.8 0",
    "M17.609 3.721a10 10 0 0 1 2.69 2.7",
    "M2.182 13.9a10 10 0 0 1 0-3.8",
    "M20.279 17.609a10 10 0 0 1-2.7 2.69",
    "M21.818 10.1a10 10 0 0 1 0 3.8",
    "M3.721 6.391a10 10 0 0 1 2.7-2.69",
    "M6.391 20.279a10 10 0 0 1-2.69-2.7",
];
pub const CLOCK: &[&str] = &["M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0Z", "M12 6v6l4 2"];
pub const CLOCK_4: &[&str] = &["M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0Z", "M12 6v6l4 2"];
pub const CLOUD: &[&str] = &["M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9Z"];
pub const CLOUD_OFF: &[&str] = &[
    "M10.94 5.274A7 7 0 0 1 15.71 10h1.79a4.5 4.5 0 0 1 4.222 6.057",
    "M18.796 18.81A4.5 4.5 0 0 1 17.5 19H9A7 7 0 0 1 5.79 5.78",
    "m2 2 20 20",
];
pub const COPY: &[&str] = &[
    "M10 8H20a2 2 0 0 1 2 2V20a2 2 0 0 1 -2 2H10a2 2 0 0 1 -2 -2V10a2 2 0 0 1 2 -2Z",
    "M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2",
];
pub const CPU: &[&str] = &[
    "M12 20v2",
    "M12 2v2",
    "M17 20v2",
    "M17 2v2",
    "M2 12h2",
    "M2 17h2",
    "M2 7h2",
    "M20 12h2",
    "M20 17h2",
    "M20 7h2",
    "M7 20v2",
    "M7 2v2",
    "M6 4H18a2 2 0 0 1 2 2V18a2 2 0 0 1 -2 2H6a2 2 0 0 1 -2 -2V6a2 2 0 0 1 2 -2Z",
    "M9 8H15a1 1 0 0 1 1 1V15a1 1 0 0 1 -1 1H9a1 1 0 0 1 -1 -1V9a1 1 0 0 1 1 -1Z",
];
pub const DOWNLOAD: &[&str] = &["M12 15V3", "M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4", "m7 10 5 5 5-5"];
pub const ERASER: &[&str] = &[
    "M21 21H8a2 2 0 0 1-1.42-.587l-3.994-3.999a2 2 0 0 1 0-2.828l10-10a2 2 0 0 1 2.829 0l5.999 6a2 2 0 0 1 0 2.828L12.834 21",
    "m5.082 11.09 8.828 8.828",
];
pub const EXTERNAL_LINK: &[&str] = &[
    "M15 3h6v6",
    "M10 14 21 3",
    "M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6",
];
pub const EYE: &[&str] = &[
    "M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0",
    "M9 12a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
];
pub const EYE_OFF: &[&str] = &[
    "M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49",
    "M14.084 14.158a3 3 0 0 1-4.242-4.242",
    "M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143",
    "m2 2 20 20",
];
pub const FAST_FORWARD: &[&str] = &[
    "M12 6a2 2 0 0 1 3.414-1.414l6 6a2 2 0 0 1 0 2.828l-6 6A2 2 0 0 1 12 18z",
    "M2 6a2 2 0 0 1 3.414-1.414l6 6a2 2 0 0 1 0 2.828l-6 6A2 2 0 0 1 2 18z",
];
pub const FILE_IMAGE: &[&str] = &[
    "M6 22a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h8a2.4 2.4 0 0 1 1.704.706l3.588 3.588A2.4 2.4 0 0 1 20 8v12a2 2 0 0 1-2 2z",
    "M14 2v5a1 1 0 0 0 1 1h5",
    "M8 12a2 2 0 1 0 4 0a2 2 0 1 0 -4 0Z",
    "m20 17-1.296-1.296a2.41 2.41 0 0 0-3.408 0L9 22",
];
pub const FILE_TEXT: &[&str] = &[
    "M6 22a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h8a2.4 2.4 0 0 1 1.704.706l3.588 3.588A2.4 2.4 0 0 1 20 8v12a2 2 0 0 1-2 2z",
    "M14 2v5a1 1 0 0 0 1 1h5",
    "M10 9H8",
    "M16 13H8",
    "M16 17H8",
];
pub const FILE_VIDEO: &[&str] = &[
    "M6 22a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h8a2.4 2.4 0 0 1 1.704.706l3.588 3.588A2.4 2.4 0 0 1 20 8v12a2 2 0 0 1-2 2z",
    "M14 2v5a1 1 0 0 0 1 1h5",
    "M15.033 13.44a.647.647 0 0 1 0 1.12l-4.065 2.352a.645.645 0 0 1-.968-.56v-4.704a.645.645 0 0 1 .967-.56z",
];
pub const FILM: &[&str] = &[
    "M5 3H19a2 2 0 0 1 2 2V19a2 2 0 0 1 -2 2H5a2 2 0 0 1 -2 -2V5a2 2 0 0 1 2 -2Z",
    "M7 3v18",
    "M3 7.5h4",
    "M3 12h18",
    "M3 16.5h4",
    "M17 3v18",
    "M17 7.5h4",
    "M17 16.5h4",
];
pub const FLAME: &[&str] = &[
    "M12 3q1 4 4 6.5t3 5.5a1 1 0 0 1-14 0 5 5 0 0 1 1-3 1 1 0 0 0 5 0c0-2-1.5-3-1.5-5q0-2 2.5-4",
];
pub const FLASK_CONICAL: &[&str] = &[
    "M14 2v6a2 2 0 0 0 .245.96l5.51 10.08A2 2 0 0 1 18 22H6a2 2 0 0 1-1.755-2.96l5.51-10.08A2 2 0 0 0 10 8V2",
    "M6.453 15h11.094",
    "M8.5 2h7",
];
pub const FOLDER_COG: &[&str] = &[
    "M10.3 20H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.98a2 2 0 0 1 1.69.9l.66 1.2A2 2 0 0 0 12 6h8a2 2 0 0 1 2 2v3.3",
    "m14.305 19.53.923-.382",
    "m15.228 16.852-.923-.383",
    "m16.852 15.228-.383-.923",
    "m16.852 20.772-.383.924",
    "m19.148 15.228.383-.923",
    "m19.53 21.696-.382-.924",
    "m20.772 16.852.924-.383",
    "m20.772 19.148.924.383",
    "M15 18a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
];
pub const FOLDER_INPUT: &[&str] = &[
    "M2 9V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H20a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2v-1",
    "M2 13h10",
    "m9 16 3-3-3-3",
];
pub const FOLDER_OPEN: &[&str] = &[
    "m6 14 1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.54 6a2 2 0 0 1-1.95 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2",
];
pub const FOLDER_SEARCH: &[&str] = &[
    "M10.7 20H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H20a2 2 0 0 1 2 2v4.1",
    "m21 21-1.9-1.9",
    "M14 17a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
];
pub const FRAME: &[&str] = &["M22 6L2 6", "M22 18L2 18", "M6 2L6 22", "M18 2L18 22"];
pub const GAMEPAD_2: &[&str] = &[
    "M6 11L10 11",
    "M8 9L8 13",
    "M15 12L15.01 12",
    "M18 10L18.01 10",
    "M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z",
];
pub const GAUGE: &[&str] = &["m12 14 4-4", "M3.34 19a10 10 0 1 1 17.32 0"];
pub const GIT_BRANCH: &[&str] = &[
    "M15 6a9 9 0 0 0-9 9V3",
    "M15 6a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
    "M3 18a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
];
pub const GLOBE: &[&str] = &[
    "M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0Z",
    "M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20",
    "M2 12h20",
];
pub const GRIP_VERTICAL: &[&str] = &[
    "M8 12a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
    "M8 5a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
    "M8 19a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
    "M14 12a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
    "M14 5a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
    "M14 19a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
];
pub const HAMMER: &[&str] = &[
    "m15 12-9.373 9.373a1 1 0 0 1-3.001-3L12 9",
    "m18 15 4-4",
    "m21.5 11.5-1.914-1.914A2 2 0 0 1 19 8.172v-.344a2 2 0 0 0-.586-1.414l-1.657-1.657A6 6 0 0 0 12.516 3H9l1.243 1.243A6 6 0 0 1 12 8.485V10l2 2h1.172a2 2 0 0 1 1.414.586L18.5 14.5",
];
pub const HARD_DRIVE: &[&str] = &[
    "M10 16h.01",
    "M2.212 11.577a2 2 0 0 0-.212.896V18a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-5.527a2 2 0 0 0-.212-.896L18.55 5.11A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z",
    "M21.946 12.013H2.054",
    "M6 16h.01",
];
pub const HARD_DRIVE_DOWNLOAD: &[&str] = &[
    "M12 2v8",
    "m16 6-4 4-4-4",
    "M4 14H20a2 2 0 0 1 2 2V20a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V16a2 2 0 0 1 2 -2Z",
    "M6 18h.01",
    "M10 18h.01",
];
pub const HEART: &[&str] = &[
    "M2 9.5a5.5 5.5 0 0 1 9.591-3.676.56.56 0 0 0 .818 0A5.49 5.49 0 0 1 22 9.5c0 2.29-1.5 4-3 5.5l-5.492 5.313a2 2 0 0 1-3 .019L5 15c-1.5-1.5-3-3.2-3-5.5",
];
pub const HISTORY: &[&str] = &["M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8", "M3 3v5h5", "M12 7v5l4 2"];
pub const HOME: &[&str] = &[
    "M15 21v-8a1 1 0 0 0-1-1h-4a1 1 0 0 0-1 1v8",
    "M3 10a2 2 0 0 1 .709-1.528l7-6a2 2 0 0 1 2.582 0l7 6A2 2 0 0 1 21 10v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z",
];
pub const IMAGE: &[&str] = &[
    "M5 3H19a2 2 0 0 1 2 2V19a2 2 0 0 1 -2 2H5a2 2 0 0 1 -2 -2V5a2 2 0 0 1 2 -2Z",
    "M7 9a2 2 0 1 0 4 0a2 2 0 1 0 -4 0Z",
    "m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21",
];
pub const IMAGES: &[&str] = &[
    "m22 11-1.296-1.296a2.4 2.4 0 0 0-3.408 0L11 16",
    "M4 8a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2",
    "M12 7a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
    "M10 2H20a2 2 0 0 1 2 2V14a2 2 0 0 1 -2 2H10a2 2 0 0 1 -2 -2V4a2 2 0 0 1 2 -2Z",
];
pub const INFO: &[&str] = &["M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0Z", "M12 16v-4", "M12 8h.01"];
pub const KEYBOARD: &[&str] = &[
    "M10 8h.01",
    "M12 12h.01",
    "M14 8h.01",
    "M16 12h.01",
    "M18 8h.01",
    "M6 8h.01",
    "M7 16h10",
    "M8 12h.01",
    "M4 4H20a2 2 0 0 1 2 2V18a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V6a2 2 0 0 1 2 -2Z",
];
pub const LANGUAGES: &[&str] = &["m5 8 6 6", "m4 14 6-6 2-3", "M2 5h12", "M7 2h1", "m22 22-5-10-5 10", "M14 18h6"];
pub const LAYERS: &[&str] = &[
    "M12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83z",
    "M2 12a1 1 0 0 0 .58.91l8.6 3.91a2 2 0 0 0 1.65 0l8.58-3.9A1 1 0 0 0 22 12",
    "M2 17a1 1 0 0 0 .58.91l8.6 3.91a2 2 0 0 0 1.65 0l8.58-3.9A1 1 0 0 0 22 17",
];
pub const LINE_CHART: &[&str] = &["M3 3v16a2 2 0 0 0 2 2h16", "m19 9-5 5-4-4-3 3"];
pub const LIST_CHECKS: &[&str] = &["M13 5h8", "M13 12h8", "M13 19h8", "m3 17 2 2 4-4", "m3 7 2 2 4-4"];
pub const LIST_MINUS: &[&str] = &["M16 5H3", "M11 12H3", "M16 19H3", "M21 12h-6"];
pub const LIST_PLUS: &[&str] = &["M16 5H3", "M11 12H3", "M16 19H3", "M18 9v6", "M21 12h-6"];
pub const LOADER_2: &[&str] = &["M21 12a9 9 0 1 1-6.219-8.56"];
pub const LOCK: &[&str] = &[
    "M5 11H19a2 2 0 0 1 2 2V20a2 2 0 0 1 -2 2H5a2 2 0 0 1 -2 -2V13a2 2 0 0 1 2 -2Z",
    "M7 11V7a5 5 0 0 1 10 0v4",
];
pub const LOG_OUT: &[&str] = &["m16 17 5-5-5-5", "M21 12H9", "M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"];
pub const MAP: &[&str] = &[
    "M14.106 5.553a2 2 0 0 0 1.788 0l3.659-1.83A1 1 0 0 1 21 4.619v12.764a1 1 0 0 1-.553.894l-4.553 2.277a2 2 0 0 1-1.788 0l-4.212-2.106a2 2 0 0 0-1.788 0l-3.659 1.83A1 1 0 0 1 3 19.381V6.618a1 1 0 0 1 .553-.894l4.553-2.277a2 2 0 0 1 1.788 0z",
    "M15 5.764v15",
    "M9 3.236v15",
];
pub const MEMORY_STICK: &[&str] = &[
    "M12 12v-2",
    "M12 18v-2",
    "M16 12v-2",
    "M16 18v-2",
    "M2 11h1.5",
    "M20 18v-2",
    "M20.5 11H22",
    "M4 18v-2",
    "M8 12v-2",
    "M8 18v-2",
    "M4 6H20a2 2 0 0 1 2 2V14a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V8a2 2 0 0 1 2 -2Z",
];
pub const MESSAGE_CIRCLE: &[&str] = &[
    "M2.992 16.342a2 2 0 0 1 .094 1.167l-1.065 3.29a1 1 0 0 0 1.236 1.168l3.413-.998a2 2 0 0 1 1.099.092 10 10 0 1 0-4.777-4.719",
];
pub const MESSAGE_SQUARE: &[&str] = &[
    "M22 17a2 2 0 0 1-2 2H6.828a2 2 0 0 0-1.414.586l-2.202 2.202A.71.71 0 0 1 2 21.286V5a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2z",
];
pub const MIC: &[&str] = &[
    "M12 19v3",
    "M19 10v2a7 7 0 0 1-14 0v-2",
    "M12 2H12a3 3 0 0 1 3 3V12a3 3 0 0 1 -3 3H12a3 3 0 0 1 -3 -3V5a3 3 0 0 1 3 -3Z",
];
pub const MINUS: &[&str] = &["M5 12h14"];
pub const MINUS_CIRCLE: &[&str] = &["M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0Z", "M8 12h8"];
pub const MONITOR: &[&str] = &[
    "M4 3H20a2 2 0 0 1 2 2V15a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V5a2 2 0 0 1 2 -2Z",
    "M8 21L16 21",
    "M12 17L12 21",
];
pub const MONITOR_OFF: &[&str] = &[
    "M12 17v4",
    "M17 17H4a2 2 0 0 1-2-2V5a2 2 0 0 1 1.184-1.826",
    "m2 2 20 20",
    "M8 21h8",
    "M8.656 3H20a2 2 0 0 1 2 2v10a2 2 0 0 1-.293 1.042",
];
pub const MONITOR_PLAY: &[&str] = &[
    "M15.033 9.44a.647.647 0 0 1 0 1.12l-4.065 2.352a.645.645 0 0 1-.968-.56V7.648a.645.645 0 0 1 .967-.56z",
    "M12 17v4",
    "M8 21h8",
    "M4 3H20a2 2 0 0 1 2 2V15a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V5a2 2 0 0 1 2 -2Z",
];
pub const MONITOR_SMARTPHONE: &[&str] = &[
    "M18 8V6a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2v7a2 2 0 0 0 2 2h8",
    "M10 19v-3.96 3.15",
    "M7 19h5",
    "M18 12H20a2 2 0 0 1 2 2V20a2 2 0 0 1 -2 2H18a2 2 0 0 1 -2 -2V14a2 2 0 0 1 2 -2Z",
];
pub const MORE_HORIZONTAL: &[&str] = &[
    "M11 12a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
    "M18 12a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
    "M4 12a1 1 0 1 0 2 0a1 1 0 1 0 -2 0Z",
];
pub const MOUSE_POINTER_CLICK: &[&str] = &[
    "M14 4.1 12 6",
    "m5.1 8-2.9-.8",
    "m6 12-1.9 2",
    "M7.2 2.2 8 5.1",
    "M9.037 9.69a.498.498 0 0 1 .653-.653l11 4.5a.5.5 0 0 1-.074.949l-4.349 1.041a1 1 0 0 0-.74.739l-1.04 4.35a.5.5 0 0 1-.95.074z",
];
pub const NETWORK: &[&str] = &[
    "M17 16H21a1 1 0 0 1 1 1V21a1 1 0 0 1 -1 1H17a1 1 0 0 1 -1 -1V17a1 1 0 0 1 1 -1Z",
    "M3 16H7a1 1 0 0 1 1 1V21a1 1 0 0 1 -1 1H3a1 1 0 0 1 -1 -1V17a1 1 0 0 1 1 -1Z",
    "M10 2H14a1 1 0 0 1 1 1V7a1 1 0 0 1 -1 1H10a1 1 0 0 1 -1 -1V3a1 1 0 0 1 1 -1Z",
    "M5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3",
    "M12 12V8",
];
pub const NEWSPAPER: &[&str] = &[
    "M15 18h-5",
    "M18 14h-8",
    "M4 22h16a2 2 0 0 0 2-2V4a2 2 0 0 0-2-2H8a2 2 0 0 0-2 2v16a2 2 0 0 1-4 0v-9a2 2 0 0 1 2-2h2",
    "M11 6H17a1 1 0 0 1 1 1V9a1 1 0 0 1 -1 1H11a1 1 0 0 1 -1 -1V7a1 1 0 0 1 1 -1Z",
];
pub const PACKAGE: &[&str] = &[
    "M11 21.73a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73z",
    "M12 22V12",
    "M3.29 7L12 12L20.71 7",
    "m7.5 4.27 9 5.15",
];
pub const PACKAGE_OPEN: &[&str] = &[
    "M12 22v-9",
    "M15.17 2.21a1.67 1.67 0 0 1 1.63 0L21 4.57a1.93 1.93 0 0 1 0 3.36L8.82 14.79a1.655 1.655 0 0 1-1.64 0L3 12.43a1.93 1.93 0 0 1 0-3.36z",
    "M20 13v3.87a2.06 2.06 0 0 1-1.11 1.83l-6 3.08a1.93 1.93 0 0 1-1.78 0l-6-3.08A2.06 2.06 0 0 1 4 16.87V13",
    "M21 12.43a1.93 1.93 0 0 0 0-3.36L8.83 2.2a1.64 1.64 0 0 0-1.63 0L3 4.57a1.93 1.93 0 0 0 0 3.36l12.18 6.86a1.636 1.636 0 0 0 1.63 0z",
];
pub const PALETTE: &[&str] = &[
    "M12 22a1 1 0 0 1 0-20 10 9 0 0 1 10 9 5 5 0 0 1-5 5h-2.25a1.75 1.75 0 0 0-1.4 2.8l.3.4a1.75 1.75 0 0 1-1.4 2.8z",
    "M13 6.5a0.5 0.5 0 1 0 1 0a0.5 0.5 0 1 0 -1 0Z",
    "M17 10.5a0.5 0.5 0 1 0 1 0a0.5 0.5 0 1 0 -1 0Z",
    "M6 12.5a0.5 0.5 0 1 0 1 0a0.5 0.5 0 1 0 -1 0Z",
    "M8 7.5a0.5 0.5 0 1 0 1 0a0.5 0.5 0 1 0 -1 0Z",
];
pub const PAUSE: &[&str] = &[
    "M15 3H18a1 1 0 0 1 1 1V20a1 1 0 0 1 -1 1H15a1 1 0 0 1 -1 -1V4a1 1 0 0 1 1 -1Z",
    "M6 3H9a1 1 0 0 1 1 1V20a1 1 0 0 1 -1 1H6a1 1 0 0 1 -1 -1V4a1 1 0 0 1 1 -1Z",
];
pub const PENCIL: &[&str] = &[
    "M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z",
    "m15 5 4 4",
];
pub const PIPETTE: &[&str] = &[
    "m12 9-8.414 8.414A2 2 0 0 0 3 18.828v1.344a2 2 0 0 1-.586 1.414A2 2 0 0 1 3.828 21h1.344a2 2 0 0 0 1.414-.586L15 12",
    "m18 9 .4.4a1 1 0 1 1-3 3l-3.8-3.8a1 1 0 1 1 3-3l.4.4 3.4-3.4a1 1 0 1 1 3 3z",
    "m2 22 .414-.414",
];
pub const PLAY: &[&str] = &["M5 5a2 2 0 0 1 3.008-1.728l11.997 6.998a2 2 0 0 1 .003 3.458l-12 7A2 2 0 0 1 5 19z"];
pub const PLUS: &[&str] = &["M5 12h14", "M12 5v14"];
pub const POWER: &[&str] = &["M12 2v10", "M18.4 6.6a9 9 0 1 1-12.77.04"];
pub const PUZZLE: &[&str] = &[
    "M15.39 4.39a1 1 0 0 0 1.68-.474 2.5 2.5 0 1 1 3.014 3.015 1 1 0 0 0-.474 1.68l1.683 1.682a2.414 2.414 0 0 1 0 3.414L19.61 15.39a1 1 0 0 1-1.68-.474 2.5 2.5 0 1 0-3.014 3.015 1 1 0 0 1 .474 1.68l-1.683 1.682a2.414 2.414 0 0 1-3.414 0L8.61 19.61a1 1 0 0 0-1.68.474 2.5 2.5 0 1 1-3.014-3.015 1 1 0 0 0 .474-1.68l-1.683-1.682a2.414 2.414 0 0 1 0-3.414L4.39 8.61a1 1 0 0 1 1.68.474 2.5 2.5 0 1 0 3.014-3.015 1 1 0 0 1-.474-1.68l1.683-1.682a2.414 2.414 0 0 1 3.414 0z",
];
pub const RATIO: &[&str] = &[
    "M8 2H16a2 2 0 0 1 2 2V20a2 2 0 0 1 -2 2H8a2 2 0 0 1 -2 -2V4a2 2 0 0 1 2 -2Z",
    "M4 6H20a2 2 0 0 1 2 2V16a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V8a2 2 0 0 1 2 -2Z",
];
pub const REFRESH_CW: &[&str] = &[
    "M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8",
    "M21 3v5h-5",
    "M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16",
    "M8 16H3v5",
];
pub const ROCKET: &[&str] = &[
    "M12 15v5s3.03-.55 4-2c1.08-1.62 0-5 0-5",
    "M4.5 16.5c-1.5 1.26-2 5-2 5s3.74-.5 5-2c.71-.84.7-2.13-.09-2.91a2.18 2.18 0 0 0-2.91-.09",
    "M9 12a22 22 0 0 1 2-3.95A12.88 12.88 0 0 1 22 2c0 2.72-.78 7.5-6 11a22.4 22.4 0 0 1-4 2z",
    "M9 12H4s.55-3.03 2-4c1.62-1.08 5 .05 5 .05",
];
pub const ROTATE_CCW: &[&str] = &["M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8", "M3 3v5h5"];
pub const SCAN_SEARCH: &[&str] = &[
    "M3 7V5a2 2 0 0 1 2-2h2",
    "M17 3h2a2 2 0 0 1 2 2v2",
    "M21 17v2a2 2 0 0 1-2 2h-2",
    "M7 21H5a2 2 0 0 1-2-2v-2",
    "M9 12a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
    "m16 16-1.9-1.9",
];
pub const SCROLL_TEXT: &[&str] = &[
    "M15 12h-5",
    "M15 8h-5",
    "M19 17V5a2 2 0 0 0-2-2H4",
    "M8 21h12a2 2 0 0 0 2-2v-1a1 1 0 0 0-1-1H11a1 1 0 0 0-1 1v1a2 2 0 1 1-4 0V5a2 2 0 1 0-4 0v2a1 1 0 0 0 1 1h3",
];
pub const SEARCH: &[&str] = &["m21 21-4.34-4.34", "M3 11a8 8 0 1 0 16 0a8 8 0 1 0 -16 0Z"];
pub const SCISSORS: &[&str] = &[
    "M3 6a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
    "M8.12 8.12 12 12",
    "M20 4 8.12 15.88",
    "M3 18a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
    "M14.8 14.8 20 20",
];
pub const SETTINGS: &[&str] = &[
    "M9.671 4.136a2.34 2.34 0 0 1 4.659 0 2.34 2.34 0 0 0 3.319 1.915 2.34 2.34 0 0 1 2.33 4.033 2.34 2.34 0 0 0 0 3.831 2.34 2.34 0 0 1-2.33 4.033 2.34 2.34 0 0 0-3.319 1.915 2.34 2.34 0 0 1-4.659 0 2.34 2.34 0 0 0-3.32-1.915 2.34 2.34 0 0 1-2.33-4.033 2.34 2.34 0 0 0 0-3.831A2.34 2.34 0 0 1 6.35 6.051a2.34 2.34 0 0 0 3.319-1.915",
    "M9 12a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
];
pub const SETTINGS_2: &[&str] = &[
    "M14 17H5",
    "M19 7h-9",
    "M14 17a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
    "M4 7a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
];
pub const SHARE_2: &[&str] = &[
    "M15 5a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
    "M3 12a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
    "M15 19a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z",
    "M8.59 13.51L15.42 17.49",
    "M15.41 6.51L8.59 10.49",
];
pub const SHIELD_ALERT: &[&str] = &[
    "M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z",
    "M12 8v4",
    "M12 16h.01",
];
pub const SHIELD_CHECK: &[&str] = &[
    "M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z",
    "m9 12 2 2 4-4",
];
pub const SLIDERS_HORIZONTAL: &[&str] = &[
    "M10 5H3",
    "M12 19H3",
    "M14 3v4",
    "M16 17v4",
    "M21 12h-9",
    "M21 19h-5",
    "M21 5h-7",
    "M8 10v4",
    "M8 12H3",
];
pub const SPARKLES: &[&str] = &[
    "M11.017 2.814a1 1 0 0 1 1.966 0l1.051 5.558a2 2 0 0 0 1.594 1.594l5.558 1.051a1 1 0 0 1 0 1.966l-5.558 1.051a2 2 0 0 0-1.594 1.594l-1.051 5.558a1 1 0 0 1-1.966 0l-1.051-5.558a2 2 0 0 0-1.594-1.594l-5.558-1.051a1 1 0 0 1 0-1.966l5.558-1.051a2 2 0 0 0 1.594-1.594z",
    "M20 2v4",
    "M22 4h-4",
    "M2 20a2 2 0 1 0 4 0a2 2 0 1 0 -4 0Z",
];
pub const SQUARE: &[&str] = &["M5 3H19a2 2 0 0 1 2 2V19a2 2 0 0 1 -2 2H5a2 2 0 0 1 -2 -2V5a2 2 0 0 1 2 -2Z"];
pub const STAR: &[&str] = &[
    "M11.525 2.295a.53.53 0 0 1 .95 0l2.31 4.679a2.123 2.123 0 0 0 1.595 1.16l5.166.756a.53.53 0 0 1 .294.904l-3.736 3.638a2.123 2.123 0 0 0-.611 1.878l.882 5.14a.53.53 0 0 1-.771.56l-4.618-2.428a2.122 2.122 0 0 0-1.973 0L6.396 21.01a.53.53 0 0 1-.77-.56l.881-5.139a2.122 2.122 0 0 0-.611-1.879L2.16 9.795a.53.53 0 0 1 .294-.906l5.165-.755a2.122 2.122 0 0 0 1.597-1.16z",
];
pub const SUN: &[&str] = &[
    "M8 12a4 4 0 1 0 8 0a4 4 0 1 0 -8 0Z",
    "M12 2v2",
    "M12 20v2",
    "m4.93 4.93 1.41 1.41",
    "m17.66 17.66 1.41 1.41",
    "M2 12h2",
    "M20 12h2",
    "m6.34 17.66-1.41 1.41",
    "m19.07 4.93-1.41 1.41",
];
pub const TAG: &[&str] = &[
    "M12.586 2.586A2 2 0 0 0 11.172 2H4a2 2 0 0 0-2 2v7.172a2 2 0 0 0 .586 1.414l8.704 8.704a2.426 2.426 0 0 0 3.42 0l6.58-6.58a2.426 2.426 0 0 0 0-3.42z",
    "M7 7.5a0.5 0.5 0 1 0 1 0a0.5 0.5 0 1 0 -1 0Z",
];
pub const TARGET: &[&str] = &[
    "M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0Z",
    "M6 12a6 6 0 1 0 12 0a6 6 0 1 0 -12 0Z",
    "M10 12a2 2 0 1 0 4 0a2 2 0 1 0 -4 0Z",
];
pub const TERMINAL_SQUARE: &[&str] = &[
    "m7 11 2-2-2-2",
    "M11 13h4",
    "M5 3H19a2 2 0 0 1 2 2V19a2 2 0 0 1 -2 2H5a2 2 0 0 1 -2 -2V5a2 2 0 0 1 2 -2Z",
];
pub const TIMER: &[&str] = &["M10 2L14 2", "M12 14L15 11", "M4 14a8 8 0 1 0 16 0a8 8 0 1 0 -16 0Z"];
pub const TRASH_2: &[&str] = &[
    "M10 11v6",
    "M14 11v6",
    "M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6",
    "M3 6h18",
    "M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2",
];
pub const UNDO_2: &[&str] = &["M9 14 4 9l5-5", "M4 9h10.5a5.5 5.5 0 0 1 5.5 5.5a5.5 5.5 0 0 1-5.5 5.5H11"];
pub const UPLOAD: &[&str] = &["M12 3v12", "m17 8-5-5-5 5", "M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"];
pub const USER_ROUND: &[&str] = &["M7 8a5 5 0 1 0 10 0a5 5 0 1 0 -10 0Z", "M20 21a8 8 0 0 0-16 0"];
pub const USERS: &[&str] = &[
    "M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2",
    "M16 3.128a4 4 0 0 1 0 7.744",
    "M22 21v-2a4 4 0 0 0-3-3.87",
    "M5 7a4 4 0 1 0 8 0a4 4 0 1 0 -8 0Z",
];
pub const VOLUME_2: &[&str] = &[
    "M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.416a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298z",
    "M16 9a5 5 0 0 1 0 6",
    "M19.364 18.364a9 9 0 0 0 0-12.728",
];
pub const VOLUME_X: &[&str] = &[
    "M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.416a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298z",
    "M22 9l-6 6",
    "M16 9l6 6",
];
pub const WAND_2: &[&str] = &[
    "m21.64 3.64-1.28-1.28a1.21 1.21 0 0 0-1.72 0L2.36 18.64a1.21 1.21 0 0 0 0 1.72l1.28 1.28a1.2 1.2 0 0 0 1.72 0L21.64 5.36a1.2 1.2 0 0 0 0-1.72",
    "m14 7 3 3",
    "M5 6v4",
    "M19 14v4",
    "M10 2v2",
    "M7 8H3",
    "M21 16h-4",
    "M11 3H9",
];
pub const WAND_SPARKLES: &[&str] = &[
    "m21.64 3.64-1.28-1.28a1.21 1.21 0 0 0-1.72 0L2.36 18.64a1.21 1.21 0 0 0 0 1.72l1.28 1.28a1.2 1.2 0 0 0 1.72 0L21.64 5.36a1.2 1.2 0 0 0 0-1.72",
    "m14 7 3 3",
    "M5 6v4",
    "M19 14v4",
    "M10 2v2",
    "M7 8H3",
    "M21 16h-4",
    "M11 3H9",
];
pub const WIFI: &[&str] = &[
    "M12 20h.01",
    "M2 8.82a15 15 0 0 1 20 0",
    "M5 12.859a10 10 0 0 1 14 0",
    "M8.5 16.429a5 5 0 0 1 7 0",
];
pub const WIFI_OFF: &[&str] = &[
    "M12 20h.01",
    "M8.5 16.429a5 5 0 0 1 7 0",
    "M5 12.859a10 10 0 0 1 5.17-2.69",
    "M19 12.859a10 10 0 0 0-2.007-1.523",
    "M2 8.82a15 15 0 0 1 4.177-2.643",
    "M22 8.82a15 15 0 0 0-11.288-3.764",
    "m2 2 20 20",
];
pub const WRENCH: &[&str] = &[
    "M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.106-3.105c.32-.322.863-.22.983.218a6 6 0 0 1-8.259 7.057l-7.91 7.91a1 1 0 0 1-2.999-3l7.91-7.91a6 6 0 0 1 7.057-8.259c.438.12.54.662.219.984z",
];
pub const X: &[&str] = &["M18 6 6 18", "m6 6 12 12"];
pub const X_CIRCLE: &[&str] = &["M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0Z", "m15 9-6 6", "m9 9 6 6"];
pub const ZAP: &[&str] = &[
    "M15.914 4a1.5 1.5 0 00-2.474-1.561l-9 9A1.5 1.5 0 005.5 14h4.002a.5.5 0 01.471.666L8.086 20a1.5 1.5 0 002.475 1.56l9-9A1.5 1.5 0 0018.5 10h-3.997a.5.5 0 01-.472-.667z",
];
pub const ZOOM_IN: &[&str] = &[
    "M3 11a8 8 0 1 0 16 0a8 8 0 1 0 -16 0Z",
    "M21 21L16.65 16.65",
    "M11 8L11 14",
    "M8 11L14 11",
];

const LUCIDE: &[(&str, &str, &[&str])] = &[
    ("activity", "activity", ACTIVITY),
    ("alert-triangle", "triangle-alert", ALERT_TRIANGLE),
    ("app-window", "app-window", APP_WINDOW),
    ("archive", "archive", ARCHIVE),
    ("arrow-down-to-line", "arrow-down-to-line", ARROW_DOWN_TO_LINE),
    ("arrow-left", "arrow-left", ARROW_LEFT),
    ("arrow-right", "arrow-right", ARROW_RIGHT),
    ("arrow-up-circle", "circle-arrow-up", ARROW_UP_CIRCLE),
    ("arrow-up-right", "arrow-up-right", ARROW_UP_RIGHT),
    ("arrow-up-to-line", "arrow-up-to-line", ARROW_UP_TO_LINE),
    ("bell", "bell", BELL),
    ("book-open", "book-open", BOOK_OPEN),
    ("calendar-clock", "calendar-clock", CALENDAR_CLOCK),
    ("check", "check", CHECK),
    ("check-circle-2", "circle-check", CHECK_CIRCLE_2),
    ("check-square", "square-check-big", CHECK_SQUARE),
    ("chevron-down", "chevron-down", CHEVRON_DOWN),
    ("chevron-left", "chevron-left", CHEVRON_LEFT),
    ("chevron-right", "chevron-right", CHEVRON_RIGHT),
    ("chevron-up", "chevron-up", CHEVRON_UP),
    ("chevrons-up", "chevrons-up", CHEVRONS_UP),
    ("circle-dashed", "circle-dashed", CIRCLE_DASHED),
    ("clock", "clock", CLOCK),
    ("clock-4", "clock-4", CLOCK_4),
    ("cloud", "cloud", CLOUD),
    ("cloud-off", "cloud-off", CLOUD_OFF),
    ("copy", "copy", COPY),
    ("cpu", "cpu", CPU),
    ("download", "download", DOWNLOAD),
    ("eraser", "eraser", ERASER),
    ("external-link", "external-link", EXTERNAL_LINK),
    ("eye", "eye", EYE),
    ("eye-off", "eye-off", EYE_OFF),
    ("fast-forward", "fast-forward", FAST_FORWARD),
    ("file-image", "file-image", FILE_IMAGE),
    ("file-text", "file-text", FILE_TEXT),
    ("file-video", "file-play", FILE_VIDEO),
    ("film", "film", FILM),
    ("flame", "flame", FLAME),
    ("flask-conical", "flask-conical", FLASK_CONICAL),
    ("folder-cog", "folder-cog", FOLDER_COG),
    ("folder-input", "folder-input", FOLDER_INPUT),
    ("folder-open", "folder-open", FOLDER_OPEN),
    ("folder-search", "folder-search", FOLDER_SEARCH),
    ("frame", "frame", FRAME),
    ("gamepad-2", "gamepad-2", GAMEPAD_2),
    ("gauge", "gauge", GAUGE),
    ("git-branch", "git-branch", GIT_BRANCH),
    ("globe", "globe", GLOBE),
    ("grip-vertical", "grip-vertical", GRIP_VERTICAL),
    ("hammer", "hammer", HAMMER),
    ("hard-drive", "hard-drive", HARD_DRIVE),
    ("hard-drive-download", "hard-drive-download", HARD_DRIVE_DOWNLOAD),
    ("heart", "heart", HEART),
    ("history", "rotate-ccw-clock", HISTORY),
    ("home", "house", HOME),
    ("image", "image", IMAGE),
    ("images", "images", IMAGES),
    ("info", "info", INFO),
    ("keyboard", "keyboard", KEYBOARD),
    ("languages", "languages", LANGUAGES),
    ("layers", "layers", LAYERS),
    ("line-chart", "chart-line", LINE_CHART),
    ("list-checks", "list-checks", LIST_CHECKS),
    ("list-minus", "list-minus", LIST_MINUS),
    ("list-plus", "list-plus", LIST_PLUS),
    ("loader-2", "loader-circle", LOADER_2),
    ("lock", "lock", LOCK),
    ("log-out", "log-out", LOG_OUT),
    ("map", "map", MAP),
    ("memory-stick", "memory-stick", MEMORY_STICK),
    ("message-circle", "message-circle", MESSAGE_CIRCLE),
    ("message-square", "message-square", MESSAGE_SQUARE),
    ("mic", "mic", MIC),
    ("minus", "minus", MINUS),
    ("minus-circle", "circle-minus", MINUS_CIRCLE),
    ("monitor", "monitor", MONITOR),
    ("monitor-off", "monitor-off", MONITOR_OFF),
    ("monitor-play", "monitor-play", MONITOR_PLAY),
    ("monitor-smartphone", "monitor-smartphone", MONITOR_SMARTPHONE),
    ("more-horizontal", "ellipsis", MORE_HORIZONTAL),
    ("mouse-pointer-click", "mouse-pointer-click", MOUSE_POINTER_CLICK),
    ("network", "network", NETWORK),
    ("newspaper", "newspaper", NEWSPAPER),
    ("package", "package", PACKAGE),
    ("package-open", "package-open", PACKAGE_OPEN),
    ("palette", "palette", PALETTE),
    ("pause", "pause", PAUSE),
    ("pencil", "pencil", PENCIL),
    ("pipette", "pipette", PIPETTE),
    ("play", "play", PLAY),
    ("plus", "plus", PLUS),
    ("power", "power", POWER),
    ("puzzle", "puzzle", PUZZLE),
    ("ratio", "ratio", RATIO),
    ("refresh-cw", "refresh-cw", REFRESH_CW),
    ("rocket", "rocket", ROCKET),
    ("rotate-ccw", "rotate-ccw", ROTATE_CCW),
    ("scan-search", "scan-search", SCAN_SEARCH),
    ("scroll-text", "scroll-text", SCROLL_TEXT),
    ("search", "search", SEARCH),
    ("settings", "settings", SETTINGS),
    ("settings-2", "settings-2", SETTINGS_2),
    ("share-2", "share-2", SHARE_2),
    ("shield-alert", "shield-alert", SHIELD_ALERT),
    ("shield-check", "shield-check", SHIELD_CHECK),
    ("sliders-horizontal", "sliders-horizontal", SLIDERS_HORIZONTAL),
    ("sparkles", "sparkles", SPARKLES),
    ("square", "square", SQUARE),
    ("star", "star", STAR),
    ("sun", "sun", SUN),
    ("tag", "tag", TAG),
    ("target", "target", TARGET),
    ("terminal-square", "square-terminal", TERMINAL_SQUARE),
    ("timer", "timer", TIMER),
    ("trash-2", "trash", TRASH_2),
    ("undo-2", "undo-2", UNDO_2),
    ("upload", "upload", UPLOAD),
    ("user-round", "user-round", USER_ROUND),
    ("users", "users", USERS),
    ("volume-2", "volume-2", VOLUME_2),
    ("volume-x", "volume-x", VOLUME_X),
    ("wand-2", "wand-sparkles", WAND_2),
    ("wand-sparkles", "wand-sparkles", WAND_SPARKLES),
    ("wifi", "wifi", WIFI),
    ("wifi-off", "wifi-off", WIFI_OFF),
    ("wrench", "wrench", WRENCH),
    ("x", "x", X),
    ("x-circle", "circle-x", X_CIRCLE),
    ("zap", "zap", ZAP),
    ("zoom-in", "zoom-in", ZOOM_IN),
];

// Finds an icon by its kebab name, as the views call it or as Lucide's own file, or none.
pub fn lucide(name: &str) -> Option<&'static [&'static str]> {
    let web = LUCIDE.iter().find(|(web, _, _)| *web == name);
    web.or_else(|| LUCIDE.iter().find(|(_, file, _)| *file == name)).map(|(_, _, data)| *data)
}

// ------------ Overlay Marks ------------
// The in-game overlay's own marks for its capture rows: a screenshot's camera and a recording's ringed dot.

pub const CAMERA: &[&str] = &["M3 8h4l2-3h6l2 3h4v12H3z", "M8.6 13a3.4 3.4 0 1 0 6.8 0a3.4 3.4 0 1 0 -6.8 0Z"];
pub const CIRCLE_DOT: &[&str] = &["M3 12a9 9 0 1 0 18 0a9 9 0 1 0 -18 0Z", "M10.5 12a1.5 1.5 0 1 0 3 0a1.5 1.5 0 1 0 -3 0Z"];

// ------------ Brand Marks ------------
// The social and source marks of Home and About, filled in the 24 view. `brand` finds one by the key Home's socials
// use ("discord", "youtube", "x") or "github".

pub const BRAND_DISCORD: &[&str] = &[concat!(
    "M20.317 4.3698a19.7913 19.7913 0 00-4.8851-1.5152.0741.0741 0 00-.0785.0371c-.211.3753-.4447.8648-.6083 1.2495",
    "-1.8447-.2762-3.68-.2762-5.4868 0-.1636-.3933-.4058-.8742-.6177-1.2495a.077.077 0 00-.0785-.037 19.7363 19.736",
    "3 0 00-4.8852 1.515.0699.0699 0 00-.0321.0277C.5334 9.0458-.319 13.5799.0992 18.0578a.0824.0824 0 00.0312.0561",
    "c2.0528 1.5076 4.0413 2.4228 5.9929 3.0294a.0777.0777 0 00.0842-.0276c.4616-.6304.8731-1.2952 1.226-1.9942a.07",
    "6.076 0 00-.0416-.1057c-.6528-.2476-1.2743-.5495-1.8722-.8923a.077.077 0 01-.0076-.1277c.1258-.0943.2517-.1923",
    ".3718-.2914a.0743.0743 0 01.0776-.0105c3.9278 1.7933 8.18 1.7933 12.0614 0a.0739.0739 0 01.0785.0095c.1202.099",
    ".246.1981.3728.2924a.077.077 0 01-.0066.1276 12.2986 12.2986 0 01-1.873.8914.0766.0766 0 00-.0407.1067c.3604.6",
    "98.7719 1.3628 1.225 1.9932a.076.076 0 00.0842.0286c1.961-.6067 3.9495-1.5219 6.0023-3.0294a.077.077 0 00.0313",
    "-.0552c.5004-5.177-.8382-9.6739-3.5485-13.6604a.061.061 0 00-.0312-.0286zM8.02 15.3312c-1.1825 0-2.1569-1.0857",
    "-2.1569-2.419 0-1.3332.9555-2.4189 2.157-2.4189 1.2108 0 2.1757 1.0952 2.1568 2.419 0 1.3332-.9555 2.4189-2.15",
    "69 2.4189zm7.9748 0c-1.1825 0-2.1569-1.0857-2.1569-2.419 0-1.3332.9554-2.4189 2.1569-2.4189 1.2108 0 2.1757 1.",
    "0952 2.1568 2.419 0 1.3332-.946 2.4189-2.1568 2.4189Z",
)];
pub const BRAND_YOUTUBE: &[&str] = &[concat!(
    "M23.498 6.186a3.016 3.016 0 0 0-2.122-2.136C19.505 3.545 12 3.545 12 3.545s-7.505 0-9.377.505A3.017 3.017 0 0 ",
    "0 .502 6.186C0 8.07 0 12 0 12s0 3.93.502 5.814a3.016 3.016 0 0 0 2.122 2.136c1.871.505 9.376.505 9.376.505s7.5",
    "05 0 9.377-.505a3.015 3.015 0 0 0 2.122-2.136C24 15.93 24 12 24 12s0-3.93-.502-5.814zM9.545 15.568V8.432L15.81",
    "8 12l-6.273 3.568z",
)];
pub const BRAND_X: &[&str] = &[concat!(
    "M18.901 1.153h3.68l-8.04 9.19L24 22.846h-7.406l-5.8-7.584-6.638 7.584H.474l8.6-9.83L0 1.154h7.594l5.243 6.932Z",
    "M17.61 20.644h2.039L6.486 3.24H4.298Z",
)];
pub const BRAND_GITHUB: &[&str] = &[concat!(
    "M12 .5C5.65.5.5 5.65.5 12a11.5 11.5 0 0 0 7.86 10.92c.58.1.79-.25.79-.56v-2c-3.2.7-3.88-1.37-3.88-1.37-.53-1.3",
    "3-1.28-1.69-1.28-1.69-1.05-.72.08-.7.08-.7 1.16.08 1.77 1.19 1.77 1.19 1.03 1.77 2.7 1.26 3.36.96.1-.75.4-1.26",
    ".73-1.55-2.55-.29-5.24-1.28-5.24-5.69 0-1.26.45-2.29 1.19-3.1-.12-.29-.52-1.46.11-3.05 0 0 .97-.31 3.17 1.18a1",
    "1 11 0 0 1 5.77 0c2.2-1.49 3.17-1.18 3.17-1.18.63 1.59.23 2.76.11 3.05.74.81 1.19 1.84 1.19 3.1 0 4.42-2.69 5.",
    "39-5.26 5.68.41.36.78 1.06.78 2.14v3.17c0 .31.21.67.8.56A11.5 11.5 0 0 0 23.5 12C23.5 5.65 18.35.5 12 .5Z",
)];

// Returns the filled brand mark for discord, youtube, x or github, and none for any other name.
pub fn brand(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "discord" => Some(BRAND_DISCORD),
        "youtube" => Some(BRAND_YOUTUBE),
        "x" => Some(BRAND_X),
        "github" => Some(BRAND_GITHUB),
        _ => None,
    }
}

// ------------ Custom Media ------------
// Which icon or wallpaper a game shows: the user's pick, the server's, the built-in one, or the game's gradient while
// its still is not shipped. A local file is shown only when the interface may open it.

#[derive(Clone, Debug, PartialEq)]
pub enum MediaSrc {
    Image(Source),
    Video(PathBuf),
    Gradient { wash: Fill, glow: Fill },
}

const VIDEO_EXT: [&str; 4] = ["mp4", "webm", "mov", "m4v"];

// Tells whether a path names a video file by its extension, ignoring case.
fn is_video_path(path: &str) -> bool {
    let ext = Path::new(path).extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase());
    ext.is_some_and(|ext| VIDEO_EXT.contains(&ext.as_str()))
}

// Returns the path as a file the interface may open, or nothing when it is not allowed.
fn openable(path: &str) -> Option<PathBuf> {
    let path = PathBuf::from(path);
    ui_may_open(&path).then_some(path)
}

// Returns the user's own file path from a media choice, or nothing when no custom file is set.
fn custom_path(slice: Option<&MediaSlice>) -> Option<&str> {
    let slice = slice.filter(|slice| slice.kind == MediaType::Custom)?;
    slice.path.as_deref().filter(|path| !path.is_empty())
}

// Returns a local file as a video or image source, or nothing when the interface may not open it.
fn local(path: &str) -> Option<MediaSrc> {
    let file = openable(path)?;
    Some(if is_video_path(path) { MediaSrc::Video(file) } else { MediaSrc::Image(Source::File(file)) })
}

// ------------ Icons ------------
// A custom icon when one is set and may be opened, else the built-in one, which is also what a failed custom icon
// falls back to.

// Returns a game's custom icon when one is set and may be opened, else its built-in icon.
pub fn icon_src_for(id: GameId, icons: &HashMap<GameId, MediaSlice>) -> Option<Source> {
    let custom = custom_path(icons.get(&id)).and_then(openable).map(Source::File);
    custom.or_else(|| icon_fallback(id))
}

// Returns a game's built-in icon, also used when a custom icon fails to load.
pub fn icon_fallback(id: GameId) -> Option<Source> {
    source(game(id).icon)
}

// ------------ Wallpapers ------------
// A custom wallpaper wins (a video by its extension); then the server's animation when animation is on, else its
// still (or a wallpaper that is no video); then the built-in still, or the game's gradient when none is shipped.

// Picks a game's wallpaper: the custom one, the server's, the built-in still, or its gradient.
pub fn wallpaper_for(id: GameId, slice: Option<&MediaSlice>, remote: Option<&RemoteMedia>, animated: bool) -> MediaSrc {
    if let Some(custom) = custom_path(slice).and_then(local) {
        return custom;
    }
    let remote_wallpaper = remote.and_then(|remote| remote.wallpaper.as_deref());
    let still = remote
        .and_then(|remote| remote.still.as_deref())
        .or_else(|| remote_wallpaper.filter(|wallpaper| !is_video_path(wallpaper)));
    let remote_path = remote_wallpaper.filter(|_| animated).or(still);
    if let Some(found) = remote_path.and_then(local) {
        return found;
    }
    let shown = game(id);
    match source(shown.wallpaper_static) {
        Some(built_in) => MediaSrc::Image(built_in),
        None => MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
    }
}

// ------------ Remote Images ------------
// Pictures from the web fetched as bytes for the kit to decode, as the browser did: one request per address however
// many screens wait, a cap on each picture's size, and a small cache of recent pictures held to a total size.

const MAX_IMAGE_BYTES: usize = 12 * 1024 * 1024;
const MAX_CACHE_BYTES: usize = 24 * 1024 * 1024;

// ------------ Cache ------------
// Recent pictures by address, the least recently used dropped first once the total passes the cap, and all of them
// once the launcher rests or its graphics devices are let go.

#[derive(Default)]
struct Kept {
    entries: VecDeque<(String, Arc<[u8]>)>,
    bytes: usize,
}

impl Kept {
    // Returns a cached picture's bytes and marks it as the most recently used.
    fn get(&mut self, url: &str) -> Option<Arc<[u8]>> {
        let at = self.entries.iter().position(|(kept, _)| kept == url)?;
        let entry = self.entries.remove(at)?;
        let bytes = entry.1.clone();
        self.entries.push_back(entry);
        Some(bytes)
    }

    // Caches a picture's bytes, dropping the least recently used ones while the total is over the cap.
    fn put(&mut self, url: &str, bytes: Arc<[u8]>, cap: usize) {
        if let Some(at) = self.entries.iter().position(|(kept, _)| kept == url) {
            if let Some((_, old)) = self.entries.remove(at) {
                self.bytes = self.bytes.saturating_sub(old.len());
            }
        }
        self.bytes += bytes.len();
        self.entries.push_back((url.to_string(), bytes));
        while self.bytes > cap && self.entries.len() > 1 {
            if let Some((_, dropped)) = self.entries.pop_front() {
                self.bytes = self.bytes.saturating_sub(dropped.len());
            }
        }
    }
}

// Wraps a picture's bytes as an image source keyed by a hash of its address.
fn remote_source(url: &str, bytes: Arc<[u8]>) -> Source {
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    Source::Bytes { key: hasher.finish(), bytes }
}

// Tells whether an address is a web address that can be fetched.
fn fetchable(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

// ------------ Fetching ------------
// The first screen to ask starts the request and later ones wait on it, each answered in its own window's turn.
// A snapshot run answers from its fixture's files.

type Then = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, Option<Source>)>;

#[derive(Default)]
struct Images {
    kept: Kept,
    waiting: HashMap<String, Vec<(WindowId, Then)>>,
}

// Drops every cached picture, as when the launcher rests or lets its graphics devices go.
pub fn forget(ui: &mut Ui) {
    ui.slot::<Images>().kept = Kept::default();
}

// Returns a cached picture for the address as an image source, or none when it is not cached.
pub fn cached(ui: &mut Ui, url: &str) -> Option<Source> {
    ui.slot::<Images>().kept.get(url).map(|bytes| remote_source(url, bytes))
}

// Gets a web picture from the cache or the web and hands it to the caller, none when it cannot be fetched.
pub fn fetch(cx: &mut Cx<'_>, url: &str, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Source>) + 'static) {
    if !fetchable(url) {
        cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, None));
        return;
    }
    if let Some(found) = cached(cx.ui, url) {
        cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, Some(found)));
        return;
    }
    let window = cx.window;
    let images = cx.ui.slot::<Images>();
    if let Some(waiters) = images.waiting.get_mut(url) {
        waiters.push((window, Box::new(then)));
        return;
    }
    images.waiting.insert(url.to_string(), vec![(window, Box::new(then))]);
    let url = url.to_string();
    #[cfg(debug_assertions)]
    if let Some(bytes) = super::snapshot::remote(&url) {
        cx.ui.after(Duration::ZERO, move |ui| arrived(ui, &url, bytes));
        return;
    }
    crate::backend::system::host::spawn(async move {
        let bytes = download(&url).await;
        crate::backend::system::host::post(move |ui| arrived(ui, &url, bytes));
    });
}

// Downloads a picture's bytes, giving none on an error, an empty answer or one over the size cap.
async fn download(url: &str) -> Option<Arc<[u8]>> {
    let response = crate::backend::system::http::client().get(url).send().await;
    let mut response = match response {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            log::warn!("[image] {url} answered {}", response.status());
            return None;
        }
        Err(error) => {
            log::warn!("[image] {url} could not be fetched: {error}");
            return None;
        }
    };
    if response.content_length().is_some_and(|length| length > MAX_IMAGE_BYTES as u64) {
        log::warn!("[image] {url} is larger than {MAX_IMAGE_BYTES} bytes");
        return None;
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= MAX_IMAGE_BYTES => bytes.extend_from_slice(&chunk),
            Ok(Some(_)) => {
                log::warn!("[image] {url} is larger than {MAX_IMAGE_BYTES} bytes");
                return None;
            }
            Ok(None) => break,
            Err(error) => {
                log::warn!("[image] {url} stopped arriving: {error}");
                return None;
            }
        }
    }
    (!bytes.is_empty()).then(|| Arc::from(bytes))
}

// Caches a downloaded picture and hands it to every screen that waited for that address.
fn arrived(ui: &mut Ui, url: &str, bytes: Option<Arc<[u8]>>) {
    let images = ui.slot::<Images>();
    if let Some(bytes) = &bytes {
        images.kept.put(url, bytes.clone(), MAX_CACHE_BYTES);
    }
    let waiters = images.waiting.remove(url).unwrap_or_default();
    let found = bytes.map(|bytes| remote_source(url, bytes));
    for (window, then) in waiters {
        let found = found.clone();
        app::with(ui, window, move |cx, screens| then(cx, screens, found));
    }
}

// ------------ Motion ------------
// The shared springs, eases, timings and loops, what the window shows while the Interface size changes, and
// the rules of dragging a row to reorder a list.

// ------------ Motion Presets ------------
// The shared springs, eases, timings and repeating loops, so every view moves the same way.
// Under reduced motion transforms land at once while fades still run.

// ------------ Springs ------------
// framer's springs as stiffness and damping, mass 1. The start button and the badge pop are CSS `linear()` tables
// sampled from a spring; these two springs redraw them.

// Makes a spring from its stiffness and damping, with a mass of one.
const fn spring(stiffness: f32, damping: f32) -> Spring {
    Spring { stiffness, damping }
}

pub const SPRING_THUMB: Spring = spring(500.0, 35.0);
pub const SPRING_FLOW: Spring = spring(260.0, 24.0);
pub const SPRING_POUR: Spring = spring(240.0, 31.0);
pub const EDGE_LEAD: Spring = spring(820.0, 57.0);
pub const EDGE_TRAIL: Spring = spring(440.0, 42.0);
pub const SPRING_JELLY: Spring = spring(600.0, 20.0);
pub const SPRING_DRIP: Spring = spring(380.0, 22.0);
pub const PANEL_SLIDE: Spring = spring(420.0, 41.0);
pub const SPRING_START: Spring = spring(600.0, 20.0);
pub const SPRING_BADGE: Spring = spring(785.0, 23.0);

// ------------ Eases ------------
// The cubic-bezier curves the web names and CSS's own keywords.

// Makes a cubic bezier ease from its two control points.
const fn curve(x1: f32, y1: f32, x2: f32, y2: f32) -> Curve {
    Curve { x1, y1, x2, y2 }
}

pub const EASE_OUT_SOFT: Curve = curve(0.22, 1.0, 0.36, 1.0);
pub const EASE_STANDARD: Curve = curve(0.4, 0.0, 0.2, 1.0);
pub const EASE_IN: Curve = curve(0.4, 0.0, 1.0, 1.0);
pub const EASE_BUD: Curve = curve(0.2, 0.7, 0.2, 1.0);
pub const EASE_SCALE: Curve = curve(0.65, 0.0, 0.35, 1.0);
pub const EASE_IN_OUT: Curve = curve(0.42, 0.0, 0.58, 1.0);
pub const EASE_OUT: Curve = curve(0.0, 0.0, 0.58, 1.0);
pub const EASE: Curve = curve(0.25, 0.1, 0.25, 1.0);
pub const LINEAR: Curve = curve(0.0, 0.0, 1.0, 1.0);
pub const EASE_PULSE: Curve = curve(0.4, 0.0, 0.6, 1.0);
pub const FRAMER_EASE: Curve = curve(0.25, 0.1, 0.35, 1.0);
pub const EASE_LAYOUT: Curve = curve(0.4, 0.0, 0.1, 1.0);

// ------------ Timings ------------
// Duration-only values ease out, and a value given no transition fades over 300 ms on a shallower ease.
// Transitions use the standard 150 ms curve unless one is named, and land at once under reduced motion.

pub const FADE_MS: u32 = 120;
pub const HOVER_MS: u32 = 150;
pub const SOLID_FADE_MS: u32 = 50;
pub const TWEEN_DEFAULT: Timed = Timed { curve: FRAMER_EASE, ms: 300 };
pub const PAGE_DISSOLVE: Timed = Timed { curve: EASE_OUT_SOFT, ms: 160 };
pub const LAYOUT_TWEEN: Timed = Timed { curve: EASE_LAYOUT, ms: 450 };
pub const TOOLTIP_BUD: Timed = Timed { curve: EASE_BUD, ms: 120 };
pub const RAIL_STRETCH_SCALE: f32 = 1.9;
pub const RAIL_STRETCH_UP: Timed = Timed { curve: EASE_BUD, ms: 147 };
pub const RAIL_STRETCH_DOWN: Timed = Timed { curve: EASE_BUD, ms: 273 };

// Returns an ease-out tween of the given length, the same for every property.
pub fn tween(_property: Property, ms: u32) -> Timed {
    Timed { curve: EASE_OUT, ms }
}

// Returns the ease-out tween an opacity fade of the given length uses.
pub fn fade(ms: u32) -> Timed {
    tween(Property::Opacity, ms)
}

// Returns a transition on the standard curve, or an instant change under reduced motion.
pub fn css(ms: u32) -> Motion {
    css_curve(EASE_STANDARD, ms)
}

// Returns a transition on the given curve, or an instant change under reduced motion.
pub fn css_curve(curve: Curve, ms: u32) -> Motion {
    if motion::reduced() {
        Motion::Instant
    } else {
        Motion::Transition(Timed { curve, ms })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Change {
    pub from: &'static [(Property, f32)],
    pub to: &'static [(Property, f32, Timed)],
}

const SETTLE: Timed = Timed { curve: EASE_OUT_SOFT, ms: 150 };

const ENTER: Change = Change {
    from: &[(Property::Opacity, 0.0), (Property::OffsetY, 6.0)],
    to: &[(Property::Opacity, 1.0, SETTLE), (Property::OffsetY, 0.0, SETTLE)],
};

const LEAVE: Change = Change {
    from: &[],
    to: &[
        (Property::Opacity, 0.0, Timed { curve: EASE_OUT, ms: 120 }),
        (Property::Scale, 0.98, Timed { curve: EASE_IN_OUT, ms: 120 }),
    ],
};

// Returns how a list item enters: fading in while rising six pixels into place.
pub fn list_in() -> Change {
    ENTER
}

// Returns how a list item leaves: fading out while shrinking slightly.
pub fn list_out() -> Change {
    LEAVE
}

// ------------ Collapse ------------
// A body that opens from height 0 to its full height on the flow spring and closes on the pour spring, its opacity
// fading over `ms` on the standard ease and closing in 0.7 of that. Under reduced motion both land at once.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Collapse {
    pub ms: u32,
}

pub const COLLAPSE: Collapse = Collapse { ms: 260 };

impl Collapse {
    // Returns the spring a collapsing body's height uses, flow to open and pour to close.
    pub fn height(open: bool) -> Motion {
        Motion::Spring(if open { SPRING_FLOW } else { SPRING_POUR })
    }

    // Returns how the body's opacity moves, closing faster than it opens and instant under reduced motion.
    pub fn opacity(self, open: bool) -> Motion {
        self.opacity_by(open, motion::reduced())
    }

    // Sends the height toward full or zero and returns the opacity target with its motion.
    pub fn go(self, height: &mut Driven, open: bool, full: f32, now: Instant) -> (f32, Motion) {
        height.go(if open { full.max(0.0) } else { 0.0 }, Self::height(open), now);
        (if open { 1.0 } else { 0.0 }, self.opacity(open))
    }

    // Returns the opacity motion for opening or closing, given whether motion is reduced.
    fn opacity_by(self, open: bool, reduced: bool) -> Motion {
        if reduced {
            return Motion::Instant;
        }
        let timed = if open {
            Timed { curve: EASE_STANDARD, ms: self.ms }
        } else {
            Timed { curve: EASE_OUT, ms: (self.ms as f32 * 0.7).round() as u32 }
        };
        Motion::Timed(timed)
    }
}

// ------------ Loops ------------
// The repeating keyframes, as `Scene::repeat` takes them. A two-way keyframe (pulse, activity bar) is one leg that
// turns back; the sheens move by their own width, so they are built for the width they cross.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loop {
    pub property: Property,
    pub from: f32,
    pub to: f32,
    pub timed: Timed,
    pub alternate: bool,
}

pub const PULSE: Loop = Loop {
    property: Property::Opacity,
    from: 1.0,
    to: 0.5,
    timed: Timed { curve: EASE_PULSE, ms: 1000 },
    alternate: true,
};

pub const SPIN: Loop = Loop {
    property: Property::Rotation,
    from: 0.0,
    to: 360.0,
    timed: Timed { curve: LINEAR, ms: 1000 },
    alternate: false,
};

pub const ACTIVITY_BAR: Loop = Loop {
    property: Property::ScaleY,
    from: 0.35,
    to: 1.0,
    timed: Timed { curve: EASE_IN_OUT, ms: 550 },
    alternate: true,
};

// Returns the shimmer loop that sweeps a sheen across a bar of the given width.
pub fn shimmer(bar: f32) -> Loop {
    let timed = Timed { curve: EASE_IN_OUT, ms: 1600 };
    Loop { property: Property::OffsetX, from: -bar, to: bar, timed, alternate: false }
}

// Returns the back-and-forth slosh loop sized to the button's width.
pub fn slosh(button: f32) -> Loop {
    let timed = Timed { curve: EASE_IN_OUT, ms: 1400 };
    Loop { property: Property::OffsetX, from: -1.5 * button, to: 0.0, timed, alternate: true }
}

// Returns the loop that sweeps the shader loading sheen across its track.
pub fn shader_load(track: f32) -> Loop {
    let timed = Timed { curve: EASE_STANDARD, ms: 1400 };
    Loop { property: Property::OffsetX, from: -0.35 * track, to: track, timed, alternate: false }
}

// ------------ Scale Transition ------------
// What the window shows while the Interface size changes: the frozen frame scaled with the window (drawn ahead at a
// growing zoom), then the new zoom; a maximised window swaps under a veil that lifts once everything is drawn.

const SAFETY: Duration = Duration::from_millis(1500);
const FOCUS_BLUR: f32 = 0.6;
const FOCUS: Timed = Timed { curve: EASE_OUT, ms: 180 };
const DARKEN: Timed = Timed { curve: Curve { x1: 0.42, y1: 0.0, x2: 1.0, y2: 1.0 }, ms: 100 };
const LIGHTEN: Timed = Timed { curve: EASE_OUT, ms: 180 };
const VEIL_Z: i32 = i32::MAX;
const POLL: Duration = Duration::from_millis(16);
const START_POLLS: u32 = 6;
const LIGHTEN_POLLS: u32 = 15;
const BRACED: Duration = Duration::from_millis(600);

// ------------ Phases ------------
// The backend's steps: freeze the layout, scale the frozen frame over the window's own resize, swap zoom.
// Then the veil goes dark and light again for a maximised window.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Pin,
    Start { ratio: f32, zoom: f32, ms: u32 },
    Zoom { zoom: f32, focus: bool },
    Darken,
    Lighten,
}

// Gives the frame's style, fixed at the frozen size from the top-left, or filling the window when free.
pub fn frame_style(pinned: Option<(f32, f32)>) -> Style {
    match pinned {
        Some((w, h)) => Style {
            position: Position::Absolute,
            inset: Edges { top: Dim::Px(0.0), left: Dim::Px(0.0), ..Edges::all(Dim::Auto) },
            size: (Dim::Px(w), Dim::Px(h)),
            ..Style::default()
        },
        None => Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
    }
}

// Returns the scaling animation timing for the given duration.
fn scaling(ms: u32) -> Timed {
    Timed { curve: EASE_SCALE, ms }
}

// ------------ Drawn At The Larger Size ------------
// A growing zoom is laid out and drawn at the new zoom at once, under a scale that runs back to one.
// So nothing is left to swap or blur. A shrinking zoom keeps the old, larger drawing until the swap.

// Gives the zoom ratio when the zoom grows enough to be drawn ahead, or nothing when it shrinks.
pub fn early(from: f32, to: f32) -> Option<f32> {
    let ratio = to / from;
    (ratio.is_finite() && ratio > 1.001).then_some(ratio)
}

// Returns the start and end scale of the scaling for a zoom drawn ahead or one that keeps the old drawing.
pub fn legs(early: Option<f32>, ratio: f32) -> (f32, f32) {
    match early {
        Some(early) => (1.0 / early, 1.0),
        None => (1.0, ratio),
    }
}

// Returns how much of the scaling time is left after the polls spent waiting for surfaces.
fn left(ms: u32, polls: u32) -> u32 {
    ms.saturating_sub(polls * POLL.as_millis() as u32)
}

// Tells whether the swap should blur in, only for a frozen frame whose zoom was not drawn ahead.
fn focus_in(focus: bool, pinned: bool, early: Option<f32>) -> bool {
    focus && pinned && early.is_none()
}

// ------------ Pop-outs Held Back ------------
// While the size is saved, frozen or veiled, pop-outs close and none opens, as they would outgrow the frozen frame.
// A save the backend never acts on lets go after a short while.

#[derive(Default)]
struct Rescaling {
    window: Option<WindowId>,
    until: Option<Instant>,
}

// Tells whether pop-outs are held back for the asked window and the hold has not yet run out.
fn holding<W: PartialEq>(held: Option<W>, until: Option<Instant>, asked: W, now: Instant) -> bool {
    held == Some(asked) && until.is_none_or(|until| now < until)
}

// Tells whether this window is rescaling now, so pop-outs must stay closed.
pub fn rescaling(cx: &mut Cx) -> bool {
    let (window, now) = (cx.window, cx.now);
    let held = cx.ui.slot::<Rescaling>();
    holding(held.window, held.until, window, now)
}

// Holds pop-outs back for a short while after an Interface size is saved.
pub fn brace(cx: &mut Cx) {
    let until = cx.now + BRACED;
    hold_back(cx, Some(until));
}

// Holds pop-outs back in this window until the given time, or until let go, and closes open ones.
fn hold_back(cx: &mut Cx, until: Option<Instant>) {
    *cx.ui.slot::<Rescaling>() = Rescaling { window: Some(cx.window), until };
    if let Some(scene) = cx.scene() {
        layer::viewport_moved(scene, None);
    }
}

// Lets pop-outs open again in this window, leaving a hold on another window alone.
fn let_go(cx: &mut Cx) {
    let window = cx.window;
    let held = cx.ui.slot::<Rescaling>();
    if held.window == Some(window) {
        *held = Rescaling::default();
    }
}

// ------------ The Transition ------------
// Holds the frozen frame and the layers frozen with it, the safety timer for a swap that never comes,
// the wait for every surface to be drawn at the window's scale, and the veil with its closing timer.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Waiting {
    Start { ratio: f32, ms: u32 },
    Lighten,
}

impl Waiting {
    // Returns how many polls the step may wait for its surfaces before it goes anyway.
    fn polls(self) -> u32 {
        match self {
            Waiting::Start { .. } => START_POLLS,
            Waiting::Lighten => LIGHTEN_POLLS,
        }
    }
}

#[derive(Default)]
pub struct ScaleTransition {
    pinned: bool,
    held: Vec<NodeId>,
    early: Option<f32>,
    safety: Option<u32>,
    waiting: Option<(Waiting, u32, u32)>,
    veil: Option<(LayerId, NodeId)>,
    lifting: Option<u32>,
}

impl ScaleTransition {
    // Creates the transition with the layers that freeze along with the frame.
    pub fn holding(held: Vec<NodeId>) -> ScaleTransition {
        ScaleTransition { held, ..ScaleTransition::default() }
    }

    // Acts on one backend step of the size change: freeze, scale, swap zoom, darken or lighten.
    pub fn phase(&mut self, cx: &mut Cx, frame: NodeId, phase: Phase) {
        match phase {
            Phase::Pin => self.pin(cx, frame),
            Phase::Start { ratio, zoom, ms } => {
                self.pin(cx, frame);
                self.draw_ahead(cx, zoom);
                self.safety = Some(cx.timer(Duration::from_millis(u64::from(ms)) + SAFETY));
                self.when_drawn(cx, Waiting::Start { ratio, ms });
            }
            Phase::Zoom { zoom, focus } => {
                self.waiting = None;
                window::set_zoom(cx.ui, cx.window, zoom);
                let blurred = focus_in(focus, self.pinned, self.early);
                self.unpin(cx, frame);
                if let (true, Some(scene)) = (blurred, cx.scene()) {
                    scene.set(frame, Property::Blur, FOCUS_BLUR);
                    scene.animate(frame, &[(Property::Blur, 0.0)], FOCUS);
                }
            }
            Phase::Darken => self.darken(cx),
            Phase::Lighten => self.when_drawn(cx, Waiting::Lighten),
        }
    }

    // Handles the transition's timers and tells whether the event was one of them.
    pub fn event(&mut self, cx: &mut Cx, frame: NodeId, event: &Event) -> bool {
        let Event::Timer(id) = event else {
            return false;
        };
        if self.safety == Some(*id) {
            log::warn!("[scale] the zoom change was not seen; released the layout by timer");
            self.waiting = None;
            self.unpin(cx, frame);
            return true;
        }
        if let Some((what, _, polls)) = self.waiting.filter(|(_, timer, _)| timer == id) {
            let polls = polls + 1;
            if polls >= what.polls() || window::sharp(cx.ui, cx.window) {
                self.waiting = None;
                self.go(cx, what, polls);
            } else {
                self.waiting = Some((what, cx.timer(POLL), polls));
            }
            return true;
        }
        if self.lifting == Some(*id) {
            self.lifting = None;
            if let (Some((layer, _)), Some(scene)) = (self.veil.take(), cx.scene()) {
                layer::close_layer(scene, layer);
            }
            let_go(cx);
            return true;
        }
        false
    }

    // Runs the step at once when every surface is drawn at the window's scale, otherwise polls for it.
    fn when_drawn(&mut self, cx: &mut Cx, what: Waiting) {
        if window::sharp(cx.ui, cx.window) {
            self.waiting = None;
            self.go(cx, what, 0);
        } else {
            self.waiting = Some((what, cx.timer(POLL), 0));
        }
    }

    // Starts the frame's scaling or the veil's fade out, once the surfaces are drawn.
    fn go(&mut self, cx: &mut Cx, what: Waiting, polls: u32) {
        match what {
            Waiting::Start { ratio, ms } => {
                let early = self.early;
                let Some(scene) = cx.scene() else {
                    return;
                };
                let root = scene.root();
                let (from, to) = legs(early, ratio);
                scene.set_origin(root, (0.0, 0.0));
                scene.set(root, Property::Scale, from);
                scene.animate(root, &[(Property::Scale, to)], scaling(left(ms, polls)));
            }
            Waiting::Lighten => {
                let Some((_, veil)) = self.veil else {
                    return;
                };
                if let Some(scene) = cx.scene() {
                    scene.animate(veil, &[(Property::Opacity, 0.0)], LIGHTEN);
                }
                self.lifting = Some(cx.timer(Duration::from_millis(u64::from(LIGHTEN.ms))));
            }
        }
    }

    // Freezes the frame and its held layers at the window's current size and holds pop-outs back.
    fn pin(&mut self, cx: &mut Cx, frame: NodeId) {
        if self.pinned {
            return;
        }
        hold_back(cx, None);
        let client = window::client(cx.ui, cx.window);
        if let Some(scene) = cx.scene() {
            for node in std::iter::once(frame).chain(self.held.iter().copied()) {
                scene.set_style(node, frame_style(Some((client.w, client.h))));
            }
            self.pinned = true;
        }
    }

    // Switches to a growing zoom early under a scale that keeps the frame looking as it was.
    fn draw_ahead(&mut self, cx: &mut Cx, zoom: f32) {
        if self.early.is_some() || !self.pinned {
            return;
        }
        let Some(ratio) = early(window::zoom(cx.ui, cx.window), zoom) else {
            return;
        };
        window::set_zoom(cx.ui, cx.window, zoom);
        if let Some(scene) = cx.scene() {
            let root = scene.root();
            scene.set_origin(root, (0.0, 0.0));
            scene.set(root, Property::Scale, 1.0 / ratio);
        }
        self.early = Some(ratio);
    }

    // Lets the frame fill the window again at scale one and releases pop-outs unless the veil is up.
    fn unpin(&mut self, cx: &mut Cx, frame: NodeId) {
        (self.safety, self.early) = (None, None);
        if let Some(scene) = cx.scene() {
            let root = scene.root();
            scene.set(root, Property::Scale, 1.0);
            for node in std::iter::once(frame).chain(self.held.iter().copied()) {
                scene.set_style(node, frame_style(None));
            }
        }
        self.pinned = false;
        if self.veil.is_none() {
            let_go(cx);
        }
    }

    // Opens the veil layer if needed and fades it to dark, holding pop-outs back.
    fn darken(&mut self, cx: &mut Cx) {
        (self.lifting, self.waiting) = (None, None);
        hold_back(cx, None);
        let Some(scene) = cx.scene() else {
            return;
        };
        let veil = match self.veil {
            Some((_, veil)) => veil,
            None => {
                let (layer, group) = layer::open_layer(scene, VEIL_Z, Dismiss::default());
                scene.set_style(group, frame_style(None));
                scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
                let veil = scene.add(group, Content::Box(BoxLook { fill: Fill::Solid(VEIL), ..BoxLook::default() }));
                scene.set_style(veil, frame_style(None));
                scene.set(veil, Property::Opacity, 0.0);
                self.veil = Some((layer, veil));
                veil
            }
        };
        scene.animate(veil, &[(Property::Opacity, 1.0)], DARKEN);
    }
}

// ------------ Drag Reorder ------------
// The rules of reordering a vertical list (the sidebar's games and the Settings library list): a press that moves
// 4 px picks the row up, the slot it would land in, how far the others step aside, where it settles, and Alt+arrows.

pub const DRAG_THRESHOLD: f32 = 4.0;
pub const SETTLE_MS: u32 = 170;
pub const SHIFT_MS: u32 = 180;
pub const SWAP_MS: u32 = 260;
pub const LIFT_SCALE: f32 = 1.02;
pub const KEY_HINT: &str = "games.reorderHint";

// ------------ Slots And The Held Row ------------
// Each row's top and bottom when the drag began, the step between two rows, and the held row's state: where it came
// from, the slot it would land in, how far it is pulled and whether it is dragged, settling or landing.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub top: f32,
    pub bottom: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragPhase {
    Drag,
    Settle,
    Land,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    pub from: usize,
    pub to: usize,
    pub offset: f32,
    pub step: f32,
    pub phase: DragPhase,
}

// Tells whether a press has moved far enough to pick the row up.
pub fn crossed(start_y: f32, y: f32) -> bool {
    (y - start_y).abs() >= DRAG_THRESHOLD
}

// Returns the distance between a row and the next one, or the one before for the last row.
pub fn step_of(slots: &[Slot], from: usize) -> f32 {
    match (slots.get(from), slots.get(from + 1), from.checked_sub(1).and_then(|before| slots.get(before))) {
        (Some(here), Some(next), _) => next.top - here.top,
        (Some(here), None, Some(before)) => here.top - before.top,
        _ => 0.0,
    }
}

// Keeps the held row inside the list and returns its offset with the nearest slot it would land in.
pub fn aim(slots: &[Slot], from: usize, step: f32, pulled: f32) -> Option<(f32, usize)> {
    let (first, last, here) = (slots.first()?, slots.last()?, slots.get(from)?);
    let offset = pulled.max(first.top - here.top).min(last.bottom - here.bottom);
    let stepped = if step > 0.0 { (offset / step).round() as isize } else { 0 };
    let to = (from as isize + stepped).clamp(0, slots.len() as isize - 1) as usize;
    Some((offset, to))
}

// Returns how far a row steps aside while another is held, one step toward the gap or none.
pub fn shift_for(held: &Held, index: usize) -> f32 {
    if held.to > held.from && index > held.from && index <= held.to {
        -held.step
    } else if held.to < held.from && index >= held.to && index < held.from {
        held.step
    } else {
        0.0
    }
}

// Returns where a dropped row settles relative to its start, measured by the edge it moved toward.
pub fn rest_offset(slots: &[Slot], from: usize, to: usize) -> f32 {
    let (Some(start), Some(end)) = (slots.get(from), slots.get(to)) else {
        return 0.0;
    };
    match to.cmp(&from) {
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => end.bottom - start.bottom,
        std::cmp::Ordering::Less => end.top - start.top,
    }
}

// Returns the list with the held row moved to its new slot, or none when it stays or is out of range.
pub fn preview_order<T: Clone>(ids: &[T], from: usize, to: usize) -> Option<Vec<T>> {
    if from == to || from >= ids.len() || to >= ids.len() {
        return None;
    }
    let mut order = ids.to_vec();
    let moved = order.remove(from);
    order.insert(to, moved);
    Some(order)
}

// ------------ Keyboard ------------
// Alt with Up or Down moves the focused row one slot, and nothing else held; a move past either end is refused.

// Returns the slot Alt with Up or Down moves the row to, or none for other keys or a move past either end.
pub fn key_target(key: &Key, index: usize, count: usize) -> Option<usize> {
    let mods = key.mods;
    if !key.down || !mods.alt || mods.ctrl || mods.shift || mods.win {
        return None;
    }
    let to = match key.vk {
        VK_UP => index.checked_sub(1)?,
        VK_DOWN => index + 1,
        _ => return None,
    };
    (to < count).then_some(to)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashSet};
    use std::path::Path;
    use std::time::Duration;

    use peebify_ui::event::Mods;
    use peebify_ui::spring::spring_at;

    use super::*;

    // ------------ Assets Tests ------------
    // The table holds every file of launcher/assets and nothing else, byte for byte, and a path is found with or
    // without its leading slash and by its AVIF name.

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

    // ------------ Icons Tests ------------
    // Every path string reads as SVG path data to its end, the table's names are unique and reach every icon by both of
    // its names, and each brand mark is one closed path as long as the web's.

    struct Reader<'a> {
        bytes: &'a [u8],
        at: usize,
    }

    impl Reader<'_> {
        fn skip(&mut self) {
            while self.at < self.bytes.len() && matches!(self.bytes[self.at], b' ' | b',' | b'\n' | b'\t' | b'\r') {
                self.at += 1;
            }
        }

        fn digits(&mut self) -> usize {
            let start = self.at;
            while self.at < self.bytes.len() && self.bytes[self.at].is_ascii_digit() {
                self.at += 1;
            }
            self.at - start
        }

        fn number(&mut self) -> Option<f32> {
            self.skip();
            let start = self.at;
            if self.at < self.bytes.len() && matches!(self.bytes[self.at], b'+' | b'-') {
                self.at += 1;
            }
            let mut count = self.digits();
            if self.at < self.bytes.len() && self.bytes[self.at] == b'.' {
                self.at += 1;
                count += self.digits();
            }
            if count == 0 {
                return None;
            }
            if self.at < self.bytes.len() && matches!(self.bytes[self.at], b'e' | b'E') {
                self.at += 1;
                if self.at < self.bytes.len() && matches!(self.bytes[self.at], b'+' | b'-') {
                    self.at += 1;
                }
                if self.digits() == 0 {
                    return None;
                }
            }
            std::str::from_utf8(&self.bytes[start..self.at]).ok()?.parse().ok()
        }

        fn flag(&mut self) -> Option<()> {
            self.skip();
            let found = self.bytes.get(self.at).filter(|byte| matches!(byte, b'0' | b'1'));
            self.at += 1;
            found.map(|_| ())
        }

        fn arguments(&mut self, command: u8) -> Option<()> {
            let numbers = match command.to_ascii_uppercase() {
                b'H' | b'V' => 1,
                b'M' | b'L' | b'T' => 2,
                b'S' | b'Q' => 4,
                b'C' => 6,
                b'A' => {
                    for _ in 0..3 {
                        self.number()?;
                    }
                    self.flag()?;
                    self.flag()?;
                    2
                }
                _ => return None,
            };
            for _ in 0..numbers {
                self.number()?;
            }
            Some(())
        }
    }

    fn parses(data: &str) -> bool {
        let mut reader = Reader { bytes: data.as_bytes(), at: 0 };
        let mut current: Option<u8> = None;
        loop {
            reader.skip();
            let Some(&byte) = reader.bytes.get(reader.at) else {
                return current.is_some();
            };
            if byte.is_ascii_alphabetic() {
                if !b"MmLlHhVvCcSsQqTtAaZz".contains(&byte) || (current.is_none() && !matches!(byte, b'M' | b'm')) {
                    return false;
                }
                reader.at += 1;
                current = Some(byte);
                if matches!(byte, b'Z' | b'z') {
                    continue;
                }
            }
            match current {
                Some(command) if !matches!(command, b'Z' | b'z') => {
                    if reader.arguments(command).is_none() {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }

    #[test]
    fn the_reader_takes_good_path_data_and_refuses_bad() {
        for good in ["M18 6 6 18", "m6 6 12 12", "M2 12a10 10 0 1 0 20 0Z", "M.5.5l1-1a1 1 0 01.5.5zM1 1h2"] {
            assert!(parses(good), "{good}");
        }
        for bad in ["", "L1 1", "M1", "M1 1 2", "M1 1X2 2", "M1 1a1 1 0 2 0 1 1", "M1 1Z3"] {
            assert!(!parses(bad), "{bad}");
        }
    }

    #[test]
    fn every_icon_and_mark_is_path_data() {
        let nav = [CAMERA, CIRCLE_DOT];
        let marks = [BRAND_DISCORD, BRAND_YOUTUBE, BRAND_X, BRAND_GITHUB];
        for data in LUCIDE.iter().map(|(_, _, data)| *data).chain(nav).chain(marks) {
            assert!(!data.is_empty());
            for path in data {
                assert!(parses(path), "{path}");
            }
        }
    }

    #[test]
    fn the_table_names_are_unique_and_reach_every_icon() {
        assert_eq!(LUCIDE.len(), 131);
        let mut names = HashSet::new();
        for (web, file, data) in LUCIDE {
            assert!(names.insert(*web), "{web} twice");
            assert!(web.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'));
            assert_eq!(lucide(web), Some(*data), "{web}");
            assert_eq!(lucide(file), Some(*data), "{file}");
        }
        assert_eq!(lucide("sliders-horizontal"), Some(SLIDERS_HORIZONTAL));
        assert_eq!(lucide("gamepad-2"), Some(GAMEPAD_2));
        assert_eq!(lucide("arrow-down-to-line"), Some(ARROW_DOWN_TO_LINE));
        assert_eq!(lucide("triangle-alert"), Some(ALERT_TRIANGLE));
        assert_eq!(lucide("loader-circle"), Some(LOADER_2));
        assert_eq!((lucide("x-circle"), lucide("wand-2")), (Some(X_CIRCLE), Some(WAND_SPARKLES)));
        assert_eq!(lucide("SlidersHorizontal"), None);
    }

    #[test]
    fn the_brand_marks_are_one_filled_path_each() {
        for (mark, length) in [(BRAND_DISCORD, 1263), (BRAND_YOUTUBE, 348), (BRAND_X, 147), (BRAND_GITHUB, 545)] {
            assert_eq!(mark.len(), 1);
            assert_eq!(mark[0].len(), length);
            assert!(mark[0].ends_with(['Z', 'z']), "{}", &mark[0][..12]);
        }
        assert_eq!(brand("discord"), Some(BRAND_DISCORD));
        assert_eq!(brand("github"), Some(BRAND_GITHUB));
        assert_eq!(brand("x"), Some(BRAND_X));
        assert_eq!(brand("lunite"), None);
    }

    // ------------ Custom Media Tests ------------
    // The server's animation plays, a still stands in when animation is off, a custom wallpaper leads, a game whose
    // still is not shipped shows its gradient, and icons fall back to the built-in one.

    fn remote() -> RemoteMedia {
        RemoteMedia { wallpaper: Some("C:/cache/dna/loop.mp4".to_string()), still: None }
    }

    #[test]
    fn plays_the_servers_animated_wallpaper() {
        let shown = wallpaper_for(GameId::Dna, None, Some(&remote()), true);
        assert_eq!(shown, MediaSrc::Video(PathBuf::from("C:/cache/dna/loop.mp4")));
    }

    #[test]
    fn falls_back_to_the_bundled_still_when_animation_is_off_and_the_server_has_no_still() {
        let shown = wallpaper_for(GameId::Dna, None, Some(&remote()), false);
        let built_in = super::source("/icons/wallpaper_dna_noneanimated.webp").unwrap();
        assert_eq!(shown, MediaSrc::Image(built_in));
    }

    #[test]
    fn keeps_a_custom_wallpaper_ahead_of_the_servers_animation() {
        let custom = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".to_string()) };
        let shown = wallpaper_for(GameId::Dna, Some(&custom), Some(&remote()), true);
        assert_eq!(shown, MediaSrc::Image(Source::File(PathBuf::from("C:/pics/mine.png"))));
    }

    #[test]
    fn a_game_whose_still_is_not_shipped_shows_its_gradient() {
        let shown = wallpaper_for(GameId::Wuwa, None, None, true);
        let fallback = game(GameId::Wuwa).wallpaper_fallback;
        if super::source(game(GameId::Wuwa).wallpaper_static).is_none() {
            assert_eq!(shown, MediaSrc::Gradient { wash: fallback.wash(), glow: fallback.glow() });
        }
        let still = RemoteMedia { wallpaper: Some("C:/cache/wuwa/still.webp".to_string()), still: None };
        let from_server = wallpaper_for(GameId::Wuwa, None, Some(&still), false);
        assert_eq!(from_server, MediaSrc::Image(Source::File(PathBuf::from("C:/cache/wuwa/still.webp"))));
    }

    #[test]
    fn a_default_or_unopenable_custom_icon_falls_back_to_the_built_in_one() {
        let built_in = icon_fallback(GameId::Zzz);
        assert!(built_in.is_some());
        assert_eq!(icon_src_for(GameId::Zzz, &HashMap::new()), built_in);
        let relative = MediaSlice { kind: MediaType::Custom, path: Some("icon.png".to_string()) };
        assert_eq!(icon_src_for(GameId::Zzz, &HashMap::from([(GameId::Zzz, relative)])), built_in);
        let custom = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/zzz.webp".to_string()) };
        let picked = icon_src_for(GameId::Zzz, &HashMap::from([(GameId::Zzz, custom)]));
        assert_eq!(picked, Some(Source::File(PathBuf::from("C:/pics/zzz.webp"))));
        assert!(is_video_path("C:/a/B.MOV") && !is_video_path("C:/a/b.png"));
    }

    // ------------ Remote Images Tests ------------
    // Only web addresses are fetched, the cache drops its least recently used pictures past its cap, and one address
    // always gives the same key.

    fn bytes(n: usize) -> Arc<[u8]> {
        Arc::from(vec![0u8; n])
    }

    #[test]
    fn only_web_addresses_are_fetched() {
        assert!(fetchable("https://images.gamebanana.com/a.jpg"));
        assert!(fetchable("HTTP://example.com/a.png"));
        assert!(!fetchable("C:/pics/a.png"));
        assert!(!fetchable("file:///C:/a.png"));
        assert!(!fetchable(""));
    }

    #[test]
    fn the_cache_drops_the_least_recently_used_past_its_cap() {
        let mut kept = Kept::default();
        kept.put("a", bytes(4), 10);
        kept.put("b", bytes(4), 10);
        assert!(kept.get("a").is_some());
        kept.put("c", bytes(4), 10);
        assert!(kept.get("b").is_none());
        assert!(kept.get("a").is_some() && kept.get("c").is_some());
        assert_eq!(kept.bytes, 8);
        kept.put("a", bytes(2), 10);
        assert_eq!((kept.bytes, kept.entries.len()), (6, 2));
        kept.put("huge", bytes(40), 10);
        assert_eq!((kept.entries.len(), kept.bytes), (1, 40));
    }

    #[test]
    fn the_cap_takes_the_largest_profile_banner_the_server_keeps_with_room_for_two_and_an_avatar() {
        let banner = 8 * 1024 * 1024;
        assert!(MAX_IMAGE_BYTES > banner);
        let mut kept = Kept::default();
        kept.put("banner", bytes(banner), MAX_CACHE_BYTES);
        kept.put("blurred", bytes(banner), MAX_CACHE_BYTES);
        kept.put("avatar", bytes(5 * 1024 * 1024), MAX_CACHE_BYTES);
        assert_eq!(kept.entries.len(), 3);
    }

    #[test]
    fn one_address_always_gives_the_same_key() {
        let key = |url: &str| match remote_source(url, bytes(1)) {
            Source::Bytes { key, .. } => key,
            _ => 0,
        };
        assert_eq!(key("https://a/1.png"), key("https://a/1.png"));
        assert_ne!(key("https://a/1.png"), key("https://a/2.png"));
    }

    // ------------ Motion Presets Tests ------------
    // The CSS tables redrawn by springs and a curve, the presets' damping ratios as the compositor takes them, framer's
    // default tweens, the list and collapse timings, and the loops.

    const OVERSHOOT: [f32; 41] = [
        0.0, 0.0675, 0.2346, 0.4531, 0.6816, 0.8884, 1.0534, 1.1669, 1.2286, 1.2447, 1.2255, 1.183, 1.1289, 1.0732,
        1.0233, 0.9839, 0.9573, 0.9433, 0.9402, 0.9455, 0.9563, 0.9697, 0.9832, 0.9953, 1.0046, 1.0109, 1.0141, 1.0146,
        1.0132, 1.0104, 1.0071, 1.0038, 1.0009, 0.9987, 0.9972, 0.9965, 0.9964, 0.9968, 0.9975, 0.9983, 1.0,
    ];

    fn worst(table: &[f32; 41], at: impl Fn(f32) -> f32) -> f32 {
        table.iter().enumerate().map(|(index, want)| (at(index as f32 / 40.0) - want).abs()).fold(0.0, f32::max)
    }

    fn sprung(spring: Spring, ms: f32) -> impl Fn(f32) -> f32 {
        move |u| spring_at(spring, 0.0, 1.0, 0.0, u * ms / 1000.0).0
    }

    #[test]
    fn the_overshoot_table_is_the_start_and_badge_springs_sampled() {
        let start = worst(&OVERSHOOT, sprung(SPRING_START, 630.0));
        let badge = worst(&OVERSHOOT, sprung(SPRING_BADGE, 560.0));
        assert!(start < 0.004, "start button: {start}");
        assert!(badge < 0.013, "badge pop: {badge}");
        let peak = (0..=400).map(|step| sprung(SPRING_START, 630.0)(step as f32 / 400.0)).fold(0.0, f32::max);
        assert!((peak - 1.2447).abs() < 0.002, "{peak}");
    }

    #[test]
    fn the_eight_presets_have_the_damping_ratios_of_the_sheet() {
        let presets = [
            (SPRING_THUMB, 0.7826),
            (SPRING_FLOW, 0.7442),
            (SPRING_POUR, 1.0),
            (EDGE_LEAD, 0.9953),
            (EDGE_TRAIL, 1.0),
            (SPRING_JELLY, 0.4082),
            (SPRING_DRIP, 0.5643),
            (PANEL_SLIDE, 1.0),
        ];
        for (spring, ratio) in presets {
            assert!((spring.ratio() - ratio).abs() < 0.0005, "{spring:?}: {}", spring.ratio());
        }
        for spring in [SPRING_POUR, EDGE_TRAIL, PANEL_SLIDE] {
            let raw = spring.damping / (2.0 * spring.stiffness.sqrt());
            assert!(raw > 1.0002 && raw < 1.0013, "{spring:?}: {raw}");
        }
    }

    #[test]
    fn framer_defaults_ease_out_for_opacity_and_in_out_for_the_rest() {
        assert_eq!(fade(FADE_MS), Timed { curve: EASE_OUT, ms: 120 });
        assert_eq!(tween(Property::Scale, 200).curve, EASE_OUT);
        assert_eq!(tween(Property::OffsetY, 200).curve, EASE_OUT);
        assert_eq!((TWEEN_DEFAULT.ms, TWEEN_DEFAULT.curve.x2), (300, 0.35));
        let shown = list_in();
        assert_eq!(shown.from, &[(Property::Opacity, 0.0), (Property::OffsetY, 6.0)]);
        assert!(shown.to.iter().all(|(_, _, timed)| *timed == Timed { curve: EASE_OUT_SOFT, ms: 150 }));
        let gone = list_out();
        assert!(gone.from.is_empty());
        assert_eq!(gone.to[1], (Property::Scale, 0.98, Timed { curve: EASE_IN_OUT, ms: 120 }));
        assert_eq!(RAIL_STRETCH_UP.ms + RAIL_STRETCH_DOWN.ms, 420);
        let reduced = motion::reduced();
        assert_eq!(css(150) == Motion::Instant, reduced);
        if !reduced {
            assert_eq!(css(150), Motion::Transition(Timed { curve: EASE_STANDARD, ms: 150 }));
        }
    }

    #[test]
    fn a_collapse_opens_on_flow_and_closes_on_pour_with_a_shorter_fade() {
        assert_eq!(Collapse::height(true), Motion::Spring(SPRING_FLOW));
        assert_eq!(Collapse::height(false), Motion::Spring(SPRING_POUR));
        let open = Motion::Timed(Timed { curve: EASE_STANDARD, ms: 260 });
        assert_eq!(COLLAPSE.opacity_by(true, false), open);
        assert_eq!(COLLAPSE.opacity_by(false, false), Motion::Timed(Timed { curve: EASE_OUT, ms: 182 }));
        assert_eq!(Collapse { ms: 200 }.opacity_by(false, false), Motion::Timed(Timed { curve: EASE_OUT, ms: 140 }));
        assert_eq!(COLLAPSE.opacity_by(true, true), Motion::Instant);
        let now = Instant::now();
        let mut height = Driven::new(0.0);
        let (opacity, _) = COLLAPSE.go(&mut height, true, 120.0, now);
        assert_eq!(opacity, 1.0);
        assert!(height.settled(now + Duration::from_secs(3)) && height.at(now + Duration::from_secs(3)) == 120.0);
        let (opacity, _) = COLLAPSE.go(&mut height, false, 120.0, now + Duration::from_secs(3));
        assert_eq!((opacity, height.at(now + Duration::from_secs(6))), (0.0, 0.0));
    }

    #[test]
    fn the_loops_cross_their_own_width() {
        assert_eq!((PULSE.from, PULSE.to, PULSE.timed.ms * 2, PULSE.alternate), (1.0, 0.5, 2000, true));
        assert_eq!((SPIN.to, SPIN.alternate, ACTIVITY_BAR.timed.ms * 2), (360.0, false, 1100));
        assert_eq!((shimmer(200.0).from, shimmer(200.0).to), (-200.0, 200.0));
        assert_eq!((slosh(100.0).from, slosh(100.0).to, slosh(100.0).alternate), (-150.0, 0.0, true));
        assert_eq!((shader_load(100.0).from, shader_load(100.0).to), (-35.0, 100.0));
    }

    // ------------ Scale Transition Tests ------------
    // The frame freezes from the top-left and lets go, a growing zoom is drawn ahead with no focus-in blur, and a
    // shrinking one scales the old drawing down on the expected timings.

    #[test]
    fn a_pinned_frame_keeps_its_old_size_and_a_free_one_fills_the_window() {
        let pinned = frame_style(Some((1280.0, 720.0)));
        assert_eq!(
            (pinned.size, pinned.inset.top, pinned.inset.right),
            ((Dim::Px(1280.0), Dim::Px(720.0)), Dim::Px(0.0), Dim::Auto)
        );
        let free = frame_style(None);
        assert_eq!((free.size, free.inset), ((Dim::Auto, Dim::Auto), Edges::all(Dim::Px(0.0))));
        assert_eq!(free.position, Position::Absolute);
    }

    #[test]
    fn a_growing_zoom_is_drawn_ahead_and_a_shrinking_one_keeps_the_old_drawing() {
        assert_eq!(early(1.0, 1.25), Some(1.25));
        assert_eq!(early(1.25, 1.0), None);
        assert_eq!(early(1.0, 1.0), None);
        assert_eq!(early(0.0, 1.0), None);
        assert_eq!(legs(early(1.0, 1.25), 1.25), (0.8, 1.0));
        assert_eq!(legs(early(1.0, 2.0), 2.0), (0.5, 1.0));
        assert_eq!(legs(early(1.25, 1.0), 0.8), (1.0, 0.8));
        assert!(!focus_in(true, true, early(1.0, 1.25)));
        assert!(focus_in(true, true, early(1.25, 1.0)));
        assert!(!focus_in(false, true, None) && !focus_in(true, false, None));
    }

    #[test]
    fn a_start_held_for_its_surfaces_still_ends_on_time() {
        assert_eq!(left(240, 0), 240);
        assert_eq!(left(240, 3), 192);
        assert_eq!(left(240, START_POLLS), 144);
        assert_eq!(left(240, 20), 0);
        assert_eq!(Waiting::Lighten.polls() * POLL.as_millis() as u32, 240);
    }

    #[test]
    fn pop_outs_are_held_back_only_in_the_window_rescaling_and_a_pick_lets_go_on_its_own() {
        let now = Instant::now();
        assert!(holding(Some(1), None, 1, now));
        assert!(!holding(Some(1), None, 2, now));
        assert!(!holding(None::<u32>, None, 1, now));
        assert!(holding(Some(1), Some(now + BRACED), 1, now));
        assert!(!holding(Some(1), Some(now + BRACED), 1, now + BRACED));
        assert!(BRACED > Duration::from_millis(100) && BRACED < SAFETY);
    }

    #[test]
    fn the_timings_follow_scale_transition_ts() {
        assert_eq!((scaling(240).ms, scaling(240).curve), (240, EASE_SCALE));
        assert_eq!((FOCUS.ms, FOCUS_BLUR, DARKEN.ms, LIGHTEN.ms), (180, 0.6, 100, 180));
        assert_eq!(SAFETY, Duration::from_millis(1500));
    }

    // ------------ Drag Reorder Tests ------------
    // The threshold, the clamped and rounded landing slot, how far the others step aside, where the held row settles,
    // the preview order and the keys, as useReorder.ts does them.

    fn rows(count: usize) -> Vec<Slot> {
        (0..count).map(|index| Slot { top: index as f32 * 46.0, bottom: index as f32 * 46.0 + 40.0 }).collect()
    }

    #[test]
    fn a_press_becomes_a_drag_only_past_four_pixels() {
        assert!(!crossed(100.0, 103.9));
        assert!(!crossed(100.0, 96.1));
        assert!(crossed(100.0, 104.0) && crossed(100.0, 96.0));
    }

    #[test]
    fn the_step_is_the_next_rows_distance_or_the_previous_ones_at_the_end() {
        let slots = rows(4);
        assert_eq!(step_of(&slots, 0), 46.0);
        assert_eq!(step_of(&slots, 3), 46.0);
        assert_eq!(step_of(&slots[..1], 0), 0.0);
        assert_eq!(step_of(&slots, 9), 0.0);
    }

    #[test]
    fn the_held_row_is_kept_inside_the_list_and_lands_on_the_nearest_slot() {
        let slots = rows(4);
        assert_eq!(aim(&slots, 1, 46.0, 30.0), Some((30.0, 2)));
        assert_eq!(aim(&slots, 1, 46.0, 22.0), Some((22.0, 1)));
        assert_eq!(aim(&slots, 1, 46.0, -500.0), Some((-46.0, 0)));
        assert_eq!(aim(&slots, 1, 46.0, 500.0), Some((92.0, 3)));
        assert_eq!(aim(&slots, 0, 0.0, 30.0), Some((30.0, 0)));
        assert_eq!(aim(&[], 0, 46.0, 30.0), None);
    }

    #[test]
    fn the_rows_between_step_aside_by_one_slot_toward_the_gap() {
        let down = Held { from: 1, to: 3, offset: 92.0, step: 46.0, phase: DragPhase::Drag };
        assert_eq!([0, 1, 2, 3].map(|index| shift_for(&down, index)), [0.0, 0.0, -46.0, -46.0]);
        let up = Held { from: 3, to: 1, ..down };
        assert_eq!([0, 1, 2, 3].map(|index| shift_for(&up, index)), [0.0, 46.0, 46.0, 0.0]);
        let still = Held { to: 1, ..down };
        assert!((0..4).all(|index| shift_for(&still, index) == 0.0));
    }

    #[test]
    fn a_dropped_row_settles_by_the_edge_it_moved_toward() {
        let slots = rows(4);
        assert_eq!(rest_offset(&slots, 1, 3), 92.0);
        assert_eq!(rest_offset(&slots, 3, 0), -138.0);
        assert_eq!(rest_offset(&slots, 2, 2), 0.0);
        assert_eq!(rest_offset(&slots, 2, 7), 0.0);
    }

    #[test]
    fn the_preview_moves_the_held_row_and_none_when_it_stays() {
        assert_eq!(preview_order(&["a", "b", "c", "d"], 0, 2), Some(vec!["b", "c", "a", "d"]));
        assert_eq!(preview_order(&["a", "b", "c", "d"], 3, 1), Some(vec!["a", "d", "b", "c"]));
        assert_eq!(preview_order(&["a", "b"], 1, 1), None);
        assert_eq!(preview_order(&["a", "b"], 1, 2), None);
    }

    #[test]
    fn alt_with_an_arrow_moves_one_slot_and_nothing_else_does() {
        let alt = Mods { alt: true, ..Mods::default() };
        let key = |vk: u16, mods: Mods| Key { vk, down: true, mods, ..Key::default() };
        assert_eq!(key_target(&key(VK_UP, alt), 2, 4), Some(1));
        assert_eq!(key_target(&key(VK_DOWN, alt), 2, 4), Some(3));
        assert_eq!(key_target(&key(VK_UP, alt), 0, 4), None);
        assert_eq!(key_target(&key(VK_DOWN, alt), 3, 4), None);
        assert_eq!(key_target(&key(VK_UP, Mods::default()), 2, 4), None);
        assert_eq!(key_target(&key(VK_UP, Mods { shift: true, ..alt }), 2, 4), None);
        assert_eq!(key_target(&Key { down: false, ..key(VK_UP, alt) }, 2, 4), None);
        assert_eq!(key_target(&key(0x41, alt), 2, 4), None);
        assert_eq!(KEY_HINT, "games.reorderHint");
    }
}
