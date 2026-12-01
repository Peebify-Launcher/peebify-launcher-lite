// ------------ Springs ------------
// How a value moves: at once, on a timed curve, as a transition that can turn back, or on a spring.
// The analytic spring is matched to the compositor's own, and a driven value is read back each frame.

use std::time::{Duration, Instant};

use crate::motion::{self, Timed};

const TIDY: Duration = Duration::from_millis(50);
const STEP: f64 = 1.0 / 240.0;
const LONGEST: f64 = 10.0;
const GRANULAR: f32 = 5.0;
const FINE: (f64, f64) = (0.005, 0.01);
const COARSE: (f64, f64) = (0.5, 2.0);
const PROBE: f64 = 0.001;
const SAME: f32 = 1e-4;

// ------------ Motion ------------
// The compositor takes a damping ratio of at most one, so the analytic spring clamps the ratio the same way.
// A transition that turns a running one back takes only the share of its time that the way back is.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub stiffness: f32,
    pub damping: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    Instant,
    Timed(Timed),
    Transition(Timed),
    Spring(Spring),
}

impl From<Timed> for Motion {
    // Wraps a timed curve as a motion that runs it.
    fn from(timed: Timed) -> Motion {
        Motion::Timed(timed)
    }
}

impl From<Spring> for Motion {
    // Wraps a spring as a motion that runs it.
    fn from(spring: Spring) -> Motion {
        Motion::Spring(spring)
    }
}

impl Spring {
    // Returns the spring's damping ratio, capped at one as the compositor takes it.
    pub fn ratio(&self) -> f32 {
        (self.damping / (2.0 * self.stiffness.max(f32::MIN_POSITIVE).sqrt())).min(1.0)
    }

    // Returns the spring's period, one over the square root of its stiffness.
    pub fn period(&self) -> f32 {
        1.0 / self.stiffness.max(f32::MIN_POSITIVE).sqrt()
    }
}

// Returns a spring's value and velocity a number of seconds into a move.
pub fn spring_at(spring: Spring, from: f32, to: f32, v0: f32, t: f32) -> (f32, f32) {
    let (x, v) = displaced(spring, f64::from(from - to), f64::from(v0), f64::from(t.max(0.0)));
    (to + x as f32, v as f32)
}

// Solves the spring's motion for its displacement and velocity at a time, critically damped or not.
fn displaced(spring: Spring, x0: f64, v0: f64, t: f64) -> (f64, f64) {
    let omega = f64::from(spring.stiffness.max(f32::MIN_POSITIVE)).sqrt();
    let zeta = f64::from(spring.ratio());
    if 1.0 - zeta < 1e-6 {
        let decay = (-omega * t).exp();
        let lean = v0 + omega * x0;
        return (decay * (x0 + lean * t), decay * (v0 - omega * lean * t));
    }
    let (sink, ring) = (zeta * omega, omega * (1.0 - zeta * zeta).sqrt());
    let (decay, cos, sin) = ((-sink * t).exp(), (ring * t).cos(), (ring * t).sin());
    let x = decay * (x0 * cos + (v0 + sink * x0) / ring * sin);
    let v = decay * (v0 * cos - (sink * v0 + omega * omega * x0) / ring * sin);
    (x, v)
}

// Returns how many seconds a spring move takes to come to rest, at most ten.
fn settles(spring: Spring, from: f32, to: f32, v0: f32) -> f64 {
    let (delta, speed) = if (to - from).abs() < GRANULAR { FINE } else { COARSE };
    let (x0, v0) = (f64::from(from - to), f64::from(v0));
    let mut t = 0.0;
    while t < LONGEST {
        let (x, v) = displaced(spring, x0, v0, t);
        if x.abs() <= delta && v.abs() <= speed {
            return t;
        }
        t += STEP;
    }
    LONGEST
}

// ------------ Legs ------------
// One move of one value, from a start time that may be later than now, reading its end value exactly once done.
// It keeps the value a turned-back transition returns to: where it came from, or the end of the one it turned.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Leg {
    pub start: Instant,
    pub from: f32,
    pub to: f32,
    pub v0: f32,
    pub motion: Motion,
    pub ends: Instant,
    pub back: f32,
}

