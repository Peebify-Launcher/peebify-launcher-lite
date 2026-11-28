// ------------ Icons ------------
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

// ------------ Tests ------------
// Every path string reads as SVG path data to its end, the table's names are unique and reach every icon by both
// of its names, and each brand mark is one closed path as long as the web's.

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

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
}
