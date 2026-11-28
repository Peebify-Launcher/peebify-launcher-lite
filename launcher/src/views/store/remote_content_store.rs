// ------------ Remote Content Store ------------
// Things fetched from the network rather than set by the user: each game's links and its official wallpaper media.

use std::collections::HashMap;

use super::{Changed, Stores};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::GameId;
use crate::views::lib::ipc::{get_wallpaper_media, RemoteMedia};
use crate::views::lib::ipc_games::{get_game_links, GameLinks};

#[derive(Default)]
pub struct RemoteContent {
    pub links: HashMap<String, GameLinks>,
    pub media: HashMap<GameId, RemoteMedia>,
    pub media_hydrated: bool,
}

// Reads every game's links from the backend and stores them.
pub fn hydrate_links(cx: &mut Cx<'_>) {
    get_game_links(cx, |cx, _, links| {
        cx.stores.remote.links = links;
        cx.stores.changed.insert(Changed::REMOTE);
    });
}

// Replaces the stored wallpaper media wholesale and marks it as read.
pub fn apply_media(stores: &mut Stores, media: HashMap<GameId, RemoteMedia>) {
    stores.remote.media = media;
    stores.remote.media_hydrated = true;
    stores.changed.insert(Changed::REMOTE);
}

// Reads the official wallpaper media from the backend, then runs the given follow-up.
pub fn hydrate_media(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    get_wallpaper_media(cx, move |cx, screens, media| {
        apply_media(cx.stores, media);
        then(cx, screens);
    });
}

// ------------ Tests ------------
// The server's media replaces the old list wholesale and marks it read.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_media_replaces_the_old_list_wholesale() {
        let mut stores = Stores::default();
        let still = |path: &str| RemoteMedia { wallpaper: None, still: Some(path.to_string()) };
        apply_media(&mut stores, HashMap::from([(GameId::Wuwa, still("a.webp"))]));
        apply_media(&mut stores, HashMap::from([(GameId::Zzz, still("b.webp"))]));
        assert_eq!(stores.remote.media.keys().copied().collect::<Vec<_>>(), [GameId::Zzz]);
        assert!(stores.remote.media_hydrated && stores.changed.meets(Changed::REMOTE));
    }
}