impl Leg {
    // Makes a leg and works out when it ends from its curve's time or its spring's settling.
    pub(crate) fn new(start: Instant, from: f32, to: f32, v0: f32, motion: Motion) -> Leg {
        let lasts = match motion {
            Motion::Instant => Duration::ZERO,
            Motion::Timed(timed) | Motion::Transition(timed) => Duration::from_millis(u64::from(timed.ms)),
            Motion::Spring(spring) => Duration::from_secs_f64(settles(spring, from, to, v0)),
        };
        Leg { start, from, to, v0, motion, ends: start + lasts, back: from }
    }

    // Returns the leg's value at a moment, exactly its end value once it is over.
    pub(crate) fn value(&self, now: Instant) -> f32 {
        if now >= self.ends {
            return self.to;
        }
        let into = now.saturating_duration_since(self.start).as_secs_f32();
        match self.motion {
            Motion::Instant => self.to,
            Motion::Timed(timed) | Motion::Transition(timed) => {
                let whole = timed.ms.max(1) as f32 / 1000.0;
                self.from + (self.to - self.from) * timed.curve.y(into / whole)
            }
            Motion::Spring(spring) => spring_at(spring, self.from, self.to, self.v0, into).0,
        }
    }

    // Returns how fast the leg's value is changing at a moment, zero outside its run.
    pub(crate) fn velocity(&self, now: Instant) -> f32 {
        if now >= self.ends || now < self.start {
            return 0.0;
        }
        match self.motion {
            Motion::Instant => 0.0,
            Motion::Timed(_) | Motion::Transition(_) => {
                let later = now + Duration::from_secs_f64(PROBE);
                ((f64::from(self.value(later)) - f64::from(self.value(now))) / PROBE) as f32
            }
            Motion::Spring(spring) => {
                let into = now.saturating_duration_since(self.start).as_secs_f32();
                spring_at(spring, self.from, self.to, self.v0, into).1
            }
        }
    }

    // Tells whether the leg has reached its end.
    pub(crate) fn done(&self, now: Instant) -> bool {
        now >= self.ends
    }

    // Returns how long until the leg can be tidied away, a little after it ends.
    pub(crate) fn tidy(&self, now: Instant) -> Duration {
        self.ends.saturating_duration_since(now) + TIDY
    }
}

// ------------ Driven Values ------------
// A value with its running leg and any that start later; a new leg carries the velocity into a spring.
// Only the newest begun leg and those after it are handed on, so a leg cut off part-way never keeps moving.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Driven {
    pub(crate) rest: f32,
    pub(crate) legs: Vec<Leg>,
}

impl Driven {
    // Makes a value resting where it is with no legs.
    pub fn new(value: f32) -> Driven {
        Driven { rest: value, legs: Vec::new() }
    }

    // Moves the value to a target from now, at once under reduced motion.
    pub fn go(&mut self, to: f32, motion: Motion, now: Instant) {
        let motion = if motion::reduced() { Motion::Instant } else { motion };
        self.go_at(to, motion, now);
    }

    // Returns the value at a moment.
    pub fn at(&self, now: Instant) -> f32 {
        self.sample(now).0
    }

    // Tells whether the value's last leg has finished.
    pub fn settled(&self, now: Instant) -> bool {
        self.legs.last().is_none_or(|leg| leg.done(now))
    }

    // Starts a leg toward a target at a start time, carrying the current velocity into a spring.
    pub(crate) fn go_at(&mut self, to: f32, motion: Motion, start: Instant) {
        let (from, velocity) = self.sample(start);
        let (motion, back) = self.turned(motion, from, to, start);
        let before = self.legs.iter().rev().find(|leg| leg.start < start && leg.ends >= start).copied();
        self.legs = before.into_iter().collect();
        self.rest = to;
        if self.legs.is_empty() && motion == Motion::Instant {
            return;
        }
        let v0 = if matches!(motion, Motion::Spring(_)) { velocity } else { 0.0 };
        self.legs.push(Leg { back, ..Leg::new(start, from, to, v0, motion) });
    }

