// ------------ Mod Cards And Pictures Tests ------------
// The hero's height, the viewer's fit inside the window and its stand-in, the arrows' steps at both ends and the
// round buttons.

use crate::views::lib::icons::{X, CHEVRON_LEFT};
use super::*;

#[test]
fn the_hero_keeps_its_pictures_shape_between_200_and_420() {
    assert_eq!(hero_height(900.0, None), 200.0);
    assert_eq!(hero_height(900.0, Some((1600, 900))), 420.0);
    assert_eq!(hero_height(600.0, Some((1600, 900))), 337.5);
    assert_eq!(hero_height(900.0, Some((3000, 300))), 200.0);
    assert_eq!(hero_height(900.0, Some((0, 300))), 200.0);
}

#[test]
fn a_picture_keeps_its_size_until_the_window_is_too_small_then_scales_as_one() {
    assert_eq!(fitted((800, 600), (1600.0, 1000.0)), (800.0, 600.0));
    let (w, h) = fitted((3000, 1000), (1000.0, 800.0));
    assert!((w - 880.0).abs() < 0.01 && (h - 880.0 / 3.0).abs() < 0.01, "{w} {h}");
    let (w, h) = fitted((1000, 3000), (1000.0, 800.0));
    assert!((h - 680.0).abs() < 0.01 && (w - 680.0 / 3.0).abs() < 0.01, "{w} {h}");
    assert_eq!(fitted((0, 10), (1000.0, 800.0)), (0.0, 0.0));
    let (w, h) = standing((1000.0, 800.0));
    assert!((w - 700.0).abs() < 0.01 && (h - 480.0).abs() < 0.01, "{w} {h}");
}

#[test]
fn the_arrows_step_without_wrapping() {
    assert_eq!(stepped(VK_LEFT, 0, 3), None);
    assert_eq!(stepped(VK_LEFT, 2, 3), Some(1));
    assert_eq!(stepped(VK_RIGHT, 1, 3), Some(2));
    assert_eq!(stepped(VK_RIGHT, 2, 3), None);
    assert_eq!(stepped(0x41, 1, 3), None);
}

#[test]
fn the_round_buttons_are_circles_of_their_icon_and_padding() {
    let close = round(X, 18.0, 10.0);
    assert_eq!((close.radius, close.fill, close.hover_fill), (19.0, white(0.08), white(0.15)));
    assert_eq!(round(CHEVRON_LEFT, 20.0, 12.0).radius * 2.0, 44.0);
    assert_eq!(close.ink, ROUND_INK);
    assert_eq!(glyph_style(close).size, (Dim::Px(38.0), Dim::Px(38.0)));
}
