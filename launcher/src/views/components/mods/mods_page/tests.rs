// ------------ Mods Page Tests ------------
// The loader label, the setup line, each picker status, which loader rows draw, the face and the view the switch
// shows, the switch's options, the games the picker lists, and when opening the page reads nothing again.

use std::collections::HashMap;
use crate::views::lib::ipc_mods::ModSupportedGame;
use super::*;
use super::setup::millis_props;
use super::faces::{opt_in_games, picker_props};
use super::super::mods_opt_in::OptInGame;

fn status() -> ModsStatus {
    let supported = |id: &str, installed: bool, enabled: bool, banana: Option<f64>| ModSupportedGame {
        id: id.to_string(),
        variant: "wwmi".to_string(),
        game_banana_id: banana,
        installed,
        enabled,
    };
    ModsStatus {
        supports_mods: true,
        variant: Some("wwmi".to_string()),
        versions: HashMap::from([("wwmi".to_string(), "0.9.1".to_string())]),
        supported_games: vec![
            supported("wuwa", true, true, Some(20357.0)),
            supported("zzz", true, false, None),
            supported("hsr", false, false, None),
        ],
        ..ModsStatus::default()
    }
}

#[test]
fn the_loader_label_carries_its_version_when_known() {
    assert_eq!(version_label(&status()), "WWMI 0.9.1");
    let unversioned = ModsStatus { versions: HashMap::new(), ..status() };
    assert_eq!(version_label(&unversioned), "WWMI");
    assert_eq!(version_label(&ModsStatus::default()), "XXMI");
    assert_eq!(version_variant(&ModsStatus::default()), "XXMI");
}

#[test]
fn the_setup_line_follows_the_tools_and_the_game_switch() {
    let missing = ModsStatus { toolchain_installed: false, ..status() };
    assert_eq!(setup_summary(&missing, "Wuthering Waves"), t("mods.page.setup.summaryNotInstalled"));
    let installing = ModsStatus { tools_installing: true, ..missing };
    assert_eq!(setup_summary(&installing, "Wuthering Waves"), t("mods.page.setup.summaryInstalling"));
    let on = ModsStatus { toolchain_installed: true, game_enabled: true, ..status() };
    let vars = [("version", Arg::Text("WWMI 0.9.1".to_string())), ("game", Arg::Text("Wuthering Waves".to_string()))];
    assert_eq!(setup_summary(&on, "Wuthering Waves"), tv("mods.page.setup.summaryOn", &vars));
    let off = ModsStatus { game_enabled: false, ..on };
    assert_eq!(setup_summary(&off, "Wuthering Waves"), tv("mods.page.setup.summaryOff", &vars));
}

#[test]
fn each_picker_tile_says_where_its_loader_stands() {
    let variant = [("variant", Arg::Text("WWMI".to_string()))];
    assert_eq!(
        picker_subtitle(&status(), GameId::Wuwa),
        Subtitle { text: tv("mods.page.picker.on", &variant), tone: Tone::On }
    );
    assert_eq!(picker_subtitle(&status(), GameId::Zzz).text, tv("mods.page.picker.ready", &variant));
    assert_eq!(picker_subtitle(&status(), GameId::Hsr).text, tv("mods.page.picker.notInstalled", &variant));
    let installing = ModsStatus { tools_installing: true, ..status() };
    assert_eq!(picker_subtitle(&installing, GameId::Hsr).text, tv("mods.page.picker.installing", &variant));
    let none = picker_subtitle(&status(), GameId::Genshin);
    assert_eq!((none.text, none.tone), (t("mods.page.picker.noSupport"), Tone::Off));
}

