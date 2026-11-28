// ------------ Motion Presets ------------
// The shared springs, eases, timings and repeating loops, so every view moves the same way.
// Under reduced motion transforms land at once while fades still run.

use std::time::Instant;

use peebify_ui::motion::{self, Timed};
use peebify_ui::scene::Property;
use peebify_ui::spring::{Driven, Motion, Spring};
use peebify_ui::Curve;

// ------------ Springs ------------
// framer's springs as stiffness and damping, mass 1. The start button and the badge pop are CSS `linear()` tables
// sampled from a spring; these two springs redraw them.

// Makes a spring from its stiffness and damping, with a mass of one.
const fn spring(stiffness: f32, damping: f32) -> Spring {
    Spring { stiffness, damping }
}

pub const SPRING_THUMB: Spring = spring(500.0, 35.0);
pub const SPRING_FLOW: Spring = spring(260.0, 24.0);
pub const SPRING_POUR: Spring = spring(240.0, 31.0);
pub const EDGE_LEAD: Spring = spring(820.0, 57.0);
pub const EDGE_TRAIL: Spring = spring(440.0, 42.0);
pub const SPRING_JELLY: Spring = spring(600.0, 20.0);
pub const SPRING_DRIP: Spring = spring(380.0, 22.0);
pub const PANEL_SLIDE: Spring = spring(420.0, 41.0);
pub const SPRING_START: Spring = spring(600.0, 20.0);
pub const SPRING_BADGE: Spring = spring(785.0, 23.0);

// ------------ Eases ------------
// The cubic-bezier curves the web names and CSS's own keywords.

// Makes a cubic bezier ease from its two control points.
const fn curve(x1: f32, y1: f32, x2: f32, y2: f32) -> Curve {
    Curve { x1, y1, x2, y2 }
}

pub const EASE_OUT_SOFT: Curve = curve(0.22, 1.0, 0.36, 1.0);
pub const EASE_STANDARD: Curve = curve(0.4, 0.0, 0.2, 1.0);
pub const EASE_IN: Curve = curve(0.4, 0.0, 1.0, 1.0);
pub const EASE_BUD: Curve = curve(0.2, 0.7, 0.2, 1.0);
pub const EASE_SCALE: Curve = curve(0.65, 0.0, 0.35, 1.0);
pub const EASE_IN_OUT: Curve = curve(0.42, 0.0, 0.58, 1.0);
pub const EASE_OUT: Curve = curve(0.0, 0.0, 0.58, 1.0);
pub const EASE: Curve = curve(0.25, 0.1, 0.25, 1.0);
pub const LINEAR: Curve = curve(0.0, 0.0, 1.0, 1.0);
pub const EASE_PULSE: Curve = curve(0.4, 0.0, 0.6, 1.0);
pub const FRAMER_EASE: Curve = curve(0.25, 0.1, 0.35, 1.0);
pub const EASE_LAYOUT: Curve = curve(0.4, 0.0, 0.1, 1.0);

// ------------ Timings ------------
// Duration-only values ease out, and a value given no transition fades over 300 ms on a shallower ease.
// Transitions use the standard 150 ms curve unless one is named, and land at once under reduced motion.

pub const FADE_MS: u32 = 120;
pub const HOVER_MS: u32 = 150;
pub const SOLID_FADE_MS: u32 = 50;
pub const TWEEN_DEFAULT: Timed = Timed { curve: FRAMER_EASE, ms: 300 };
pub const PAGE_DISSOLVE: Timed = Timed { curve: EASE_OUT_SOFT, ms: 160 };
pub const LAYOUT_TWEEN: Timed = Timed { curve: EASE_LAYOUT, ms: 450 };
pub const TOOLTIP_BUD: Timed = Timed { curve: EASE_BUD, ms: 120 };
pub const RAIL_STRETCH_SCALE: f32 = 1.9;
pub const RAIL_STRETCH_UP: Timed = Timed { curve: EASE_BUD, ms: 147 };
pub const RAIL_STRETCH_DOWN: Timed = Timed { curve: EASE_BUD, ms: 273 };

