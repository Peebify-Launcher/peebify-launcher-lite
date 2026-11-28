// ------------ Settings Table ------------
// A table of every toggle, dropdown and slider on the Settings page, grouped into sections and tabs. The settings
// rows are drawn from it; the default values live in settings_defaults.rs.

use crate::views::lib::i18n::t;

use self::SettingText::{Key, Name};

// ------------ Setting Types ------------
// What a row is: its text, its icon (a Lucide name), where it sits and which control it shows.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsCategory {
    General,
    Appearance,
    Games,
    Shaders,
    Mods,
    Overlay,
    Launcher,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingText {
    Key(&'static str),
    Name(&'static str),
}

impl SettingText {
    // Returns the text to show, translating a key or giving a fixed name as it is.
    pub fn text(&self) -> String {
        match self {
            Key(key) => t(key),
            Name(name) => name.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingOption {
    pub value: &'static str,
    pub label: SettingText,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choices {
    List(&'static [SettingOption]),
    Languages { system: SettingOption },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Segmented { width: Option<f32>, options: &'static [SettingOption] },
    Toggle { invert: bool },
    Select { options: Choices, unit: Option<&'static str> },
    Number { min: u32, max: u32, unit: &'static str },
    Action { button: SettingText },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct When {
    pub setting: &'static str,
    pub is: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Setting {
    pub id: &'static str,
    pub icon: &'static str,
    pub title: SettingText,
    pub description: &'static str,
    pub group: Option<&'static str>,
    pub parent: Option<&'static str>,
    pub indent: bool,
    pub folds: bool,
    pub disable_when: Option<When>,
    pub kind: Kind,
}

impl Setting {
    // Tells whether the row is greyed out because the setting it depends on holds the blocking value.
    pub fn disabled<'a>(&self, value_of: impl Fn(&str) -> Option<&'a str>) -> bool {
        self.disable_when.is_some_and(|when| value_of(when.setting) == Some(when.is))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tab {
    pub label: &'static str,
    pub icon: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingsSection {
    pub category: SettingsCategory,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub tab: Option<Tab>,
    pub settings: &'static [Setting],
}

pub const UPDATES_GROUP: &str = "settings.groups.launcherUpdates";
const PRIVACY_GROUP: &str = "settings.groups.privacy";
const STARTUP_GROUP: &str = "settings.groups.languageAndStartup";
const WINDOW_GROUP: &str = "settings.groups.windowBehavior";
const NOTICES_GROUP: &str = "settings.groups.notifications";
const DOWNLOADS_GROUP: &str = "settings.groups.gameDownloads";
const HOME_GROUP: &str = "settings.groups.homeScreen";
const SIDEBAR_GROUP: &str = "settings.groups.sidebar";
const DISPLAY_GROUP: &str = "settings.groups.display";
const SHOTS_GROUP: &str = "common.screenshots";
const RECORDING_GROUP: &str = "settings.groups.recording";

const ROW: Setting = Setting {
    id: "",
    icon: "",
    title: Name(""),
    description: "",
    group: None,
    parent: None,
    indent: false,
    folds: false,
    disable_when: None,
    kind: Kind::Toggle { invert: false },
};

const TOGGLE: Kind = Kind::Toggle { invert: false };
const SHOWN_TOGGLE: Kind = Kind::Toggle { invert: true };

// Builds a choice from its saved value and its label.
const fn option(value: &'static str, label: SettingText) -> SettingOption {
    SettingOption { value, label }
}

// Returns a segmented control of the given choices at its natural width.
const fn segmented(options: &'static [SettingOption]) -> Kind {
    Kind::Segmented { width: None, options }
}

// Returns an action row whose button shows the translated label.
const fn action(button: &'static str) -> Kind {
    Kind::Action { button: Key(button) }
}

const TRI_STATE: [SettingOption; 3] = [
    option("minimize", Key("common.minimize")),
    option("tray", Key("settings.options.toTray")),
    option("close", Key("common.close")),
];

// ------------ General ------------
// Language and startup, window behaviour, notifications, and game downloads.

const GENERAL: [Setting; 12] = [
    Setting {
        id: "language",
        icon: "languages",
        group: Some(STARTUP_GROUP),
        title: Key("language.title"),
        description: "language.description",
        kind: Kind::Select {
            options: Choices::Languages { system: option("system", Key("language.systemDefault")) },
            unit: None,
        },
        ..ROW
    },
    Setting {
        id: "startOnBoot",
        icon: "power",
        group: Some(STARTUP_GROUP),
        title: Key("settings.items.startOnBoot.title"),
        description: "settings.items.startOnBoot.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "startOnBootAction",
        icon: "app-window",
        parent: Some("startOnBoot"),
        indent: true,
        folds: true,
        group: Some(STARTUP_GROUP),
        title: Key("settings.items.startOnBootAction.title"),
        description: "settings.items.startOnBootAction.description",
        kind: segmented(&[
            option("open", Key("settings.items.startOnBootAction.options.open")),
            option("minimized", Key("settings.items.startOnBootAction.options.minimized")),
            option("tray", Key("settings.options.toTray")),
        ]),
        ..ROW
    },
    Setting {
        id: "rememberWindowState",
        icon: "frame",
        group: Some(STARTUP_GROUP),
        title: Key("settings.items.rememberWindowState.title"),
        description: "settings.items.rememberWindowState.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "launchAction",
        icon: "gamepad-2",
        group: Some(WINDOW_GROUP),
        title: Key("settings.items.launchAction.title"),
        description: "settings.items.launchAction.description",
        kind: segmented(&TRI_STATE),
        ..ROW
    },
    Setting {
        id: "closeAction",
        icon: "x",
        group: Some(WINDOW_GROUP),
        title: Key("settings.items.closeAction.title"),
        description: "settings.items.closeAction.description",
        kind: segmented(&TRI_STATE),
        ..ROW
    },
    Setting {
        id: "minimizeAction",
        icon: "minus",
        group: Some(WINDOW_GROUP),
        title: Key("settings.items.minimizeAction.title"),
        description: "settings.items.minimizeAction.description",
        kind: segmented(&TRI_STATE),
        ..ROW
    },
    Setting {
        id: "reopenAfterGameClose",
        icon: "undo-2",
        group: Some(WINDOW_GROUP),
        title: Key("settings.items.reopenAfterGameClose.title"),
        description: "settings.items.reopenAfterGameClose.description",
        disable_when: Some(When { setting: "launchAction", is: "close" }),
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "osNotifications",
        icon: "bell",
        group: Some(NOTICES_GROUP),
        title: Key("settings.items.osNotifications.title"),
        description: "settings.items.osNotifications.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "downloadSpeedLimit",
        icon: "gauge",
        group: Some(DOWNLOADS_GROUP),
        title: Key("settings.items.downloadSpeedLimit.title"),
        description: "settings.items.downloadSpeedLimit.description",
        kind: Kind::Select {
            options: Choices::List(&[
                option("0", Key("settings.items.downloadSpeedLimit.unlimited")),
                option("5", Name("5 MB/s")),
                option("10", Name("10 MB/s")),
                option("25", Name("25 MB/s")),
                option("50", Name("50 MB/s")),
                option("100", Name("100 MB/s")),
                option("250", Name("250 MB/s")),
                option("500", Name("500 MB/s")),
            ]),
            unit: Some("MB/s"),
        },
        ..ROW
    },
    Setting {
        id: "downloadWhileGaming",
        icon: "gamepad-2",
        group: Some(DOWNLOADS_GROUP),
        title: Key("settings.items.downloadWhileGaming.title"),
        description: "settings.items.downloadWhileGaming.description",
        kind: Kind::Segmented {
            width: Some(300.0),
            options: &[
                option("off", Key("settings.items.downloadWhileGaming.options.off")),
                option("slow", Key("settings.items.downloadWhileGaming.options.slow")),
                option("pause", Key("settings.items.downloadWhileGaming.options.pause")),
            ],
        },
        ..ROW
    },
    Setting {
        id: "downloadConnections",
        icon: "network",
        group: Some(DOWNLOADS_GROUP),
        title: Key("settings.items.downloadConnections.title"),
        description: "settings.items.downloadConnections.description",
        kind: Kind::Segmented {
            width: Some(300.0),
            options: &[
                option("0", Key("settings.items.downloadConnections.auto")),
                option("4", Name("4")),
                option("8", Name("8")),
                option("16", Name("16")),
                option("32", Name("32")),
            ],
        },
        ..ROW
    },
];

// ------------ Appearance ------------
// The home screen and sidebar switches (shown when on), and the display choices.

const APPEARANCE: [Setting; 12] = [
    Setting {
        id: "hideNewsPanel",
        icon: "newspaper",
        group: Some(HOME_GROUP),
        title: Key("settings.items.hideNewsPanel.title"),
        description: "settings.items.hideNewsPanel.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSocials",
        icon: "share-2",
        group: Some(HOME_GROUP),
        title: Key("settings.items.hideSocials.title"),
        description: "settings.items.hideSocials.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hidePlaytime",
        icon: "timer",
        group: Some(HOME_GROUP),
        title: Key("settings.items.hidePlaytime.title"),
        description: "settings.items.hidePlaytime.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideBottomRightButtons",
        icon: "mouse-pointer-click",
        group: Some(HOME_GROUP),
        title: Key("settings.items.hideBottomRightButtons.title"),
        description: "settings.items.hideBottomRightButtons.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarPlaytime",
        icon: "line-chart",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarPlaytime.title"),
        description: "settings.items.hideSidebarPlaytime.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarGallery",
        icon: "images",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarGallery.title"),
        description: "settings.items.hideSidebarGallery.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarDownloads",
        icon: "download",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarDownloads.title"),
        description: "settings.items.hideSidebarDownloads.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarMods",
        icon: "puzzle",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarMods.title"),
        description: "settings.items.hideSidebarMods.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarVersion",
        icon: "tag",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarVersion.title"),
        description: "settings.items.hideSidebarVersion.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "uiScale",
        icon: "zoom-in",
        group: Some(DISPLAY_GROUP),
        title: Key("settings.items.uiScale.title"),
        description: "settings.items.uiScale.description",
        kind: Kind::Select {
            options: Choices::List(&[
                option("80", Name("80%")),
                option("90", Name("90%")),
                option("100", Key("settings.items.uiScale.options.default")),
                option("110", Name("110%")),
                option("125", Name("125%")),
                option("150", Name("150%")),
                option("175", Name("175%")),
                option("200", Name("200%")),
            ]),
            unit: None,
        },
        ..ROW
    },
    Setting {
        id: "animatedWallpaper",
        icon: "film",
        group: Some(DISPLAY_GROUP),
        title: Key("settings.items.animatedWallpaper.title"),
        description: "settings.items.animatedWallpaper.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "timeFormat",
        icon: "clock",
        group: Some(DISPLAY_GROUP),
        title: Key("settings.items.timeFormat.title"),
        description: "settings.items.timeFormat.description",
        kind: segmented(&[
            option("system", Key("settings.items.timeFormat.options.system")),
            option("12", Key("settings.items.timeFormat.options.h12")),
            option("24", Key("settings.items.timeFormat.options.h24")),
        ]),
        ..ROW
    },
];

// ------------ Mods ------------
// The GameBanana switch the Mods page shows.

const MODS: [Setting; 1] = [Setting {
    id: "showNsfwMods",
    icon: "eye-off",
    group: Some("settings.groups.gameBanana"),
    title: Key("settings.items.showNsfwMods.title"),
    description: "settings.items.showNsfwMods.description",
    kind: TOGGLE,
    ..ROW
}];

// ------------ Overlay ------------
// The overlay switch, then its screenshot and recording choices, each greyed while the overlay is off.

const OVERLAY: [Setting; 8] = [
    Setting {
        id: "overlayEnabled",
        icon: "monitor",
        group: Some("common.overlay"),
        title: Key("settings.items.overlayEnabled.title"),
        description: "settings.items.overlayEnabled.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "overlayShotFormat",
        icon: "file-image",
        parent: Some("overlayEnabled"),
        group: Some(SHOTS_GROUP),
        title: Key("settings.items.overlayShotFormat.title"),
        description: "settings.items.overlayShotFormat.description",
        kind: segmented(&[option("png", Name("PNG")), option("jpeg", Name("JPEG"))]),
        ..ROW
    },
    Setting {
        id: "overlayShotQuality",
        icon: "sliders-horizontal",
        parent: Some("overlayEnabled"),
        indent: true,
        group: Some(SHOTS_GROUP),
        title: Key("settings.items.overlayShotQuality.title"),
        description: "settings.items.overlayShotQuality.description",
        kind: Kind::Number { min: 40, max: 100, unit: "%" },
        ..ROW
    },
    Setting {
        id: "overlayShotToast",
        icon: "message-square",
        parent: Some("overlayEnabled"),
        group: Some(SHOTS_GROUP),
        title: Key("settings.items.overlayShotToast.title"),
        description: "settings.items.overlayShotToast.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "overlayRecRes",
        icon: "ratio",
        parent: Some("overlayEnabled"),
        group: Some(RECORDING_GROUP),
        title: Key("settings.items.overlayRecRes.title"),
        description: "settings.items.overlayRecRes.description",
        kind: segmented(&[
            option("native", Key("settings.items.overlayRecRes.options.native")),
            option("1440", Name("1440p")),
            option("1080", Name("1080p")),
            option("720", Name("720p")),
        ]),
        ..ROW
    },
    Setting {
        id: "overlayRecFps",
        icon: "fast-forward",
        parent: Some("overlayEnabled"),
        group: Some(RECORDING_GROUP),
        title: Key("settings.items.overlayRecFps.title"),
        description: "settings.items.overlayRecFps.description",
        kind: segmented(&[option("30", Name("30")), option("60", Name("60")), option("120", Name("120"))]),
        ..ROW
    },
    Setting {
        id: "overlayRecCodec",
        icon: "file-video",
        parent: Some("overlayEnabled"),
        group: Some(RECORDING_GROUP),
        title: Key("settings.items.overlayRecCodec.title"),
        description: "settings.items.overlayRecCodec.description",
        kind: segmented(&[
            option("h264", Name("H.264")),
            option("hevc", Name("HEVC (H.265)")),
            option("av1", Name("AV1")),
        ]),
        ..ROW
    },
    Setting {
        id: "overlayRecQuality",
        icon: "sparkles",
        parent: Some("overlayEnabled"),
        group: Some(RECORDING_GROUP),
        title: Key("settings.items.overlayRecQuality.title"),
        description: "settings.items.overlayRecQuality.description",
        kind: segmented(&[
            option("efficient", Key("settings.items.overlayRecQuality.options.efficient")),
            option("balanced", Key("settings.items.overlayRecQuality.options.balanced")),
            option("high", Key("settings.items.overlayRecQuality.options.high")),
        ]),
        ..ROW
    },
];

// ------------ Launcher ------------
// Launcher updates, privacy, troubleshooting and the danger zone.

const LAUNCHER: [Setting; 6] = [
    Setting {
        id: "checkForUpdates",
        icon: "refresh-cw",
        group: Some(UPDATES_GROUP),
        title: Key("settings.items.checkForUpdates.title"),
        description: "settings.items.checkForUpdates.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "updateBehavior",
        icon: "arrow-down-to-line",
        group: Some(UPDATES_GROUP),
        title: Key("settings.items.updateBehavior.title"),
        description: "settings.items.updateBehavior.description",
        kind: segmented(&[
            option("notify", Key("settings.items.updateBehavior.options.notify")),
            option("auto", Key("settings.items.updateBehavior.options.auto")),
        ]),
        ..ROW
    },
    Setting {
        id: "allowRollback",
        icon: "history",
        group: Some(UPDATES_GROUP),
        title: Key("settings.items.allowRollback.title"),
        description: "settings.items.allowRollback.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "peebifyContent",
        icon: "newspaper",
        group: Some(PRIVACY_GROUP),
        title: Key("settings.items.peebifyContent.title"),
        description: "settings.items.peebifyContent.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "openLogs",
        icon: "scroll-text",
        group: Some("settings.groups.troubleshooting"),
        title: Key("settings.items.openLogs.title"),
        description: "settings.items.openLogs.description",
        kind: action("settings.items.openLogs.button"),
        ..ROW
    },
    Setting {
        id: "clearData",
        icon: "trash-2",
        group: Some("settings.groups.dangerZone"),
        title: Key("settings.items.clearData.title"),
        description: "settings.items.clearData.description",
        kind: Kind::Action { button: Key("settings.items.clearData.button") },
        ..ROW
    },
];

// ------------ Sections ------------
// The sections in SettingsCategory order; every one but Mods (a page of its own) is a tab of Settings.

pub static SETTINGS_SECTIONS: [SettingsSection; 7] = [
    SettingsSection {
        category: SettingsCategory::General,
        title: "settings.sections.general.title",
        subtitle: "settings.sections.general.subtitle",
        tab: Some(Tab { label: "settings.sections.general.title", icon: "sliders-horizontal" }),
        settings: &GENERAL,
    },
    SettingsSection {
        category: SettingsCategory::Appearance,
        title: "settings.sections.appearance.title",
        subtitle: "settings.sections.appearance.subtitle",
        tab: Some(Tab { label: "settings.sections.appearance.title", icon: "palette" }),
        settings: &APPEARANCE,
    },
    SettingsSection {
        category: SettingsCategory::Games,
        title: "settings.sections.games.title",
        subtitle: "settings.sections.games.subtitle",
        tab: Some(Tab { label: "settings.sections.games.title", icon: "gamepad-2" }),
        settings: &[],
    },
    SettingsSection {
        category: SettingsCategory::Shaders,
        title: "common.shaders",
        subtitle: "settings.sections.shaders.subtitle",
        tab: Some(Tab { label: "common.shaders", icon: "zap" }),
        settings: &[],
    },
    SettingsSection {
        category: SettingsCategory::Mods,
        title: "common.mods",
        subtitle: "settings.sections.mods.subtitle",
        tab: None,
        settings: &MODS,
    },
    SettingsSection {
        category: SettingsCategory::Overlay,
        title: "common.overlay",
        subtitle: "settings.sections.overlay.subtitle",
        tab: Some(Tab { label: "common.overlay", icon: "monitor-play" }),
        settings: &OVERLAY,
    },
    SettingsSection {
        category: SettingsCategory::Launcher,
        title: "settings.sections.launcher.title",
        subtitle: "settings.sections.launcher.subtitle",
        tab: Some(Tab { label: "settings.sections.launcher.title", icon: "info" }),
        settings: &LAUNCHER,
    },
];

// Returns the settings section of a category.
pub fn section(category: SettingsCategory) -> &'static SettingsSection {
    &SETTINGS_SECTIONS[category as usize]
}

// Walks every setting row of every section, in page order.
pub fn all_settings() -> impl Iterator<Item = &'static Setting> {
    SETTINGS_SECTIONS.iter().flat_map(|section| section.settings.iter())
}

// Returns the rows of the Mods section.
pub fn mods_settings() -> &'static [Setting] {
    section(SettingsCategory::Mods).settings
}

// Finds the setting row with the given id, or nothing when there is none.
pub fn setting(id: &str) -> Option<&'static Setting> {
    all_settings().find(|setting| setting.id == id)
}

// ------------ Links ------------
// The pages the settings and About credits open.

pub const PEEBIFY_DISCORD_URL: &str = "https://discord.gg/RFmCB499xy";
pub const PEEBIFY_SITE_URL: &str = "https://peebify.net";
pub const XXMI_URL: &str = "https://github.com/SpectrumQT/XXMI-Launcher";
pub const SCSKILLER_URL: &str = "https://github.com/BlueHeisenberg/SCSKiller";

// ------------ Tests ------------
// The sections sit in category order with the web's tabs, ids are unique, parents and disable rules name real
// settings, every row has its text and icon, and the links sit under the site.

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;
    use crate::views::lib::icons;

    #[test]
    fn every_row_and_tab_icon_is_a_known_lucide_icon() {
        let rows = all_settings().chain(mods_settings()).map(|s| s.icon);
        let tabs = SETTINGS_SECTIONS.iter().filter_map(|s| s.tab.as_ref()).map(|tab| tab.icon);
        for name in rows.chain(tabs) {
            assert!(icons::lucide(name).is_some(), "{name}");
        }
    }

    #[test]
    fn sections_sit_in_category_order_and_mods_has_no_tab() {
        for (index, section) in SETTINGS_SECTIONS.iter().enumerate() {
            assert_eq!(section.category as usize, index);
        }
        let tabs: Vec<SettingsCategory> =
            SETTINGS_SECTIONS.iter().filter(|s| s.tab.is_some()).map(|s| s.category).collect();
        assert_eq!(
            tabs,
            [
                SettingsCategory::General,
                SettingsCategory::Appearance,
                SettingsCategory::Games,
                SettingsCategory::Shaders,
                SettingsCategory::Overlay,
                SettingsCategory::Launcher,
            ]
        );
        assert!(section(SettingsCategory::Games).settings.is_empty());
        let mods: Vec<&str> = mods_settings().iter().map(|s| s.id).collect();
        assert_eq!(mods, ["showNsfwMods"]);
    }

    #[test]
    fn ids_are_unique_and_parents_and_rules_name_settings() {
        let mut seen = HashSet::new();
        for setting in all_settings() {
            assert!(seen.insert(setting.id), "{} twice", setting.id);
            assert!(!setting.id.is_empty() && !setting.icon.is_empty() && !setting.description.is_empty());
            assert!(matches!(setting.title, Key(key) if !key.is_empty()), "{}", setting.id);
            if let Some(parent) = setting.parent {
                let kind = super::setting(parent).map(|found| found.kind);
                assert!(matches!(kind, Some(Kind::Toggle { .. })), "{} parent", setting.id);
            }
            assert!(!setting.folds || setting.parent.is_some(), "{} folds", setting.id);
            if let Some(when) = setting.disable_when {
                assert!(super::setting(when.setting).is_some(), "{} rule", setting.id);
            }
        }
        assert_eq!(seen.len(), 39);
    }

    #[test]
    fn choices_are_unique_and_labelled() {
        for setting in all_settings() {
            let options: Vec<SettingOption> = match setting.kind {
                Kind::Segmented { options, .. } | Kind::Select { options: Choices::List(options), .. } => options.to_vec(),
                Kind::Select { options: Choices::Languages { system }, .. } => vec![system],
                Kind::Toggle { .. } | Kind::Number { .. } | Kind::Action { .. } => continue,
            };
            assert!(!options.is_empty(), "{}", setting.id);
            let values: HashSet<&str> = options.iter().map(|o| o.value).collect();
            assert_eq!(values.len(), options.len(), "{} repeats a choice", setting.id);
            for choice in &options {
                assert!(!matches!(choice.label, Key("") | Name("")), "{}", setting.id);
            }
        }
    }

    #[test]
    fn a_rule_greys_its_row_only_on_the_named_value() {
        let Some(reopen) = setting("reopenAfterGameClose") else {
            panic!("reopenAfterGameClose is in the table");
        };
        let values: HashMap<&str, &str> = HashMap::from([("launchAction", "close")]);
        assert!(reopen.disabled(|key| values.get(key).copied()));
        let values: HashMap<&str, &str> = HashMap::from([("launchAction", "tray")]);
        assert!(!reopen.disabled(|key| values.get(key).copied()));
        assert!(!reopen.disabled(|_| None));
        let Some(boot) = setting("startOnBoot") else {
            panic!("startOnBoot is in the table");
        };
        assert!(!boot.disabled(|_| Some("close")));
    }

    #[test]
    fn setting_text_reads_keys_through_the_translator_and_names_as_written() {
        assert_eq!(Key("common.close").text(), t("common.close"));
        assert_eq!(Name("H.264").text(), "H.264");
    }

    #[test]
    fn the_links_are_https() {
        for url in [PEEBIFY_SITE_URL, PEEBIFY_DISCORD_URL, XXMI_URL, SCSKILLER_URL] {
            assert!(url.starts_with("https://"), "{url}");
        }
    }
}
