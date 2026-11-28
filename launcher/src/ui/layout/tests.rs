// ------------ Layout Tests ------------
// Layout through the flush's recording canvas, with a ruler giving each character 8 px and each line 20 px.
// Flex and grid placement, rounding, raised sizes, wraps, glides, hidden nodes, the real text service, pixel settling.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use super::*;
use crate::motion::Timed;
use crate::Curve;

const CHAR: f32 = 8.0;
const LINE: f32 = 20.0;
const WINDOW: (f32, f32) = (800.0, 600.0);
const GLIDE: Motion = Motion::Timed(Timed { curve: Curve { x1: 0.22, y1: 1.0, x2: 0.36, y2: 1.0 }, ms: 260 });

fn fresh(scale: f32) -> Scene {
    static SERIAL: AtomicU32 = AtomicU32::new(1000);
    let (mut scene, _) = crate::flush::tests::scene();
    scene.serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    scene.scale = scale;
    scene
}

fn gauge(look: &TextLook) -> Measured {
    let words: Vec<f32> = look.text.split(' ').map(|word| word.chars().count() as f32 * CHAR).collect();
    let room = look.wrap.unwrap_or(f32::INFINITY);
    let mut lines: Vec<f32> = Vec::new();
    for word in &words {
        match lines.last_mut() {
            Some(line) if *line + CHAR + word <= room => *line += CHAR + word,
            _ => lines.push(*word),
        }
    }
    if let Trim::Lines(most) = look.trim {
        lines.truncate(usize::from(most));
    }
    let widest = |all: &[f32]| all.iter().copied().fold(0.0, f32::max);
    let (width, count) = (widest(&lines), lines.len());
    let (height, lines, min_width) = (count as f32 * LINE, count as u32, widest(&words));
    Measured { width, height, lines, min_width, overhang: 0.0, baseline: LINE }
}

fn measured(scene: &mut Scene, reduced: bool) -> Vec<String> {
    let mut seen = Vec::new();
    lay(scene, WINDOW, reduced, &mut |look, _| {
        seen.push(look.text.clone());
        gauge(look)
    });
    seen
}

fn laid_out(scene: &mut Scene) -> Vec<String> {
    measured(scene, false)
}

fn flow() -> Style {
    Style { position: Position::Relative, ..Style::default() }
}

fn px(value: f32) -> Dim {
    Dim::Px(value)
}

fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

fn styled(scene: &mut Scene, parent: NodeId, content: Content, style: Style) -> NodeId {
    let id = scene.add(parent, content);
    scene.set_style(id, style);
    id
}

fn block(scene: &mut Scene, parent: NodeId, w: f32, h: f32) -> NodeId {
    styled(scene, parent, Content::Group, Style { size: (px(w), px(h)), ..flow() })
}

fn laid(scene: &Scene, id: NodeId) -> Rect {
    scene.laid(id).unwrap()
}

fn text(words: &str, wrap: Option<f32>, trim: Trim, centered: bool) -> Content {
    let Content::Text(look) = crate::flush::tests::words(words) else { unreachable!() };
    Content::Text(TextLook { wrap, trim, centered, ..look })
}

fn wrap(scene: &Scene, id: NodeId) -> Option<f32> {
    let Some(Content::Text(look)) = scene.content(id) else { unreachable!() };
    look.wrap
}

fn clean_all(scene: &mut Scene) {
    for node in scene.slots.iter_mut().filter_map(|slot| slot.node.as_mut()) {
        node.dirty = Dirty::default();
    }
}