// Returns an ease-out tween of the given length, the same for every property.
pub fn tween(_property: Property, ms: u32) -> Timed {
    Timed { curve: EASE_OUT, ms }
}

// Returns the ease-out tween an opacity fade of the given length uses.
pub fn fade(ms: u32) -> Timed {
    tween(Property::Opacity, ms)
}

// Returns a transition on the standard curve, or an instant change under reduced motion.
pub fn css(ms: u32) -> Motion {
    css_curve(EASE_STANDARD, ms)
}

// Returns a transition on the given curve, or an instant change under reduced motion.
pub fn css_curve(curve: Curve, ms: u32) -> Motion {
    if motion::reduced() {
        Motion::Instant
    } else {
        Motion::Transition(Timed { curve, ms })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Change {
    pub from: &'static [(Property, f32)],
    pub to: &'static [(Property, f32, Timed)],
}

const SETTLE: Timed = Timed { curve: EASE_OUT_SOFT, ms: 150 };

const ENTER: Change = Change {
    from: &[(Property::Opacity, 0.0), (Property::OffsetY, 6.0)],
    to: &[(Property::Opacity, 1.0, SETTLE), (Property::OffsetY, 0.0, SETTLE)],
};

const LEAVE: Change = Change {
    from: &[],
    to: &[
        (Property::Opacity, 0.0, Timed { curve: EASE_OUT, ms: 120 }),
        (Property::Scale, 0.98, Timed { curve: EASE_IN_OUT, ms: 120 }),
    ],
};

// Returns how a list item enters: fading in while rising six pixels into place.
pub fn list_in() -> Change {
    ENTER
}

// Returns how a list item leaves: fading out while shrinking slightly.
pub fn list_out() -> Change {
    LEAVE
}

// ------------ Collapse ------------
// A body that opens from height 0 to its full height on the flow spring and closes on the pour spring, its opacity
// fading over `ms` on the standard ease and closing in 0.7 of that. Under reduced motion both land at once.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Collapse {
    pub ms: u32,
}

pub const COLLAPSE: Collapse = Collapse { ms: 260 };

impl Collapse {
    // Returns the spring a collapsing body's height uses, flow to open and pour to close.
    pub fn height(open: bool) -> Motion {
        Motion::Spring(if open { SPRING_FLOW } else { SPRING_POUR })
    }

    // Returns how the body's opacity moves, closing faster than it opens and instant under reduced motion.
    pub fn opacity(self, open: bool) -> Motion {
        self.opacity_by(open, motion::reduced())
    }

    // Sends the height toward full or zero and returns the opacity target with its motion.
    pub fn go(self, height: &mut Driven, open: bool, full: f32, now: Instant) -> (f32, Motion) {
        height.go(if open { full.max(0.0) } else { 0.0 }, Self::height(open), now);
        (if open { 1.0 } else { 0.0 }, self.opacity(open))
    }

    // Returns the opacity motion for opening or closing, given whether motion is reduced.
    fn opacity_by(self, open: bool, reduced: bool) -> Motion {
        if reduced {
            return Motion::Instant;
        }
        let timed = if open {
            Timed { curve: EASE_STANDARD, ms: self.ms }
        } else {
            Timed { curve: EASE_OUT, ms: (self.ms as f32 * 0.7).round() as u32 }
        };
        Motion::Timed(timed)
    }
}

// ------------ Loops ------------
// The repeating keyframes, as `Scene::repeat` takes them. A two-way keyframe (pulse, activity bar) is one leg that
// turns back; the sheens move by their own width, so they are built for the width they cross.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loop {
    pub property: Property,
    pub from: f32,
    pub to: f32,
    pub timed: Timed,
    pub alternate: bool,
}

pub const PULSE: Loop = Loop {
    property: Property::Opacity,
    from: 1.0,
    to: 0.5,
    timed: Timed { curve: EASE_PULSE, ms: 1000 },
    alternate: true,
};

