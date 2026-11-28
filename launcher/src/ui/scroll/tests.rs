// ------------ Scroll Tests ------------
// The rules alone, then viewports in a scene: the eased wheel handed up the tree, clamping, rows and the focused row.
// Also sticky children, the edge auto-scroll, the thumb edges the canvas is handed and the thumb under the pointer.

use std::time::Duration;

use super::*;
use crate::flush::tests::{scene, words};
use crate::event::{Hit, Input};
use crate::look::{BoxLook, Edges};

const LIST: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: false };

fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

fn list(scene: &mut Scene, look: ScrollLook, tall: f32) -> (NodeId, NodeId) {
    let scroll = scene.add(scene.root(), Content::Scroll(look));
    let content = scene.add(scroll, Content::Group);
    scene.set_rect(scroll, at(0.0, 0.0, 200.0, 300.0));
    scene.set_rect(content, at(0.0, 0.0, 200.0, tall));
    (scroll, content)
}

fn lifted(scene: &Scene, id: NodeId) -> f32 {
    scene.value(id, Property::OffsetY, Instant::now())
}

#[test]
fn a_step_eases_toward_the_target_and_snaps_under_half_a_pixel() {
    assert!(near(ease(0.0, 100.0, 70.0, EASE_MS), 100.0 * (1.0 - (-1.0f32).exp())));
    assert!(near(ease(0.0, 100.0, 16.0, EASE_MS), 100.0 * (1.0 - (-16.0f32 / 70.0).exp())));
    assert!(near(ease(300.0, 200.0, 35.0, EASE_MS), 300.0 - 100.0 * (1.0 - (-0.5f32).exp())));
    assert!(near(ease(0.0, 100.0, FLING_MS, FLING_MS), 100.0 * (1.0 - (-1.0f32).exp())));
    assert_eq!(ease(99.6, 100.0, 1.0, EASE_MS), 100.0);
    assert_eq!(ease(0.0, 100.0, 5000.0, EASE_MS), 100.0);
    assert_eq!(ease(40.0, 100.0, -5.0, EASE_MS), 40.0);
    let mut offset = 0.0;
    let mut frames = 0;
    while offset != 100.0 && frames < 200 {
        offset = ease(offset, 100.0, 1000.0 / 165.0, EASE_MS);
        frames += 1;
    }
    assert!(offset == 100.0 && frames > 40 && frames < 80, "{frames}");
    assert_eq!((flung(100.0, 2.0), flung(100.0, -50.0)), (750.0, 100.0 - FASTEST_FLING * FLING_MS));
    assert_eq!((limit(300.0, 1000.0), limit(300.0, 120.0), limit(300.0, 300.4)), (700.0, 0.0, 0.0));
}

#[test]
fn a_row_window_holds_the_viewport_and_two_hundred_px_each_way_and_the_focused_row() {
    let rows = Rows { count: 300, height: 40.0, gap: 6.0 };
    assert_eq!(rows.extent(), 300.0 * 46.0 - 6.0);
    assert_eq!(window(rows, 0.0, 300.0, None), (0, 11));
    assert_eq!(window(rows, 1000.0, 300.0, None), (17, 33));
    assert_eq!(window(rows, 1000.0, 300.0, Some(2)), (2, 33));
    assert_eq!(window(rows, 1000.0, 300.0, Some(90)), (17, 91));
    assert_eq!(window(rows, 1000.0, 300.0, Some(900)), (17, 33));
    assert_eq!(window(rows, 13_500.0, 300.0, None), (289, 300));
    assert_eq!(window(Rows { count: 0, ..rows }, 0.0, 300.0, Some(0)), (0, 0));
    assert_eq!(window(Rows { count: 5, height: 0.0, gap: 0.0 }, 0.0, 300.0, None), (0, 5));
}