#[test]
fn a_column_and_rows_place_children_with_gaps_padding_alignment_and_spread() {
    let mut scene = fresh(1.0);
    let root = scene.root();
    let column = Style { direction: Direction::Column, gap: (0.0, 8.0), padding: Edges::all(10.0), ..flow() };
    let column = styled(&mut scene, root, Content::Group, Style { size: (px(300.0), Dim::Auto), ..column });
    let row = Style { gap: (12.0, 0.0), align: Align::Center, ..flow() };
    let row = styled(&mut scene, column, Content::Group, row);
    let [a, b] = [(40.0, 20.0), (60.0, 30.0)].map(|(w, h)| block(&mut scene, row, w, h));
    let below = block(&mut scene, column, 50.0, 10.0);
    let spread = styled(&mut scene, column, Content::Group, Style { justify: Align::Between, ..flow() });
    let ends = [0; 3].map(|_| block(&mut scene, spread, 20.0, 10.0));
    laid_out(&mut scene);
    assert_eq!((laid(&scene, column), laid(&scene, row)), (at(0.0, 0.0, 300.0, 86.0), at(10.0, 10.0, 280.0, 30.0)));
    assert_eq!([laid(&scene, a), laid(&scene, b)], [at(0.0, 5.0, 40.0, 20.0), at(52.0, 0.0, 60.0, 30.0)]);
    assert_eq!(laid(&scene, below), at(10.0, 48.0, 50.0, 10.0));
    assert_eq!(laid(&scene, spread), at(10.0, 66.0, 280.0, 10.0));
    assert_eq!(ends.map(|id| laid(&scene, id).x), [0.0, 130.0, 260.0]);
    assert!(scene.laid(root).is_none() && !scene.dirty(column).contains(Dirty::LAYOUT));
}

#[test]
fn grow_shrink_basis_min_max_and_aspect_share_a_row_as_flexbox_does() {
    let mut scene = fresh(1.0);
    let root = scene.root();
    let mut row = |width: f32, items: &[Style]| {
        let row = styled(&mut scene, root, Content::Group, Style { size: (px(width), px(10.0)), ..flow() });
        items.iter().map(|style| styled(&mut scene, row, Content::Group, style.clone())).collect::<Vec<_>>()
    };
    let basis = |width: f32| Style { basis: px(width), ..flow() };
    let grown = row(300.0, &[Style { grow: 1.0, ..basis(100.0) }, Style { grow: 2.0, ..basis(100.0) }]);
    let shrunk = row(150.0, &[basis(100.0), Style { shrink: 3.0, ..basis(100.0) }]);
    let halves = row(300.0, &[Style { basis: Dim::Pct(50.0), ..flow() }, Style { grow: 1.0, ..flow() }]);
    let floored = row(100.0, &[Style { min: (px(70.0), Dim::Auto), ..basis(80.0) }, basis(80.0)]);
    let cap = Style { grow: 1.0, max: (px(80.0), Dim::Auto), ..flow() };
    let capped = row(300.0, &[cap, Style { grow: 1.0, ..flow() }]);
    let square = Style { size: (px(100.0), Dim::Auto), aspect: Some(2.0), align_self: Some(Align::Start), ..flow() };
    let shaped = row(300.0, &[square]);
    laid_out(&mut scene);
    let widths = |ids: &[NodeId]| ids.iter().map(|id| (laid(&scene, *id).x, laid(&scene, *id).w)).collect::<Vec<_>>();
    assert_eq!(widths(&grown), [(0.0, 133.0), (133.0, 167.0)]);
    assert_eq!(widths(&shrunk), [(0.0, 88.0), (88.0, 62.0)]);
    assert_eq!(widths(&halves), [(0.0, 150.0), (150.0, 150.0)]);
    assert_eq!(widths(&floored), [(0.0, 70.0), (70.0, 30.0)]);
    assert_eq!(widths(&capped), [(0.0, 80.0), (80.0, 220.0)]);
    assert_eq!(laid(&scene, shaped[0]), at(0.0, 0.0, 100.0, 50.0));
}