pub const SPIN: Loop = Loop {
    property: Property::Rotation,
    from: 0.0,
    to: 360.0,
    timed: Timed { curve: LINEAR, ms: 1000 },
    alternate: false,
};

pub const ACTIVITY_BAR: Loop = Loop {
    property: Property::ScaleY,
    from: 0.35,
    to: 1.0,
    timed: Timed { curve: EASE_IN_OUT, ms: 550 },
    alternate: true,
};

// Returns the shimmer loop that sweeps a sheen across a bar of the given width.
pub fn shimmer(bar: f32) -> Loop {
    let timed = Timed { curve: EASE_IN_OUT, ms: 1600 };
    Loop { property: Property::OffsetX, from: -bar, to: bar, timed, alternate: false }
}

// Returns the back-and-forth slosh loop sized to the button's width.
pub fn slosh(button: f32) -> Loop {
    let timed = Timed { curve: EASE_IN_OUT, ms: 1400 };
    Loop { property: Property::OffsetX, from: -1.5 * button, to: 0.0, timed, alternate: true }
}

// Returns the loop that sweeps the shader loading sheen across its track.
pub fn shader_load(track: f32) -> Loop {
    let timed = Timed { curve: EASE_STANDARD, ms: 1400 };
    Loop { property: Property::OffsetX, from: -0.35 * track, to: track, timed, alternate: false }
}