#[test]
fn the_thumb_follows_the_offset_and_shows_on_hover_or_always() {
    assert_eq!(thumb(300.0, 1200.0, 0.0, Bar::Hover(6.0), false), (0.0, 0.0));
    assert_eq!(thumb(300.0, 1200.0, 0.0, Bar::Hover(6.0), true), (0.0, 75.0));
    assert_eq!(thumb(300.0, 1200.0, 900.0, Bar::Hover(6.0), true), (225.0, 300.0));
    assert_eq!(thumb(300.0, 1200.0, 450.0, Bar::Always(9.0), false), (112.5, 187.5));
    assert_eq!(thumb(300.0, 300_000.0, 0.0, Bar::Always(9.0), false), (0.0, SHORTEST_THUMB));
    assert_eq!(thumb(300.0, 290.0, 0.0, Bar::Always(9.0), true), (0.0, 0.0));
    assert_eq!(thumb(300.0, 1200.0, 0.0, Bar::None, true), (0.0, 0.0));
    let hover = ScrollLook { bar: Bar::Hover(6.0), ..LIST };
    assert_eq!(spot(&hover, (300.0, 450.0), (0.0, 75.0), 1.5), Some(at(291.0, 0.0, 9.0, 113.0)));
    let always = ScrollLook { bar: Bar::Always(9.0), ..LIST };
    assert_eq!(spot(&always, (200.0, 300.0), (10.0, 85.0), 1.0), Some(at(193.0, 12.0, 5.0, 71.0)));
    assert_eq!(spot(&always, (200.0, 300.0), (0.0, 0.0), 1.0), Some(Rect::default()));
    let side = ScrollLook { axis: Axis::Horizontal, ..hover };
    assert_eq!(spot(&side, (400.0, 60.0), (20.0, 120.0), 1.0), Some(at(20.0, 54.0, 100.0, 6.0)));
    assert_eq!(spot(&ScrollLook { bar: Bar::None, ..LIST }, (1.0, 1.0), (0.0, 1.0), 1.0), None);
}

#[test]
fn only_a_hover_bar_thumb_under_the_point_is_lit() {
    let hover = ScrollLook { bar: Bar::Hover(6.0), ..LIST };
    assert!(on_thumb(&hover, (200.0, 300.0), (10.0, 85.0), (196.0, 40.0)));
    assert!(!on_thumb(&hover, (200.0, 300.0), (10.0, 85.0), (193.0, 40.0)));
    assert!(!on_thumb(&hover, (200.0, 300.0), (10.0, 85.0), (196.0, 90.0)));
    assert!(!on_thumb(&hover, (200.0, 300.0), (0.0, 0.0), (196.0, 0.0)));
    let side = ScrollLook { axis: Axis::Horizontal, ..hover };
    assert!(on_thumb(&side, (400.0, 60.0), (20.0, 120.0), (50.0, 57.0)));
    let always = ScrollLook { bar: Bar::Always(9.0), ..LIST };
    assert!(!on_thumb(&always, (200.0, 300.0), (10.0, 85.0), (196.0, 40.0)));
}

#[test]
fn sticky_nearest_edge_and_fade_follow_css() {
    assert_eq!(stuck(0.0, 0.0, 100.0, 30.0, 600.0), 0.0);
    assert_eq!(stuck(150.0, 0.0, 100.0, 30.0, 600.0), 50.0);
    assert_eq!(stuck(150.0, 8.0, 100.0, 30.0, 600.0), 58.0);
    assert_eq!(stuck(900.0, 0.0, 100.0, 30.0, 600.0), 470.0);
    assert_eq!(shown_at(100.0, 300.0, 50.0, 40.0), 50.0);
    assert_eq!(shown_at(100.0, 300.0, 380.0, 40.0), 120.0);
    assert_eq!(shown_at(100.0, 300.0, 200.0, 40.0), 100.0);
    assert_eq!(shown_at(100.0, 300.0, 600.0, 500.0), 600.0);
    assert_eq!((edge(100.0, 500.0, 120.0), edge(100.0, 500.0, 470.0), edge(100.0, 500.0, 300.0)), (-12.0, 12.0, 0.0));
    assert_eq!((edge(100.0, 500.0, 40.0), edge(100.0, 500.0, 145.9), edge(100.0, 500.0, 454.1)), (-12.0, -12.0, 12.0));
    let rail = ScrollLook { fade: 12.0, ..LIST };
    let Some(Fill::Linear { angle, stops }) = faded(&rail, 600.0) else {
        panic!("the rail fades at its ends");
    };
    let places: Vec<f32> = stops.iter().map(|(at, _)| *at).collect();
    assert_eq!((angle, places), (180.0, vec![0.0, 0.02, 0.98, 1.0]));
    assert_eq!((stops[0].1.a, stops[1].1.a, stops[3].1.a), (0.0, 1.0, 0.0));
    let Some(Fill::Linear { stops, .. }) = faded(&rail, 10.0) else {
        panic!("a short rail still fades");
    };
    assert_eq!((stops[1].0, stops[2].0), (0.5, 0.5));
    assert!(faded(&LIST, 600.0).is_none() && faded(&rail, 0.0).is_none());
}