#[test]
fn only_switches_choices_and_milliseconds_draw_as_loader_rows() {
    let row = |id: &str, kind| LoaderSetting { id: id.to_string(), kind, ..LoaderSetting::default() };
    let rows = [
        row("a", LoaderSettingKind::Bool),
        row("b", LoaderSettingKind::Key),
        row("c", LoaderSettingKind::Millis),
        row("d", LoaderSettingKind::Choice),
    ];
    let drawn: Vec<String> = drawn_loader_rows(&rows).into_iter().map(|row| row.id).collect();
    assert_eq!(drawn, ["a", "c", "d"]);
    let props = millis_props(&LoaderSetting { min: Some(50.0), ..row("c", LoaderSettingKind::Millis) }, false);
    assert_eq!((props.min, props.max, props.zero_label.as_str(), props.disabled), (50, 10_000, "0", true));
}

#[test]
fn the_face_follows_the_master_switch_and_browse_needs_gamebanana() {
    assert_eq!(face_kind(None), None);
    assert_eq!(face_kind(Some(&status())), Some(FaceKind::OptIn));
    let on = ModsStatus { master_enabled: true, ..status() };
    assert_eq!(face_kind(Some(&on)), Some(FaceKind::Mods));
    assert!(has_gamebanana(&status(), GameId::Wuwa) && !has_gamebanana(&status(), GameId::Zzz));
    assert_eq!(shown_tab(ModsTab::Browse, true), ModsTab::Browse);
    assert_eq!(shown_tab(ModsTab::Browse, false), ModsTab::Installed);
    assert_eq!((tab_value(ModsTab::Installed), tab_value(ModsTab::Browse)), ("installed", "browse"));
}

#[test]
fn the_switch_counts_the_library_and_offers_browse_only_with_gamebanana() {
    let counted = view_options(3, true);
    assert_eq!(
        counted[0],
        ("installed".to_string(), tv("mods.page.view.libraryCount", &[("count", Arg::Number(3.0))]))
    );
    assert_eq!(counted[1], ("browse".to_string(), t("mods.page.view.browse")));
    assert_eq!(view_options(0, false), vec![("installed".to_string(), t("mods.page.view.library"))]);
}

#[test]
fn the_picker_lists_the_capable_games_or_every_game() {
    let facts = |status: ModsStatus| Facts {
        status,
        shown: GameId::Wuwa,
        name: "Wuthering Waves",
        current: true,
        tools: true,
        show_setup: false,
        rescanning: false,
        master: true,
        count: 0,
        gamebanana: false,
        tab: ModsTab::Installed,
        loader: Vec::new(),
        scroller: None,
    };
    let some = picker_props(&facts(status()));
    assert_eq!(some.ids, Some(vec![GameId::Wuwa, GameId::Zzz, GameId::Hsr]));
    assert_eq!(some.subtitle_for.len(), 3);
    let all = picker_props(&facts(ModsStatus::default()));
    assert_eq!((all.ids, all.subtitle_for.len()), (None, GameId::ALL.len()));
    let games = opt_in_games(&status());
    assert_eq!(games[0], OptInGame { id: GameId::Wuwa, variant: "wwmi".to_string() });
}

#[test]
fn the_page_reads_nothing_again_when_every_read_of_its_game_is_in() {
    let mut stores = Stores::default();
    assert!(!already_loaded(&stores, GameId::Wuwa));
    stores.mods.status = Some(ModsStatus { toolchain_installed: true, ..status() });
    stores.mods.loaded_game = Some("wuwa".to_string());
    stores.profiles.loaded_game = Some("wuwa".to_string());
    assert!(!already_loaded(&stores, GameId::Wuwa), "the loader settings are not in yet");
    stores.overlay.loader.insert(GameId::Wuwa, Vec::new());
    assert!(already_loaded(&stores, GameId::Wuwa));
    assert!(!already_loaded(&stores, GameId::Zzz));
    stores.mods.requested_game = Some("zzz".to_string());
    assert!(!already_loaded(&stores, GameId::Wuwa), "another game's read is on its way");
    stores.mods.requested_game = Some("wuwa".to_string());
    assert!(already_loaded(&stores, GameId::Wuwa));
}