    // Turns a transition into a timed leg, shortened when it sends a running one back where it came from.
    fn turned(&self, motion: Motion, from: f32, to: f32, start: Instant) -> (Motion, f32) {
        let Motion::Transition(timed) = motion else {
            return (motion, from);
        };
        let running = self.legs.iter().rev().find(|leg| leg.start <= start && !leg.done(start));
        match running {
            Some(leg) if (leg.back - to).abs() <= SAME && (leg.to - to).abs() > SAME => {
                let ms = motion::shortened(timed.ms, leg.to, to, from);
                (Motion::Timed(Timed { ms, ..timed }), leg.to)
            }
            _ => (Motion::Timed(timed), from),
        }
    }

    // Returns the newest begun leg and the later ones that have not yet finished.
    pub(crate) fn live(&self, now: Instant) -> Vec<Leg> {
        let begun = self.legs.iter().rposition(|leg| leg.start <= now).unwrap_or(0);
        self.legs[begun..].iter().filter(|leg| !leg.done(now)).copied().collect()
    }

    // Returns the value and its velocity at a moment, from the leg running then.
    pub(crate) fn sample(&self, now: Instant) -> (f32, f32) {
        match self.legs.iter().rev().find(|leg| leg.start <= now) {
            Some(leg) => (leg.value(now), leg.velocity(now)),
            None => (self.legs.first().map_or(self.rest, |leg| leg.from), 0.0),
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::Curve;

    use super::*;

    // ------------ Springs Tests ------------
    // The eight springs the web UI uses, the analytic spring against its own equation, retargeting with the velocity
    // carried, settling, legs that start later, the timed legs the clock runs, and CSS transitions turned back.

    const EASE: Curve = Curve { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 };
    const PRESETS: [(&str, Spring, f32); 8] = [
        ("thumb", Spring { stiffness: 500.0, damping: 35.0 }, 0.7826),
        ("flow", Spring { stiffness: 260.0, damping: 24.0 }, 0.7442),
        ("pour", Spring { stiffness: 240.0, damping: 31.0 }, 1.0),
        ("edge lead", Spring { stiffness: 820.0, damping: 57.0 }, 0.9953),
        ("edge trail", Spring { stiffness: 440.0, damping: 42.0 }, 1.0),
        ("jelly", Spring { stiffness: 600.0, damping: 20.0 }, 0.4082),
        ("drip", Spring { stiffness: 380.0, damping: 22.0 }, 0.5643),
        ("panel slide", Spring { stiffness: 420.0, damping: 41.0 }, 1.0),
    ];

    fn ms(count: u64) -> Duration {
        Duration::from_millis(count)
    }

    #[test]
    fn the_eight_presets_clamp_their_ratio_as_the_compositor_does() {
        for (name, spring, ratio) in PRESETS {
            assert!((spring.ratio() - ratio).abs() < 0.0005, "{name}: {}", spring.ratio());
            assert!((spring.period() - 1.0 / spring.stiffness.sqrt()).abs() < 1e-7, "{name}");
            let raw = spring.damping / (2.0 * spring.stiffness.sqrt());
            assert_eq!(spring.ratio() == 1.0, raw >= 1.0, "{name}: {raw}");
        }
        let raw = |spring: Spring| spring.damping / (2.0 * spring.stiffness.sqrt());
        let over = [PRESETS[2].1, PRESETS[4].1, PRESETS[7].1].map(raw);
        assert!(over.iter().all(|raw| *raw > 1.0002 && *raw < 1.0013), "{over:?}");
    }

    #[test]
    fn each_preset_starts_where_it_is_follows_its_equation_and_comes_to_rest() {
        for (name, spring, _) in PRESETS {
            assert_eq!(spring_at(spring, 0.0, 100.0, 40.0, 0.0), (0.0, 40.0), "{name}");
            let omega = f64::from(spring.stiffness).sqrt();
            let push = 2.0 * f64::from(spring.ratio()) * omega;
            for step in 1..40 {
                let t = step as f32 * 0.02;
                let (x, v) = displaced(spring, -100.0, 40.0, f64::from(t));
                let h = 1e-4;
                let (ahead, _) = displaced(spring, -100.0, 40.0, f64::from(t) + h);
                let (behind, _) = displaced(spring, -100.0, 40.0, f64::from(t) - h);
                assert!(((ahead - behind) / (2.0 * h) - v).abs() < 1e-3 * (1.0 + v.abs()), "{name} at {t}");
                let accel = (ahead - 2.0 * x + behind) / (h * h);
                let rule = -omega * omega * x - push * v;
                assert!((accel - rule).abs() < 0.02 * (1.0 + rule.abs()), "{name} at {t}: {accel} {rule}");
            }
            let rested = settles(spring, 0.0, 100.0, 0.0);
            assert!(rested > 0.1 && rested < 1.5, "{name}: {rested}");
            let (end, speed) = spring_at(spring, 0.0, 100.0, 0.0, rested as f32);
            assert!((end - 100.0).abs() <= 0.5 && speed.abs() <= 2.0, "{name}: {end} {speed}");
            let overshoots = (1..300).any(|step| spring_at(spring, 0.0, 100.0, 0.0, step as f32 / 200.0).0 > 100.01);
            assert_eq!(overshoots, spring.ratio() < 0.99, "{name}");
        }
    }

    #[test]
    fn a_retarget_starts_from_where_the_value_is_and_carries_its_velocity() {
        let flow = PRESETS[1].1;
        let start = Instant::now();
        let mut pill = Driven::new(0.0);
        pill.go_at(100.0, Motion::Spring(flow), start);
        let caught = start + ms(90);
        let (there, moving) = pill.sample(caught);
        let (model, speed) = spring_at(flow, 0.0, 100.0, 0.0, 0.09);
        assert!((model - there).abs() < 1e-3 && (speed - moving).abs() < 1e-2, "{there} {moving}");
        assert!(moving > 100.0, "{moving}");
        pill.go_at(40.0, Motion::Spring(flow), caught);
        assert_eq!(pill.legs.len(), 2);
        let leg = pill.legs[1];
        assert_eq!((leg.from, leg.to, leg.v0, leg.start), (there, 40.0, moving, caught));
        assert!((pill.at(caught) - there).abs() < 1e-4);
        assert!((pill.sample(caught).1 - moving).abs() < 1e-3 * moving);
        assert!(!pill.settled(caught + ms(100)));
        assert!(pill.settled(leg.ends) && pill.at(leg.ends) == 40.0 && pill.rest == 40.0);
        pill.go_at(10.0, Motion::Timed(Timed { curve: EASE, ms: 200 }), leg.ends);
        assert_eq!(pill.legs.last().map(|leg| leg.v0), Some(0.0));
        pill.go_at(5.0, Motion::Instant, leg.ends + ms(500));
        assert!(pill.legs.is_empty() && pill.at(start) == 5.0 && pill.settled(start));
    }

    #[test]
    fn a_later_leg_waits_for_its_start_and_takes_over_from_the_one_before() {
        let start = Instant::now();
        let bud = Curve { x1: 0.2, y1: 0.7, x2: 0.2, y2: 1.0 };
        let mut stretch = Driven::new(1.0);
        stretch.go_at(1.9, Motion::Timed(Timed { curve: bud, ms: 147 }), start);
        stretch.go_at(1.0, Motion::Timed(Timed { curve: bud, ms: 273 }), start + ms(147));
        assert_eq!(stretch.legs.len(), 2);
        assert_eq!(stretch.rest, 1.0);
        assert!(stretch.at(start + ms(70)) > 1.5 && stretch.at(start + ms(70)) < 1.9);
        assert!((stretch.at(start + ms(147)) - 1.9).abs() < 1e-5);
        assert!(stretch.at(start + ms(300)) < 1.9 && !stretch.settled(start + ms(300)));
        assert_eq!(stretch.at(start + ms(420)), 1.0);
        assert!(stretch.settled(start + ms(420)));
        assert_eq!(stretch.live(start + ms(70)), stretch.legs);
        assert_eq!(stretch.live(start + ms(200)), stretch.legs[1..]);
        let mut early = Driven::new(3.0);
        early.go_at(8.0, Motion::Timed(Timed { curve: bud, ms: 100 }), start + ms(50));
        assert_eq!((early.at(start), early.at(start + ms(150))), (3.0, 8.0));
        early.go_at(4.0, Motion::Instant, start + ms(20));
        assert!(early.legs.is_empty() && early.at(start) == 4.0);
    }

    #[test]
    fn a_timed_leg_follows_its_curve_and_turns_back_from_where_it_is() {
        let timed = Timed { curve: EASE, ms: 160 };
        let start = Instant::now();
        let fading_in = Leg::new(start, 0.0, 1.0, 0.0, Motion::Timed(timed));
        assert_eq!((fading_in.value(start), fading_in.value(start - ms(5))), (0.0, 0.0));
        assert!((fading_in.value(start + ms(80)) - 0.8024).abs() < 0.0005);
        assert_eq!(fading_in.value(start + ms(160)), 1.0);
        assert!(fading_in.velocity(start + ms(80)) > 0.0 && fading_in.velocity(start + ms(170)) == 0.0);
        let mut fade = Driven { rest: 1.0, legs: vec![fading_in] };
        let caught = start + ms(80);
        fade.go_at(0.0, Motion::Timed(timed), caught);
        let back = *fade.legs.last().unwrap();
        assert!((back.from - 0.8024).abs() < 0.0005 && back.start == caught);
        assert!(back.value(caught + ms(40)) < back.from && back.value(caught + ms(160)) == 0.0);
        let at_once = Leg::new(start, 0.2, 0.9, 0.0, Motion::Timed(Timed { curve: EASE, ms: 0 }));
        assert_eq!(at_once.value(start), 0.9);
    }

    #[test]
    fn a_transition_turned_back_runs_for_the_share_of_its_time_the_way_back_is_and_hands_on_only_itself() {
        let standard = Curve { x1: 0.4, y1: 0.0, x2: 0.2, y2: 1.0 };
        let css = Motion::Transition(Timed { curve: standard, ms: 150 });
        let start = Instant::now();
        let mut row = Driven::new(0.0);
        row.go_at(1.0, css, start);
        assert_eq!((row.legs[0].ends - start, row.legs[0].back), (ms(150), 0.0));
        assert!(matches!(row.legs[0].motion, Motion::Timed(_)));
        let left = start + ms(30);
        let lit = row.at(left);
        assert!((lit - standard.y(0.2)).abs() < 1e-5 && lit > 0.1 && lit < 0.2, "{lit}");
        row.go_at(0.0, css, left);
        let out = *row.legs.last().unwrap();
        assert_eq!((out.from, out.to, out.start, out.back), (lit, 0.0, left, 1.0));
        assert_eq!(out.ends - left, ms((150.0 * lit).round() as u64));
        assert_eq!((row.legs.len(), row.live(left)), (2, vec![out]));
        let caught = left + ms(10);
        let dim = row.at(caught);
        row.go_at(1.0, css, caught);
        let again = *row.legs.last().unwrap();
        assert_eq!((again.from, again.back), (dim, 0.0));
        assert_eq!(again.ends - caught, ms((150.0 * (1.0 - dim)).round() as u64));
        let elsewhere = caught + ms(5);
        row.go_at(0.5, css, elsewhere);
        assert_eq!(row.legs.last().unwrap().ends - elsewhere, ms(150));
        let rested = elsewhere + ms(400);
        row.go_at(0.0, css, rested);
        assert_eq!(row.legs.last().unwrap().ends - rested, ms(150));
        let framer = rested + ms(20);
        row.go_at(0.5, Motion::Timed(Timed { curve: standard, ms: 150 }), framer);
        assert_eq!(row.legs.last().unwrap().ends - framer, ms(150));
    }

    #[test]
    fn a_legs_objects_are_kept_until_fifty_ms_after_its_end() {
        let start = Instant::now();
        let leg = Leg::new(start, 0.0, 1.0, 0.0, Motion::Timed(Timed { curve: EASE, ms: 160 }));
        assert_eq!(leg.tidy(start), ms(210));
        assert_eq!(leg.tidy(start + ms(100)), ms(110));
        assert_eq!(leg.tidy(start + Duration::from_secs(5)), ms(50));
        let sprung = Leg::new(start, 0.0, 100.0, 0.0, Motion::Spring(PRESETS[0].1));
        assert!(sprung.tidy(start) > ms(250) && sprung.done(sprung.ends) && !sprung.done(start));
        assert_eq!(Motion::from(PRESETS[0].1), Motion::Spring(PRESETS[0].1));
        assert_eq!(Motion::from(Timed { curve: EASE, ms: 9 }), Motion::Timed(Timed { curve: EASE, ms: 9 }));
    }
}