#[test]
fn the_wheel_eases_the_content_on_the_pacer_and_settles_at_its_clamped_target() {
    crate::pacer::tests::awake();
    let (mut scene, _) = scene();
    let (scroll, content) = list(&mut scene, LIST, 1000.0);
    let row = scene.add(content, words("row"));
    scene.set_rect(row, at(0.0, 40.0, 200.0, 20.0));
    realise(&mut scene);
    assert!(moving().is_empty());
    assert!(wheel(&mut scene, row, 100.0, 0.0));
    assert_eq!((offset(&scene, scroll), moving()), (0.0, vec![7]));
    let start = view(&scene, scroll).stepped;
    assert!(tick(&mut scene, start + Duration::from_millis(16)));
    let first = 100.0 * (1.0 - (-16.0f32 / 70.0).exp());
    assert!(near(offset(&scene, scroll), first), "{}", offset(&scene, scroll));
    assert!(near(lifted(&scene, content), -first));
    assert!(wheel(&mut scene, content, 900.0, 0.0));
    assert_eq!(view(&scene, scroll).target, 700.0);
    assert!(tick(&mut scene, start + Duration::from_secs(2)));
    assert_eq!((offset(&scene, scroll), lifted(&scene, content)), (700.0, -700.0));
    assert!(moving().is_empty() && !tick(&mut scene, start + Duration::from_secs(3)));
    assert!(!wheel(&mut scene, row, 100.0, 0.0));
    assert!(wheel(&mut scene, row, -50.0, 0.0));
    scene.set_rect(content, at(0.0, 0.0, 200.0, 500.0));
    realise(&mut scene);
    assert_eq!((offset(&scene, scroll), view(&scene, scroll).target), (200.0, 200.0));
    assert_eq!(lifted(&scene, content), -200.0);
    assert!(!wheel(&mut scene, row, 0.0, 40.0));
    assert!(wheel(&mut scene, row, -100.0, 0.0));
    assert_eq!(moving(), vec![7]);
    scene.remove(scroll);
    assert!(!tick(&mut scene, start + Duration::from_secs(4)) && moving().is_empty());
}

#[test]
fn a_wheel_with_no_frame_line_lands_at_once_and_the_wheel_chains_or_is_contained() {
    let (mut scene, _) = scene();
    let (outer, page) = list(&mut scene, LIST, 2000.0);
    let inner = scene.add(page, Content::Scroll(LIST));
    let rows = scene.add(inner, Content::Group);
    scene.set_rect(inner, at(0.0, 100.0, 200.0, 100.0));
    scene.set_rect(rows, at(0.0, 0.0, 200.0, 150.0));
    assert!(wheel(&mut scene, rows, 100.0, 0.0));
    assert_eq!((offset(&scene, inner), offset(&scene, outer)), (50.0, 0.0));
    assert!(moving().is_empty());
    assert!(wheel(&mut scene, rows, 100.0, 0.0));
    assert_eq!((offset(&scene, inner), offset(&scene, outer)), (50.0, 100.0));
    scene.set_content(inner, Content::Scroll(ScrollLook { contain: true, ..LIST }));
    assert!(wheel(&mut scene, rows, 100.0, 0.0));
    assert_eq!(offset(&scene, outer), 100.0);
    let root = scene.root();
    assert!(!wheel(&mut scene, root, 100.0, 0.0));
    scroll_to(&mut scene, outer, 5000.0, false);
    assert_eq!(offset(&scene, outer), 1700.0);
    scroll_to(&mut scene, outer, -20.0, true);
    assert_eq!(offset(&scene, outer), 0.0);
}

#[test]
fn rows_are_raised_once_each_time_their_window_changes_and_a_child_is_scrolled_into_view() {
    let (mut scene, _) = scene();
    let (scroll, content) = list(&mut scene, LIST, 0.0);
    set_rows(&mut scene, scroll, Rows { count: 300, height: 40.0, gap: 6.0 });
    assert_eq!(scene.style(content).size.1, Dim::Px(300.0 * 46.0 - 6.0));
    scene.set_rect(content, at(0.0, 0.0, 200.0, 300.0 * 46.0 - 6.0));
    realise(&mut scene);
    realise(&mut scene);
    assert_eq!(scene.raised(), [Event::Rows { node: scroll, first: 0, last: 11 }]);
    scroll_to(&mut scene, scroll, 1000.0, false);
    realise(&mut scene);
    assert_eq!(scene.raised(), [Event::Rows { node: scroll, first: 17, last: 33 }]);
    assert_eq!(row_rect(&scene, scroll, 20), at(0.0, 920.0, 200.0, 40.0));
    assert_eq!(row_rect(&scene, content, 20), Rect::default());
    let row = scene.add(content, words("row 25"));
    scene.set_rect(row, row_rect(&scene, scroll, 25));
    into_view(&mut scene, scroll, row);
    assert_eq!(offset(&scene, scroll), 1000.0);
    let far = scene.add(content, words("row 60"));
    scene.set_rect(far, row_rect(&scene, scroll, 60));
    into_view(&mut scene, scroll, far);
    assert_eq!(offset(&scene, scroll), 60.0 * 46.0 + 40.0 - 300.0);
    realise(&mut scene);
    assert_eq!(scene.raised(), [Event::Rows { node: scroll, first: 50, last: 66 }]);
    realise(&mut scene);
    assert!(scene.raised().is_empty());
}