// ------------ Tests ------------
// The CSS tables redrawn by springs and a curve, the presets' damping ratios as the compositor takes them, framer's
// default tweens, the list and collapse timings, and the loops.

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use peebify_ui::spring::spring_at;

    use super::*;

    const OVERSHOOT: [f32; 41] = [
        0.0, 0.0675, 0.2346, 0.4531, 0.6816, 0.8884, 1.0534, 1.1669, 1.2286, 1.2447, 1.2255, 1.183, 1.1289, 1.0732,
        1.0233, 0.9839, 0.9573, 0.9433, 0.9402, 0.9455, 0.9563, 0.9697, 0.9832, 0.9953, 1.0046, 1.0109, 1.0141, 1.0146,
        1.0132, 1.0104, 1.0071, 1.0038, 1.0009, 0.9987, 0.9972, 0.9965, 0.9964, 0.9968, 0.9975, 0.9983, 1.0,
    ];

    fn worst(table: &[f32; 41], at: impl Fn(f32) -> f32) -> f32 {
        table.iter().enumerate().map(|(index, want)| (at(index as f32 / 40.0) - want).abs()).fold(0.0, f32::max)
    }

    fn sprung(spring: Spring, ms: f32) -> impl Fn(f32) -> f32 {
        move |u| spring_at(spring, 0.0, 1.0, 0.0, u * ms / 1000.0).0
    }

    #[test]
    fn the_overshoot_table_is_the_start_and_badge_springs_sampled() {
        let start = worst(&OVERSHOOT, sprung(SPRING_START, 630.0));
        let badge = worst(&OVERSHOOT, sprung(SPRING_BADGE, 560.0));
        assert!(start < 0.004, "start button: {start}");
        assert!(badge < 0.013, "badge pop: {badge}");
        let peak = (0..=400).map(|step| sprung(SPRING_START, 630.0)(step as f32 / 400.0)).fold(0.0, f32::max);
        assert!((peak - 1.2447).abs() < 0.002, "{peak}");
    }

    #[test]
    fn the_eight_presets_have_the_damping_ratios_of_the_sheet() {
        let presets = [
            (SPRING_THUMB, 0.7826),
            (SPRING_FLOW, 0.7442),
            (SPRING_POUR, 1.0),
            (EDGE_LEAD, 0.9953),
            (EDGE_TRAIL, 1.0),
            (SPRING_JELLY, 0.4082),
            (SPRING_DRIP, 0.5643),
            (PANEL_SLIDE, 1.0),
        ];
        for (spring, ratio) in presets {
            assert!((spring.ratio() - ratio).abs() < 0.0005, "{spring:?}: {}", spring.ratio());
        }
        for spring in [SPRING_POUR, EDGE_TRAIL, PANEL_SLIDE] {
            let raw = spring.damping / (2.0 * spring.stiffness.sqrt());
            assert!(raw > 1.0002 && raw < 1.0013, "{spring:?}: {raw}");
        }
    }

    #[test]
    fn framer_defaults_ease_out_for_opacity_and_in_out_for_the_rest() {
        assert_eq!(fade(FADE_MS), Timed { curve: EASE_OUT, ms: 120 });
        assert_eq!(tween(Property::Scale, 200).curve, EASE_OUT);
        assert_eq!(tween(Property::OffsetY, 200).curve, EASE_OUT);
        assert_eq!((TWEEN_DEFAULT.ms, TWEEN_DEFAULT.curve.x2), (300, 0.35));
        let shown = list_in();
        assert_eq!(shown.from, &[(Property::Opacity, 0.0), (Property::OffsetY, 6.0)]);
        assert!(shown.to.iter().all(|(_, _, timed)| *timed == Timed { curve: EASE_OUT_SOFT, ms: 150 }));
        let gone = list_out();
        assert!(gone.from.is_empty());
        assert_eq!(gone.to[1], (Property::Scale, 0.98, Timed { curve: EASE_IN_OUT, ms: 120 }));
        assert_eq!(RAIL_STRETCH_UP.ms + RAIL_STRETCH_DOWN.ms, 420);
        let reduced = motion::reduced();
        assert_eq!(css(150) == Motion::Instant, reduced);
        if !reduced {
            assert_eq!(css(150), Motion::Transition(Timed { curve: EASE_STANDARD, ms: 150 }));
        }
    }

    #[test]
    fn a_collapse_opens_on_flow_and_closes_on_pour_with_a_shorter_fade() {
        assert_eq!(Collapse::height(true), Motion::Spring(SPRING_FLOW));
        assert_eq!(Collapse::height(false), Motion::Spring(SPRING_POUR));
        let open = Motion::Timed(Timed { curve: EASE_STANDARD, ms: 260 });
        assert_eq!(COLLAPSE.opacity_by(true, false), open);
        assert_eq!(COLLAPSE.opacity_by(false, false), Motion::Timed(Timed { curve: EASE_OUT, ms: 182 }));
        assert_eq!(Collapse { ms: 200 }.opacity_by(false, false), Motion::Timed(Timed { curve: EASE_OUT, ms: 140 }));
        assert_eq!(COLLAPSE.opacity_by(true, true), Motion::Instant);
        let now = Instant::now();
        let mut height = Driven::new(0.0);
        let (opacity, _) = COLLAPSE.go(&mut height, true, 120.0, now);
        assert_eq!(opacity, 1.0);
        assert!(height.settled(now + Duration::from_secs(3)) && height.at(now + Duration::from_secs(3)) == 120.0);
        let (opacity, _) = COLLAPSE.go(&mut height, false, 120.0, now + Duration::from_secs(3));
        assert_eq!((opacity, height.at(now + Duration::from_secs(6))), (0.0, 0.0));
    }

    #[test]
    fn the_loops_cross_their_own_width() {
        assert_eq!((PULSE.from, PULSE.to, PULSE.timed.ms * 2, PULSE.alternate), (1.0, 0.5, 2000, true));
        assert_eq!((SPIN.to, SPIN.alternate, ACTIVITY_BAR.timed.ms * 2), (360.0, false, 1100));
        assert_eq!((shimmer(200.0).from, shimmer(200.0).to), (-200.0, 200.0));
        assert_eq!((slosh(100.0).from, slosh(100.0).to, slosh(100.0).alternate), (-150.0, 0.0, true));
        assert_eq!((shader_load(100.0).from, shader_load(100.0).to), (-35.0, 100.0));
    }
}
