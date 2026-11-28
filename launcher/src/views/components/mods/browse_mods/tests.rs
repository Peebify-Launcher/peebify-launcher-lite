// ------------ Browse Mods Tests ------------
// The sorts on offer, the page size and category readings, when typing searches, the toolbar line, the pager line
// and which body shows for each state of the feed, and the last page shown again while it is read afresh.

use super::*;
use super::list::{body_kind, BodyKind};

#[test]
fn relevance_is_offered_only_while_searching() {
    let plain: Vec<_> = sort_choices(false).into_iter().map(|(sort, _)| sort).collect();
    assert_eq!(plain.first(), Some(&GameBananaSort::New));
    assert!(!plain.contains(&GameBananaSort::Relevance) && plain.len() == 5);
    let searching = sort_choices(true);
    assert_eq!(searching[0], (GameBananaSort::Relevance, "mods.browse.sort.relevance"));
    assert_eq!(searching.len(), 6);
    let place = Place { query: "hat".to_string(), ..Place::default() };
    assert_eq!((Place::default().active_sort(), place.active_sort()), (GameBananaSort::New, GameBananaSort::Relevance));
}

#[test]
fn the_page_size_falls_back_to_sixteen_and_category_zero_is_all() {
    assert_eq!((per_page_of("24"), per_page_of(""), per_page_of("0"), per_page_of("many")), (24, 16, 16, 16));
    assert_eq!((category_of("0"), category_of("12"), category_of("")), (None, Some(12), None));
    let place = Place::default();
    assert_eq!((place.page, place.category.as_str(), place.search_sort), (1, "0", GameBananaSort::Relevance));
}

#[test]
fn typing_searches_only_once_the_trimmed_text_differs() {
    assert_eq!(settled_query(" hat ", ""), Some("hat".to_string()));
    assert_eq!(settled_query("hat  ", "hat"), None);
    assert_eq!(settled_query("", "hat"), Some(String::new()));
    assert_eq!(settled_query("   ", ""), None);
}

#[test]
fn the_line_warns_until_a_search_then_tells_how_much_loaded() {
    assert_eq!(summary("", (3.0, 9.0, true)), t("mods.browse.disclaimer"));
    let all = tv("mods.browse.allMatches", &[("query", Arg::Text("hat".to_string()))]);
    assert_eq!(summary("hat", (3.0, 3.0, false)), all);
    let some = tv(
        "mods.browse.truncated",
        &[("shown", Arg::Number(3.0)), ("total", Arg::Number(90.0)), ("query", Arg::Text("hat".to_string()))],
    );
    assert_eq!(summary("hat", (3.0, 90.0, true)), some);
    assert_eq!(page_line(2, 5.0), tv("mods.browse.pageOf", &[("page", Arg::Number(2.0)), ("total", Arg::Number(5.0))]));
    assert_eq!(page_line(2, 1.0), tv("mods.browse.page", &[("page", Arg::Number(2.0))]));
    assert_eq!(empty_text(""), t("mods.browse.noMods"));
}

#[test]
fn the_body_follows_the_feed() {
    let mut feed = Feed { loading: true, ..Feed::default() };
    assert_eq!(body_kind(&feed), BodyKind::Waiting);
    feed.loading = false;
    assert_eq!(body_kind(&feed), BodyKind::Empty);
    feed.mods.push(GameBananaMod::default());
    assert_eq!(body_kind(&feed), BodyKind::Grid);
    feed.loading = true;
    assert_eq!(body_kind(&feed), BodyKind::Grid);
    feed.error = Some("HTTP 503".to_string());
    assert_eq!(body_kind(&feed), BodyKind::Failed);
}

#[test]
fn the_last_page_shows_again_only_for_the_same_place_and_size_and_its_refresh_is_quiet() {
    let page = FeedPage { mods: vec![GameBananaMod::default()], total_pages: 3.0, ..FeedPage::default() };
    let shelf = (Place::default(), "24".to_string(), page.clone());
    assert_eq!(shelved(Some(&shelf), &Place::default(), "24"), Some(&page));
    assert_eq!(shelved(Some(&shelf), &Place::default(), "48"), None);
    assert_eq!(shelved(Some(&shelf), &Place { page: 2, ..Place::default() }, "24"), None);
    assert_eq!(shelved(None, &Place::default(), "24"), None);
    let mut feed = Feed { loading: true, behind: true, ..Feed::default() };
    feed.show(page.clone());
    assert!(feed.same(&page) && !feed.busy());
    assert_eq!(body_kind(&feed), BodyKind::Grid);
    assert!(!feed.same(&FeedPage::default()));
    feed.behind = false;
    assert!(feed.busy());
}