#[test]
fn a_hover_bar_shows_while_the_pointer_is_over_its_viewport_even_between_rows() {
    let (mut scene, _) = scene();
    let (scroll, content) = list(&mut scene, LIST, 1200.0);
    let row = scene.add(content, Content::Box(BoxLook::default()));
    scene.set_rect(row, at(0.0, 0.0, 200.0, 40.0));
    scene.set_input(row, Input { hit: Hit::Box, ..Input::default() });
    realise(&mut scene);
    let shown = |scene: &Scene| scene.value(scroll, Property::EdgeRight, Instant::now()) > 0.0;
    assert!(point(&mut scene, Some((100.0, 20.0))) && shown(&scene));
    point(&mut scene, Some((100.0, 150.0)));
    realise(&mut scene);
    assert!(shown(&scene), "a gap between rows is still over the viewport");
    assert!(point(&mut scene, Some((250.0, 150.0))) && !shown(&scene));
    point(&mut scene, Some((100.0, 150.0)));
    let veil = scene.add(scene.root(), Content::Box(BoxLook::default()));
    scene.set_rect(veil, at(0.0, 0.0, 400.0, 400.0));
    realise(&mut scene);
    assert!(!shown(&scene), "a layer over the viewport takes the hover");
}

#[test]
fn a_sticky_child_stays_at_its_top_within_its_parent_and_the_thumb_shows_while_hovered() {
    let (mut scene, _) = scene();
    let (scroll, content) = list(&mut scene, LIST, 1200.0);
    let section = scene.add(content, Content::Group);
    let header = scene.add(section, words("Today"));
    scene.set_rect(section, at(0.0, 100.0, 200.0, 400.0));
    scene.set_rect(header, at(0.0, 0.0, 200.0, 30.0));
    set_sticky(&mut scene, header, 0.0);
    scroll_to(&mut scene, scroll, 250.0, false);
    assert_eq!(lifted(&scene, header), 150.0);
    scroll_to(&mut scene, scroll, 600.0, false);
    assert_eq!(lifted(&scene, header), 370.0);
    scroll_to(&mut scene, scroll, 40.0, false);
    assert_eq!(lifted(&scene, header), 0.0);
    point(&mut scene, Some((100.0, 50.0)));
    realise(&mut scene);
    let value = |property| scene.value(scroll, property, Instant::now());
    assert_eq!((value(Property::EdgeLeft), value(Property::EdgeRight)), (10.0, 85.0));
    assert!(point(&mut scene, Some((197.0, 50.0))) && view(&scene, scroll).lit);
    assert!(!point(&mut scene, Some((197.0, 50.0))) && point(&mut scene, Some((100.0, 50.0))));
    assert!(!view(&scene, scroll).lit && point(&mut scene, None));
    scene.arrange(1.0);
    assert!(scene.reveal(Instant::now()).is_empty() && scene.sound());
    realise(&mut scene);
    assert_eq!(scene.value(scroll, Property::EdgeRight, Instant::now()), 0.0);
    scene.remove(section);
    realise(&mut scene);
    assert!(read(&scene, |book| book.stickies.is_empty()));
}

#[test]
fn a_drag_near_an_edge_scrolls_twelve_px_a_move_from_the_viewports_place_in_the_window() {
    let (mut scene, _) = scene();
    let (scroll, _) = list(&mut scene, ScrollLook { bar: Bar::None, ..LIST }, 1000.0);
    scene.set_rect(scroll, at(0.0, 80.0, 60.0, 400.0));
    scene.set_style(
        scroll,
        crate::look::Style { padding: Edges { bottom: 12.0, ..Edges::all(12.0) }, ..Default::default() },
    );
    edge_scroll(&mut scene, scroll, 470.0);
    edge_scroll(&mut scene, scroll, 470.0);
    assert_eq!(offset(&scene, scroll), 24.0);
    edge_scroll(&mut scene, scroll, 300.0);
    edge_scroll(&mut scene, scroll, 100.0);
    assert_eq!(offset(&scene, scroll), 12.0);
    scroll_to(&mut scene, scroll, 900.0, false);
    assert_eq!(offset(&scene, scroll), 612.0);
    edge_scroll(&mut scene, scroll, 479.0);
    assert_eq!(offset(&scene, scroll), 612.0);
}