#[test]
fn a_wrapping_row_breaks_lines_and_absolute_and_percent_boxes_follow_their_parent() {
    let mut scene = fresh(1.0);
    let root = scene.root();
    let row = Style { wrap: true, gap: (10.0, 6.0), size: (px(200.0), Dim::Auto), ..flow() };
    let row = styled(&mut scene, root, Content::Group, row);
    let items = [0; 5].map(|_| block(&mut scene, row, 60.0, 20.0));
    let frame = Style { size: (px(200.0), px(100.0)), padding: Edges::all(5.0), ..flow() };
    let frame = styled(&mut scene, root, Content::Group, frame);
    let loose = Style { position: Position::Absolute, ..flow() };
    let fill = styled(&mut scene, frame, Content::Group, Style { inset: Edges::all(px(10.0)), ..loose.clone() });
    let pin = Edges { top: px(0.0), right: px(0.0), bottom: Dim::Auto, left: Dim::Auto };
    let corner = Style { inset: pin, size: (px(20.0), px(20.0)), ..loose.clone() };
    let corner = styled(&mut scene, frame, Content::Group, corner);
    let middle = Edges { top: Dim::Pct(50.0), left: Dim::Pct(50.0), ..Edges::all(Dim::Auto) };
    let middle =
        styled(&mut scene, frame, Content::Group, Style { inset: middle, size: (px(10.0), px(10.0)), ..loose });
    let half = styled(&mut scene, frame, Content::Group, Style { size: (Dim::Pct(50.0), Dim::Pct(50.0)), ..flow() });
    laid_out(&mut scene);
    let corners = items.map(|id| (laid(&scene, id).x, laid(&scene, id).y));
    assert_eq!(corners, [(0.0, 0.0), (70.0, 0.0), (140.0, 0.0), (0.0, 26.0), (70.0, 26.0)]);
    assert_eq!(laid(&scene, row).h, 46.0);
    let boxes = [at(10.0, 10.0, 180.0, 80.0), at(180.0, 0.0, 20.0, 20.0), at(100.0, 50.0, 10.0, 10.0)];
    assert_eq!([fill, corner, middle].map(|id| laid(&scene, id)), boxes);
    assert_eq!(laid(&scene, half), at(5.0, 5.0, 95.0, 45.0));
}

#[test]
fn grids_size_counted_filled_and_fixed_columns_and_spans() {
    let mut scene = fresh(1.0);
    let root = scene.root();
    let mut grid = |columns: Columns, width: f32, spans: &[u16]| {
        let grid = Style { display: Display::Grid, columns, gap: (10.0, 10.0), ..flow() };
        let grid = styled(&mut scene, root, Content::Group, Style { size: (px(width), Dim::Auto), ..grid });
        let cell = |span: u16| Style { span, size: (Dim::Auto, px(20.0)), ..flow() };
        spans.iter().map(|span| styled(&mut scene, grid, Content::Group, cell(*span))).collect::<Vec<_>>()
    };
    let counted = grid(Columns::Count(3), 320.0, &[2, 1, 1, 1]);
    let filled = grid(Columns::Fill { min: 100.0 }, 350.0, &[1, 1, 1, 1]);
    let fixed = grid(Columns::Fixed(vec![px(50.0), Dim::Auto, Dim::Pct(25.0)]), 420.0, &[1, 1, 1]);
    laid_out(&mut scene);
    let cells = |ids: &[NodeId]| ids.iter().map(|id| laid(&scene, *id)).map(|c| (c.x, c.y, c.w)).collect::<Vec<_>>();
    assert_eq!(cells(&counted), [(0.0, 0.0, 210.0), (220.0, 0.0, 100.0), (0.0, 30.0, 100.0), (110.0, 30.0, 100.0)]);
    assert_eq!(cells(&filled), [(0.0, 0.0, 110.0), (120.0, 0.0, 110.0), (240.0, 0.0, 110.0), (0.0, 30.0, 110.0)]);
    assert_eq!(cells(&fixed), [(0.0, 0.0, 50.0), (60.0, 0.0, 245.0), (315.0, 0.0, 105.0)]);
}

#[test]
fn edges_are_rounded_in_physical_px_from_absolute_positions_and_never_drift_apart() {
    for scale in [1.25f32, 1.5] {
        let mut scene = fresh(scale);
        let root = scene.root();
        let holder = scene.add(root, Content::Group);
        scene.set_rect(holder, at(0.3, 0.7, 500.0, 300.0));
        let row = Style { size: (px(100.2), px(33.2)), padding: Edges::all(0.35), ..flow() };
        let row = styled(&mut scene, holder, Content::Group, row);
        let cell = Style { grow: 1.0, basis: px(0.0), ..flow() };
        let cells = [0; 3].map(|_| styled(&mut scene, row, Content::Group, cell.clone()));
        let inner = Style { grow: 1.0, margin: Edges::all(px(0.4)), ..flow() };
        let inner = styled(&mut scene, cells[1], Content::Group, inner);
        laid_out(&mut scene);
        let own = |id: NodeId| scene.laid(id).unwrap_or(scene.node(id).unwrap().rect);
        let pixels = |id: NodeId| {
            let rect = own(id);
            let chain = std::iter::successors(scene.parent(id), |parent| scene.parent(*parent));
            let (x, y) = chain.fold((rect.x, rect.y), |(x, y), parent| (x + own(parent).x, y + own(parent).y));
            let round = |value: f32| (value * scale).round() as i32;
            [round(x), round(y), round(x + rect.w), round(y + rect.h)]
        };
        let exact = |value: f32| (value * scale).round() as i32;
        let width = (100.2 - 0.7) / 3.0;
        for (index, cell) in cells.iter().enumerate() {
            let left = 0.3 + 0.35 + width * index as f32;
            assert_eq!(pixels(*cell), [exact(left), exact(1.05), exact(left + width), exact(33.9 - 0.35)]);
            let span = laid(&scene, *cell).w * scale;
            assert!((span - span.round()).abs() < 1e-3, "{span} at {scale}");
        }
        assert_eq!((pixels(cells[0])[2], pixels(cells[1])[2]), (pixels(cells[1])[0], pixels(cells[2])[0]));
        assert_eq!(pixels(row), [exact(0.3), exact(0.7), exact(100.5), exact(33.9)]);
        let left = 0.3 + 0.35 + width + 0.4;
        assert_eq!(pixels(inner), [exact(left), exact(1.45), exact(left + width - 0.8), exact(33.9 - 0.75)]);
    }
}

