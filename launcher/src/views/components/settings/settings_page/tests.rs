// ------------ Settings Page Tests ------------
// The tab keys, the tabs in table order, how rows group, the underline's edges, the library column's breakpoint and
// what the page reads.

use super::*;

#[test]
fn the_arrows_wrap_and_home_and_end_jump() {
    assert_eq!(tab_key_target(VK_RIGHT, 0, 7), Some(1));
    assert_eq!(tab_key_target(VK_RIGHT, 6, 7), Some(0));
    assert_eq!(tab_key_target(VK_LEFT, 0, 7), Some(6));
    assert_eq!(tab_key_target(VK_LEFT, 3, 7), Some(2));
    assert_eq!(tab_key_target(VK_HOME, 4, 7), Some(0));
    assert_eq!(tab_key_target(VK_END, 1, 7), Some(6));
    assert_eq!(tab_key_target(0x41, 1, 7), None);
    assert_eq!(tab_key_target(VK_RIGHT, 0, 0), None);
}

#[test]
fn the_tabs_follow_the_table_and_mods_has_none() {
    let cats: Vec<SettingsCategory> = tabs().into_iter().map(|(cat, _)| cat).collect();
    use SettingsCategory::*;
    assert_eq!(cats, [General, Appearance, Games, Shaders, Overlay, Launcher]);
    assert!(tabs().iter().all(|(_, tab)| icons::lucide(tab.icon).is_some()));
}

#[test]
fn rows_group_by_runs_of_the_same_group() {
    let general = grouped(settings::section(SettingsCategory::General).settings);
    let names: Vec<Option<&str>> = general.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            Some("settings.groups.languageAndStartup"),
            Some("settings.groups.windowBehavior"),
            Some("settings.groups.notifications"),
            Some("settings.groups.gameDownloads"),
        ]
    );
    assert!(general[2].1.iter().any(|setting| setting.id == "osNotifications"));
    let appearance = grouped(settings::section(SettingsCategory::Appearance).settings);
    assert!(appearance.iter().any(|(name, _)| *name == Some(HOME_GROUP)));
    assert!(appearance.iter().any(|(name, _)| *name == Some(SIDEBAR_GROUP)));
}

#[test]
fn the_underline_spans_its_tab_and_the_library_narrows_at_1100() {
    let tab = Rect { x: 120.0, y: 0.0, w: 90.0, h: 40.0 };
    assert_eq!(underline_edges(tab, 700.0), (120.0, -490.0));
    assert_eq!(library_width(1100.0), 240.0);
    assert_eq!(library_width(1101.0), 292.0);
}

#[test]
fn the_page_reads_what_its_tabs_show() {
    for bit in [Changed::SETTINGS, Changed::SESSION, Changed::SHADERS, Changed::GAMES] {
        assert!(SettingsPage::reads().meets(bit));
    }
    for bit in [Changed::CUSTOMIZATION, Changed::LANGUAGE] {
        assert!(SettingsPage::reads().meets(bit));
    }
    assert!(!SettingsPage::reads().meets(Changed::QUEUE));
    assert!(everyone(&Event::Focus { node: None, keyboard: false }) && !everyone(&Event::Timer(1)));
}
