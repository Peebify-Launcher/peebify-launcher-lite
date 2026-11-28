// ------------ Bottom Right Actions Tests ------------
// The menus' width breakpoint, the tools' labels and icons, and which quick actions are open for each game state.

use super::*;

#[test]
fn the_menus_widen_at_1000_px() {
    assert_eq!(menu_width(999.0), 200.0);
    assert_eq!(menu_width(1000.0), 236.0);
    assert_eq!(scroll_style(700.0).max.1, Dim::Px(576.0));
}

#[test]
fn a_tool_loses_the_games_name_and_official_becomes_the_site() {
    let official = "Official Site";
    assert_eq!(tool_label("Wuthering Waves Map", "Wuthering Waves", "WuWa", official), "Map");
    assert_eq!(tool_label("wuwa: Tier list", "Wuthering Waves", "WuWa", official), "Tier list");
    assert_eq!(tool_label("WuWa — Tracker", "Wuthering Waves", "WuWa", official), "Tracker");
    assert_eq!(tool_label("Wuthering Waves Official", "Wuthering Waves", "WuWa", official), official);
    assert_eq!(tool_label("WuWa", "Wuthering Waves", "WuWa", official), "WuWa");
    assert_eq!(tool_label("  Prydwen  ", "Wuthering Waves", "WuWa", official), "Prydwen");
}

#[test]
fn a_tool_icon_follows_the_words_in_its_name() {
    assert_eq!(tool_icon("Official Homepage"), GLOBE);
    assert_eq!(tool_icon("Patch Blog"), NEWSPAPER);
    assert_eq!(tool_icon("Convene Tracker"), LINE_CHART);
    assert_eq!(tool_icon("Interactive Map"), MAP);
    assert_eq!(tool_icon("Tier List"), HAMMER);
    assert_eq!(tool_icon("Fandom Wiki"), BOOK_OPEN);
    assert_eq!(tool_icon("Community Hub"), SHARE_2);
    assert_eq!(tool_icon("Prydwen"), EXTERNAL_LINK);
}

fn actions(change: impl FnOnce(&mut GameActions)) -> GameActions {
    let mut actions = GameActions {
        id: GameId::Wuwa,
        game: game(GameId::Wuwa),
        managed: true,
        installed: false,
        partial: false,
        running: false,
        job_active: false,
        steam: None,
        steam_copy: false,
        uninstall_blocker: None,
    };
    change(&mut actions);
    actions
}

#[test]
fn a_missing_game_can_only_be_located_or_have_its_screenshots_opened() {
    let items = quick_items(&actions(|_| {}));
    let open: Vec<QuickKind> = items.iter().filter(|item| !item.disabled).map(|item| item.kind).collect();
    assert_eq!(open, [QuickKind::Screenshots, QuickKind::Locate]);
    assert!(items.last().is_some_and(|item| item.label == t("home.quickSettings.uninstallGame")));
    let partial = quick_items(&actions(|actions| actions.partial = true));
    assert!(partial
        .last()
        .is_some_and(|item| !item.disabled && item.label == t("home.quickSettings.discardDownload")));
}

#[test]
fn a_running_job_blocks_repairs_moving_and_uninstalling_with_its_reason() {
    let busy = actions(|actions| {
        (actions.installed, actions.job_active) = (true, true);
        actions.uninstall_blocker = Some(job_active_blocker());
    });
    let items = quick_items(&busy);
    let find = |kind| items.iter().find(|item| item.kind == kind).cloned();
    assert!(
        find(QuickKind::FullRepair).is_some_and(|item| item.disabled && item.hint == Some(job_active_blocker()))
    );
    assert!(find(QuickKind::Move).is_some_and(|item| item.disabled));
    assert!(find(QuickKind::Uninstall).is_some_and(|item| item.disabled && item.hint.is_some()));
    assert!(find(QuickKind::CheckUpdates).is_some_and(|item| !item.disabled));
}