#[test]
fn only_marked_subtrees_are_laid_again_and_a_new_scale_measures_every_text_again() {
    let mut scene = fresh(1.0);
    let root = scene.root();
    let column = Style { direction: Direction::Column, size: (px(200.0), Dim::Auto), ..flow() };
    let [left, right] = [0; 2].map(|_| styled(&mut scene, root, Content::Group, column.clone()));
    let left_text = styled(&mut scene, left, text("left", None, Trim::None, false), flow());
    let left_box = block(&mut scene, left, 10.0, 10.0);
    let right_text = styled(&mut scene, right, text("right", None, Trim::None, false), flow());
    styled(&mut scene, right, text("other", None, Trim::None, false), flow());
    let mut seen = laid_out(&mut scene);
    seen.sort();
    assert_eq!(seen, ["left", "other", "right"]);
    clean_all(&mut scene);
    assert!(laid_out(&mut scene).is_empty());
    assert!(scene.slots.iter().filter_map(|slot| slot.node.as_ref()).all(|node| node.dirty == Dirty::default()));
    scene.set_content(right_text, text("right side", None, Trim::None, false));
    assert_eq!(laid_out(&mut scene), ["right side"]);
    assert!([left, left_text, left_box].iter().all(|id| scene.dirty(*id) == Dirty::default()));
    assert_eq!((laid(&scene, right_text).w, scene.dirty(right_text)), (200.0, Dirty::PAINT | Dirty::ACCESS));
    scene.scale = 2.0;
    clean_all(&mut scene);
    let mut seen = laid_out(&mut scene);
    seen.sort();
    assert_eq!(seen, ["left", "other", "right side"]);
}

#[test]
fn a_watched_node_raises_its_size_once_for_each_change() {
    let mut scene = fresh(1.0);
    let root = scene.root();
    let card = block(&mut scene, root, 100.0, 40.0);
    let other = block(&mut scene, root, 10.0, 10.0);
    let sized = |w: f32| [Event::Sized { node: card, rect: at(0.0, 0.0, w, 40.0) }];
    scene.watch_size(card, true);
    laid_out(&mut scene);
    assert_eq!(scene.raised(), sized(100.0));
    laid_out(&mut scene);
    scene.watch_size(card, true);
    scene.set_style(other, Style { size: (px(20.0), px(10.0)), ..flow() });
    laid_out(&mut scene);
    assert!(scene.raised().is_empty());
    scene.set_style(card, Style { size: (px(120.0), px(40.0)), ..flow() });
    laid_out(&mut scene);
    assert_eq!(scene.raised(), sized(120.0));
    scene.watch_size(card, false);
    laid_out(&mut scene);
    scene.watch_size(card, true);
    laid_out(&mut scene);
    assert_eq!(scene.raised(), sized(120.0));
}

