// ------------ Sidebar Tests ------------
// A game's spoken name says whether it runs and has an update, as Sidebar.tsx builds it.

use super::*;

#[test]
fn a_games_name_says_it_runs_or_has_an_update() {
    assert_eq!(game_label("Genshin Impact", false, false), "Genshin Impact");
    assert_eq!(game_label("Genshin Impact", true, false), "Genshin Impact, playing now");
    assert_eq!(game_label("Genshin Impact", false, true), "Genshin Impact, update available");
    assert_eq!(game_label("Genshin Impact", true, true), "Genshin Impact, playing now, update available");
    assert_eq!(
        NAV.map(|(view, ..)| view),
        [View::Home, View::Playtime, View::Gallery, View::Downloads, View::Mods, View::Settings]
    );
    assert_eq!((NAV_PILL, GAME_PILL), ((3.0, 22.0, 9.0), (2.0, 18.0, 11.0)));
}