#[test]
fn a_text_laid_narrower_or_centred_wider_is_drawn_at_its_laid_width_and_keeps_its_own_wrap() {
    let mut scene = fresh(1.0);
    let root = scene.root();
    let row = styled(&mut scene, root, Content::Group, Style { size: (px(100.0), Dim::Auto), ..flow() });
    let label = styled(&mut scene, row, text("alpha beta gamma delta", Some(1000.0), Trim::None, false), flow());
    laid_out(&mut scene);
    assert_eq!((laid(&scene, label), wrap(&scene, label)), (at(0.0, 0.0, 100.0, 40.0), Some(100.0)));
    found(&mut scene.slots, label).unwrap().drawn = Some((1, 1.0));
    clean_all(&mut scene);
    scene.set_style(label, flow());
    scene.set_style(row, Style { size: (px(400.0), Dim::Auto), ..flow() });
    laid_out(&mut scene);
    assert_eq!((laid(&scene, label), wrap(&scene, label)), (at(0.0, 0.0, 176.0, 20.0), Some(1000.0)));
    assert_eq!((scene.dirty(label), scene.node(label).unwrap().drawn), (Dirty::PAINT, None));
    let strip = styled(&mut scene, root, Content::Group, Style { size: (px(50.0), px(20.0)), ..flow() });
    let cut = styled(&mut scene, strip, text("alpha beta", None, Trim::Ellipsis, false), flow());
    let column = Style { direction: Direction::Column, size: (px(300.0), Dim::Auto), ..flow() };
    let column = styled(&mut scene, root, Content::Group, column);
    let title = styled(&mut scene, column, text("Peebify", None, Trim::None, true), flow());
    let plain = styled(&mut scene, column, text("Library", None, Trim::None, false), flow());
    laid_out(&mut scene);
    assert_eq!((laid(&scene, cut), wrap(&scene, cut)), (at(0.0, 0.0, 50.0, 20.0), Some(50.0)));
    assert_eq!((laid(&scene, title).w, wrap(&scene, title)), (300.0, Some(300.0)));
    assert_eq!((laid(&scene, plain).w, wrap(&scene, plain)), (300.0, None));
    scene.set_style(cut, Style::default());
    laid_out(&mut scene);
    assert_eq!((laid(&scene, cut), wrap(&scene, cut)), (at(0.0, 0.0, 50.0, 20.0), Some(50.0)));
    scene.set_style(strip, Style::default());
    laid_out(&mut scene);
    assert_eq!((scene.laid(cut), wrap(&scene, cut)), (None, None));
}

#[test]
fn a_gliding_node_asks_for_the_inverse_of_its_move_and_lands_under_reduced_motion() {
    let mut scene = fresh(1.0);
    let root = scene.root();
    let list = Style { direction: Direction::Column, size: (px(200.0), Dim::Auto), ..flow() };
    let list = styled(&mut scene, root, Content::Group, list);
    let row = Style { size: (Dim::Auto, px(20.0)), glide: Some(GLIDE), ..flow() };
    let rows = [0; 3].map(|_| styled(&mut scene, list, Content::Group, row.clone()));
    measured(&mut scene, false);
    let asked = |scene: &Scene, id: NodeId| -> Vec<(Vec<(Property, f32)>, Motion)> {
        scene.node(id).unwrap().asked.iter().map(|asked| (asked.to.clone(), asked.motion)).collect()
    };
    assert!(rows.iter().all(|id| asked(&scene, *id).is_empty()));
    scene.remove(rows[0]);
    measured(&mut scene, false);
    let now = Instant::now();
    for id in [rows[1], rows[2]] {
        assert_eq!(scene.value(id, Property::OffsetY, now), 20.0);
        assert_eq!(asked(&scene, id), [(vec![(Property::OffsetY, 0.0)], GLIDE)]);
    }
    assert_eq!(laid(&scene, rows[1]), at(0.0, 0.0, 200.0, 20.0));
    scene.set(rows[1], Property::OffsetY, 0.0);
    scene.ask(rows[1], &[(Property::OffsetY, 6.0)], GLIDE, Duration::ZERO, false);
    scene.reorder(rows[2], 0);
    measured(&mut scene, false);
    assert_eq!(scene.value(rows[1], Property::OffsetY, now), -20.0);
    assert_eq!(asked(&scene, rows[1]), [(vec![(Property::OffsetY, 6.0)], GLIDE)]);
    for id in [rows[1], rows[2]] {
        scene.set(id, Property::OffsetY, 0.0);
    }
    scene.reorder(rows[1], 0);
    measured(&mut scene, true);
    for id in [rows[1], rows[2]] {
        assert!(scene.value(id, Property::OffsetY, now) == 0.0 && asked(&scene, id).is_empty());
    }
}

#[test]
fn a_hidden_node_has_no_laid_rectangle_and_nodes_outside_layout_keep_their_own() {
    let mut scene = fresh(1.0);
    let root = scene.root();
    let row = styled(&mut scene, root, Content::Group, Style { size: (px(300.0), px(20.0)), ..flow() });
    let [a, b, c] = [0; 3].map(|_| block(&mut scene, row, 50.0, 20.0));
    let inner = block(&mut scene, b, 10.0, 10.0);
    let free = scene.add(row, Content::Group);
    scene.set_rect(free, at(5.0, 5.0, 10.0, 10.0));
    laid_out(&mut scene);
    assert_eq!((laid(&scene, a).x, laid(&scene, b).x, laid(&scene, c).x), (0.0, 50.0, 100.0));
    scene.set(b, Property::Opacity, 0.8);
    let shown = Style { size: (px(50.0), px(20.0)), ..flow() };
    scene.set_style(b, Style { display: Display::None, ..shown.clone() });
    laid_out(&mut scene);
    let now = Instant::now();
    assert_eq!((scene.laid(b), scene.laid(inner), laid(&scene, c).x), (None, None, 50.0));
    assert_eq!(scene.value(b, Property::Opacity, now), 0.0);
    scene.set_style(b, shown);
    laid_out(&mut scene);
    assert_eq!((laid(&scene, b), laid(&scene, inner)), (at(50.0, 0.0, 50.0, 20.0), at(0.0, 0.0, 10.0, 10.0)));
    assert_eq!((laid(&scene, c).x, scene.value(b, Property::Opacity, now)), (100.0, 0.8));
    assert_eq!((scene.laid(free), scene.node(free).unwrap().rect), (None, at(5.0, 5.0, 10.0, 10.0)));
    scene.set_style(c, Style::default());
    laid_out(&mut scene);
    assert_eq!(scene.laid(c), None);
}

#[test]
fn a_closed_windows_record_is_dropped_and_real_text_is_measured_through_the_service() {
    let (mut kept, mut gone) = (fresh(1.0), fresh(1.0));
    laid_out(&mut kept);
    laid_out(&mut gone);
    let held = |serial: u32| RECORDS.with(|records| records.borrow().kept.iter().any(|record| record.serial == serial));
    assert!(held(kept.serial) && held(gone.serial));
    for _ in 0..64 {
        laid_out(&mut kept);
    }
    assert!(held(kept.serial) && !held(gone.serial));
    let root = kept.root();
    let label = styled(&mut kept, root, crate::flush::tests::words("Peebify"), flow());
    run(&mut kept, WINDOW, &mut Text::default());
    let rect = laid(&kept, label);
    assert!(rect.w > 10.0 && rect.h > 10.0, "{rect:?}");
}

fn passes_to_settle(scale: f32, middle: f32, snapped: bool) -> Option<usize> {
    let mut scene = fresh(scale);
    let root = scene.root();
    let place = |x: f32| Style {
        position: Position::Absolute,
        inset: Edges { top: px(0.0), right: Dim::Auto, bottom: Dim::Auto, left: px(x) },
        size: (px(100.3), px(20.0)),
        ..flow()
    };
    let bubble = styled(&mut scene, root, Content::Group, place(0.0));
    scene.watch_size(bubble, true);
    for pass in 0..20 {
        laid_out(&mut scene);
        let Some(Event::Sized { rect, .. }) = scene.raised().into_iter().find(|e| matches!(e, Event::Sized { .. }))
        else {
            return Some(pass);
        };
        let x = middle - rect.w / 2.0;
        scene.set_style(bubble, place(if snapped { on_pixels(x, scale) } else { x }));
    }
    None
}

#[test]
fn a_box_centred_on_its_own_laid_width_settles_only_on_the_pixel_grid() {
    let middles = || (0..40).map(|step| 400.0 + step as f32 * 0.05);
    assert!(middles().any(|middle| passes_to_settle(1.5, middle, false).is_none()), "the hazard is real");
    for scale in [1.0f32, 1.25, 1.5, 1.75, 2.25] {
        for middle in middles() {
            assert!(passes_to_settle(scale, middle, true).is_some_and(|passes| passes <= 3), "{middle} at {scale}");
        }
    }
    assert_eq!(on_pixels(10.4, 1.5), 16.0 / 1.5);
    assert_eq!(on_pixels(10.4, f32::NAN), 10.4);
}
