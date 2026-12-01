// ------------ Motion ------------
// Timed changes: the curve model, the reduced-motion setting and what it keeps moving, the spring clock, and one leg
// of a value driven on the compositor.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Foundation::{IReference, PropertyValue, TimeSpan};
use windows::UI::Composition::{AnimationDelayBehavior, CompositionPropertySet, Compositor, ExpressionAnimation};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};
use windows::core::{Interface, Result, BOOL, HSTRING};

use crate::Curve;
use crate::scene::Property;
use crate::spring::{Leg, Motion};

// ------------ The Curve Model ------------
// What the kit knows about a timed change without asking the compositor: the curve, and the time a change takes
// when it turns back part-way.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timed {
    pub curve: Curve,
    pub ms: u32,
}

impl Curve {
    // Returns how far along the curve is at a given share of its time, clamped to the range from 0 to 1.
    pub fn y(&self, u: f32) -> f32 {
        if u.is_nan() || u <= 0.0 {
            return 0.0;
        }
        if u >= 1.0 {
            return 1.0;
        }
        let (mut low, mut high) = (0.0f64, 1.0f64);
        for _ in 0..40 {
            let middle = 0.5 * (low + high);
            if axis(self.x1, self.x2, middle) < f64::from(u) {
                low = middle;
            } else {
                high = middle;
            }
        }
        axis(self.y1, self.y2, 0.5 * (low + high)) as f32
    }
}

// Returns one coordinate of the cubic Bezier at a curve parameter.
fn axis(first: f32, second: f32, at: f64) -> f64 {
    let rest = 1.0 - at;
    3.0 * rest * rest * at * f64::from(first) + 3.0 * rest * at * at * f64::from(second) + at * at * at
}

// Returns the share of the full time a change still needs when it turns back part-way.
pub fn shortened(full_ms: u32, from: f32, to: f32, now_at: f32) -> u32 {
    let whole = to - from;
    if whole == 0.0 {
        return 0;
    }
    let left = ((to - now_at) / whole).clamp(0.0, 1.0);
    (full_ms as f32 * left).round() as u32
}

// ------------ Reduced Motion ------------
// Whether Windows asks for less motion, read each time so a changed setting counts from the next motion on.
// Under it only timed fades of opacity, glass and blur run, and transforms, sizes, clips and springs land.

// Tells whether Windows asks for reduced motion, read fresh on every call.
pub fn reduced() -> bool {
    reduced_by(animations_on)
}

// Returns the motion to use under reduced motion, keeping only timed fades of opacity, glass and blur.
pub(crate) fn calmed(property: Property, motion: Motion, reduced: bool) -> Motion {
    let kept = matches!(
        (motion, property),
        (Motion::Timed(_) | Motion::Transition(_), Property::Opacity | Property::Glass | Property::Blur)
            | (Motion::Instant, _)
    );
    if reduced && !kept {
        Motion::Instant
    } else {
        motion
    }
}

// Tells whether the setting read says animations are off, treating a failed read as motion allowed.
fn reduced_by(read: impl FnOnce() -> Option<bool>) -> bool {
    read() == Some(false)
}

// Reads whether Windows has client area animations on, or nothing when the read fails.
fn animations_on() -> Option<bool> {
    let mut on = BOOL(1);
    let into = &mut on as *mut BOOL as *mut c_void;
    let read = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(into), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    read.ok().map(|()| on.as_bool())
}

// ------------ The Spring Clock ------------
// A compositor spring run as a plain exponential, turned back into time, then Newton steps that invert the curve.
// It may wait out a delay first, and everything that changes together shares one clock.

const LEAD: Duration = Duration::from_millis(8);
const SPAN: f32 = 4.0;
const SPRING: &str = "s";
const PROGRESS: &str = "u";
const NEWTON: [&str; 4] = ["t1", "t2", "t3", "t4"];
const EASED: &str = "e";
const STEP: Timed = Timed { curve: Curve { x1: 0.0, y1: 0.0, x2: 1.0, y2: 1.0 }, ms: 1 };

struct Program {
    period: f32,
    start: f32,
    velocity: f32,
    steps: Vec<(&'static str, String)>,
}

// Formats a number for a compositor expression, in brackets so a negative stays one term.
fn number(value: f32) -> String {
    format!("({value:.6})")
}

// Returns the expression that moves a value from one end to the other along the clock's eased progress.
fn between(from: f32, to: f32) -> String {
    format!("{} + {} * c.{EASED}", number(from), number(to - from))
}

// Works out the spring and expression steps that make a compositor clock follow a timed curve.
fn program(timed: Timed, into: Duration, delay: Duration) -> Program {
    let (whole, wait) = (timed.ms.max(1) as f32 / 1000.0, delay.as_secs_f32());
    let rate = SPAN / (wait + whole);
    let left = (-rate * (into + LEAD).as_secs_f32()).exp();
    let Curve { x1, y1, x2, y2 } = timed.curve;
    let (a, b, c) = (number(3.0 * x1), number(3.0 * x2 - 6.0 * x1), number(1.0 - 3.0 * x2 + 3.0 * x1));
    let u = format!("c.{PROGRESS}");
    let time = format!("(-Ln(Max(1 - c.{SPRING}, 0.0000001))) / {}", number(rate));
    let mut steps = vec![(PROGRESS, format!("Clamp(({time} - {}) / {}, 0, 1)", number(wait), number(whole)))];
    let mut p = u.clone();
    for name in NEWTON {
        steps.push((
            name,
            format!(
                "Clamp({p} - ((({c} * {p} + {b}) * {p} + {a}) * {p} - {u}) / \
                 Max((3 * {c} * {p} + 2 * {b}) * {p} + {a}, 0.05), 0, 1)"
            ),
        ));
        p = format!("c.{name}");
    }
    let (y1, y2) = (number(y1), number(y2));
    steps.push((
        EASED,
        format!("3 * (1 - {p}) * (1 - {p}) * {p} * {y1} + 3 * (1 - {p}) * {p} * {p} * {y2} + {p} * {p} * {p}"),
    ));
    Program { period: 1.0 / rate, start: 1.0 - left, velocity: rate * left, steps }
}

pub(crate) struct Clock {
    compositor: Compositor,
    values: CompositionPropertySet,
}

impl Clock {
    // Starts a clock on the compositor for a timed change, already into it or after a delay.
    pub(crate) fn start(compositor: &Compositor, timed: Timed, into: Duration, delay: Duration) -> Result<Clock> {
        let program = program(timed, into, delay);
        let clock = Clock { compositor: compositor.clone(), values: compositor.CreatePropertySet()? };
        let spring = compositor.CreateSpringScalarAnimation()?;
        spring.SetDampingRatio(1.0)?;
        spring.SetPeriod(span(program.period))?;
        spring.SetInitialValue(&single(program.start)?)?;
        spring.SetInitialVelocity(program.velocity)?;
        spring.SetFinalValue(&single(1.0)?)?;
        clock.values.InsertScalar(&HSTRING::from(SPRING), program.start)?;
        clock.values.StartAnimation(&HSTRING::from(SPRING), &spring)?;
        for (name, text) in &program.steps {
            clock.values.InsertScalar(&HSTRING::from(*name), 0.0)?;
            clock.values.StartAnimation(&HSTRING::from(*name), &clock.expression(text)?)?;
        }
        Ok(clock)
    }

    // Runs a named scalar of a property set from one value to another on this clock.
    pub(crate) fn scalar(&self, set: &CompositionPropertySet, name: &str, from: f32, to: f32) -> Result<()> {
        set.InsertScalar(&HSTRING::from(name), from)?;
        set.StartAnimation(&HSTRING::from(name), &self.expression(&between(from, to))?)
    }

    // Makes a compositor expression that reads this clock's values.
    fn expression(&self, text: &str) -> Result<ExpressionAnimation> {
        let made = self.compositor.CreateExpressionAnimationWithExpression(&HSTRING::from(text))?;
        made.SetReferenceParameter(&HSTRING::from("c"), &self.values)?;
        Ok(made)
    }
}

impl Drop for Clock {
    // Stops every animation the clock runs.
    fn drop(&mut self) {
        for name in [EASED].into_iter().chain(NEWTON).chain([PROGRESS, SPRING]) {
            let _ = self.values.StopAnimation(&HSTRING::from(name));
        }
    }
}

// Wraps a number as the reference value the compositor's spring takes.
fn single(value: f32) -> Result<IReference<f32>> {
    PropertyValue::CreateSingle(value)?.cast()
}

// Turns seconds into the compositor's time span.
fn span(seconds: f32) -> TimeSpan {
    TimeSpan { Duration: (f64::from(seconds) * 1e7).round() as i64 }
}

// ------------ Driving A Value ------------
// An ended leg is its end value, a timed leg runs on its own clock and a spring leg on the compositor's spring.
// A spring leg starts from the leg's value and velocity and holds still through its delay.

// Runs one leg of a value on the compositor and returns the clock a timed leg needs kept alive.
pub(crate) fn drive(
    compositor: &Compositor,
    set: &CompositionPropertySet,
    name: &str,
    leg: &Leg,
    now: Instant,
) -> Result<Option<Clock>> {
    let named = HSTRING::from(name);
    if leg.done(now) {
        let _ = set.StopAnimation(&named);
        set.InsertScalar(&named, leg.to)?;
        return Ok(None);
    }
    let (into, delay) = (now.saturating_duration_since(leg.start), leg.start.saturating_duration_since(now));
    let timed = match leg.motion {
        Motion::Spring(spring) => {
            let (from, velocity) = match delay.is_zero() {
                true => (leg.value(now), leg.velocity(now)),
                false => (leg.from, leg.v0),
            };
            let natural = compositor.CreateSpringScalarAnimation()?;
            natural.SetDampingRatio(spring.ratio())?;
            natural.SetPeriod(span(spring.period()))?;
            natural.SetInitialValue(&single(from)?)?;
            natural.SetInitialVelocity(velocity)?;
            natural.SetFinalValue(&single(leg.to)?)?;
            if !delay.is_zero() {
                natural.SetDelayTime(span(delay.as_secs_f32()))?;
                natural.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
            }
            set.InsertScalar(&named, from)?;
            set.StartAnimation(&named, &natural)?;
            return Ok(None);
        }
        Motion::Timed(timed) | Motion::Transition(timed) => timed,
        Motion::Instant => STEP,
    };
    let clock = Clock::start(compositor, timed, into, delay)?;
    clock.scalar(set, name, leg.from, leg.to)?;
    Ok(Some(clock))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashMap;

    use crate::thread::seat;
    use crate::{surface, Px};

    use super::*;

    // ------------ Motion Tests ------------
    // The clock's own expressions are worked out on the CPU and set against the curve, with and without a delay, then
    // the model's rules, and one real compositor that must take every expression and leg the kit hands it.

    const EASE: Curve = Curve { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 };
    const EASE_IN_OUT: Curve = Curve { x1: 0.42, y1: 0.0, x2: 0.58, y2: 1.0 };

    struct Reader<'a> {
        text: &'a [u8],
        at: usize,
        known: &'a HashMap<String, f32>,
    }

    impl Reader<'_> {
        fn eat(&mut self, byte: u8) -> bool {
            while self.text.get(self.at) == Some(&b' ') {
                self.at += 1;
            }
            let found = self.text.get(self.at) == Some(&byte);
            if found {
                self.at += 1;
            }
            found
        }

        fn sum(&mut self) -> f32 {
            let mut value = self.product();
            loop {
                if self.eat(b'+') {
                    value += self.product();
                } else if self.eat(b'-') {
                    value -= self.product();
                } else {
                    return value;
                }
            }
        }

        fn product(&mut self) -> f32 {
            let mut value = self.part();
            loop {
                if self.eat(b'*') {
                    value *= self.part();
                } else if self.eat(b'/') {
                    value /= self.part();
                } else {
                    return value;
                }
            }
        }

        fn part(&mut self) -> f32 {
            if self.eat(b'-') {
                return -self.part();
            }
            if self.eat(b'(') {
                let value = self.sum();
                assert!(self.eat(b')'));
                return value;
            }
            let from = self.at;
            while self.text.get(self.at).is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'.') {
                self.at += 1;
            }
            let word = std::str::from_utf8(&self.text[from..self.at]).unwrap();
            if !self.eat(b'(') {
                return word.parse().unwrap_or_else(|_| self.known[word]);
            }
            let mut given = vec![self.sum()];
            while self.eat(b',') {
                given.push(self.sum());
            }
            assert!(self.eat(b')'));
            match (word, given.as_slice()) {
                ("Clamp", [value, low, high]) => value.clamp(*low, *high),
                ("Max", [one, other]) => one.max(*other),
                ("Ln", [value]) => value.ln(),
                _ => panic!("the test cannot work out {word}"),
            }
        }
    }

    fn worked_out(text: &str, known: &HashMap<String, f32>) -> f32 {
        let mut reader = Reader { text: text.as_bytes(), at: 0, known };
        let value = reader.sum();
        assert!(!reader.eat(b'?'));
        assert_eq!(reader.at, text.len(), "{text}");
        value
    }

    fn drawn(program: &Program, from: f32, to: f32, clock_ms: f32) -> f32 {
        let spring = 1.0 - (1.0 - program.start) * (-(clock_ms / 1000.0) / program.period).exp();
        let mut known = HashMap::from([(format!("c.{SPRING}"), spring)]);
        for (name, text) in &program.steps {
            let value = worked_out(text, &known);
            known.insert(format!("c.{name}"), value);
        }
        worked_out(&between(from, to), &known)
    }

    fn eased(timed: Timed, from: f32, to: f32, ms: f32) -> f32 {
        from + (to - from) * timed.curve.y(ms / timed.ms.max(1) as f32)
    }

    fn apart(timed: Timed, from: f32, to: f32) -> (f32, f32) {
        let program = program(timed, Duration::ZERO, Duration::ZERO);
        let lead = LEAD.as_secs_f32() * 1000.0;
        let (mut squares, mut worst) = (0.0f32, 0.0f32);
        for ms in 0..=timed.ms {
            let model = eased(timed, from, to, ms as f32 + lead);
            let gap = (drawn(&program, from, to, ms as f32) - model).abs() / (to - from).abs();
            squares += gap * gap;
            worst = worst.max(gap);
        }
        ((squares / (timed.ms + 1) as f32).sqrt(), worst)
    }

    #[test]
    fn the_spring_clock_follows_css_ease_within_two_percent() {
        let timed = Timed { curve: EASE, ms: 160 };
        assert!((EASE.y(0.5) - 0.8024).abs() < 0.0005);
        assert!((EASE.y(0.25) - 0.4085).abs() < 0.0005);
        assert_eq!((EASE.y(0.0), EASE.y(1.0), EASE.y(-1.0), EASE.y(7.0)), (0.0, 1.0, 0.0, 1.0));
        let (rms, worst) = apart(timed, 0.0, 1.0);
        assert!(rms < 0.02 && worst < 0.02, "rms {rms}, worst {worst}");
        let (rms, worst) = apart(timed, 6.0, 0.0);
        assert!(rms < 0.02 && worst < 0.02, "rms {rms}, worst {worst}");
        let program = program(timed, Duration::ZERO, Duration::ZERO);
        assert!((program.period - 0.04).abs() < 1e-6);
        assert!((program.start - (1.0 - (-0.2f32).exp())).abs() < 1e-6);
        assert!((program.velocity - 25.0 * (-0.2f32).exp()).abs() < 1e-4);
        assert_eq!(drawn(&program, 0.0, 1.0, 160.0), 1.0);
    }

    #[test]
    fn the_spring_clock_follows_ease_in_out_within_two_percent() {
        let timed = Timed { curve: EASE_IN_OUT, ms: 800 };
        assert!((EASE_IN_OUT.y(0.5) - 0.5).abs() < 0.0005);
        assert!((EASE_IN_OUT.y(0.25) - 0.1292).abs() < 0.0005);
        let (rms, worst) = apart(timed, 1.0, 0.3);
        assert!(rms < 0.02 && worst < 0.02, "rms {rms}, worst {worst}");
        let (rms, worst) = apart(timed, 0.3, 1.0);
        assert!(rms < 0.02 && worst < 0.02, "rms {rms}, worst {worst}");
        let late = program(timed, Duration::from_millis(100), Duration::ZERO);
        let model = eased(timed, 1.0, 0.3, 100.0 + LEAD.as_secs_f32() * 1000.0);
        assert!((drawn(&late, 1.0, 0.3, 0.0) - model).abs() < 0.002);
    }

    #[test]
    fn a_reversed_change_takes_the_share_of_the_time_that_is_left() {
        assert_eq!(shortened(160, 0.0, 1.0, 0.0), 160);
        assert_eq!(shortened(160, 0.0, 1.0, 0.25), 120);
        assert_eq!(shortened(160, 0.0, 1.0, 0.4), 96);
        assert_eq!(shortened(160, 0.0, 1.0, 1.0), 0);
        assert_eq!(shortened(160, 1.0, 0.0, 0.25), 40);
        assert_eq!(shortened(160, 6.0, 0.0, 4.5), 120);
        assert_eq!(shortened(160, 0.0, 1.0, -0.5), 160);
        assert_eq!(shortened(160, 0.0, 1.0, 1.5), 0);
        assert_eq!(shortened(160, 1.0, 1.0, 1.0), 0);
        let timed = Timed { curve: EASE, ms: 160 };
        let ms = shortened(160, 0.0, 1.0, eased(timed, 1.0, 0.0, 60.0));
        assert!(ms > 0 && ms < 160);
        assert_eq!(eased(Timed { curve: EASE, ms }, 0.0, 1.0, ms as f32), 1.0);
    }

    #[test]
    fn reduced_motion_is_read_when_a_motion_starts() {
        let reads = Cell::new(0);
        let setting = Cell::new(Some(true));
        let read = || {
            reads.set(reads.get() + 1);
            setting.get()
        };
        assert!(!reduced_by(read));
        setting.set(Some(false));
        assert!(reduced_by(read));
        setting.set(None);
        assert!(!reduced_by(read));
        assert_eq!(reads.get(), 3);
        assert_eq!(reduced(), animations_on() == Some(false));
    }

    #[test]
    fn under_reduced_motion_only_timed_fades_of_opacity_glass_and_blur_still_run() {
        let timed = Motion::Timed(Timed { curve: EASE, ms: 160 });
        let spring = Motion::Spring(crate::spring::Spring { stiffness: 500.0, damping: 35.0 });
        for property in [Property::Opacity, Property::Glass, Property::Blur] {
            assert_eq!(calmed(property, timed, true), timed);
            assert_eq!(calmed(property, spring, true), Motion::Instant);
        }
        let moved = [
            Property::OffsetX,
            Property::OffsetY,
            Property::Scale,
            Property::ScaleX,
            Property::ScaleY,
            Property::Rotation,
            Property::EdgeLeft,
            Property::EdgeRight,
            Property::ClipProgress,
            Property::ClipRadius,
        ];
        for property in moved {
            assert_eq!(calmed(property, timed, true), Motion::Instant);
            assert_eq!((calmed(property, timed, false), calmed(property, spring, false)), (timed, spring));
        }
        assert_eq!(calmed(Property::Scale, Motion::Instant, true), Motion::Instant);
    }

    #[test]
    fn a_delayed_clock_holds_its_start_through_the_delay_then_follows_the_curve() {
        let timed = Timed { curve: EASE_IN_OUT, ms: 273 };
        let program = program(timed, Duration::ZERO, Duration::from_millis(147));
        let lead = LEAD.as_secs_f32() * 1000.0;
        assert!((program.period - 0.42 / SPAN).abs() < 1e-6);
        for ms in [0.0, 60.0, 130.0] {
            assert!((drawn(&program, 1.9, 1.0, ms) - 1.9).abs() < 1e-4, "at {ms}");
        }
        for ms in [160.0, 220.0, 300.0, 400.0] {
            let model = eased(timed, 1.9, 1.0, ms + lead - 147.0);
            assert!((drawn(&program, 1.9, 1.0, ms) - model).abs() < 0.02, "at {ms}");
        }
        assert!((drawn(&program, 1.9, 1.0, 420.0) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn a_real_compositor_takes_the_clock_and_every_leg_it_drives() {
        let running = seat::started();
        seat::ask(&running, |ui| {
            let title = format!("peebify-ui-test-{}-motion", std::process::id());
            let window = surface::open_overlay(ui, &title, Px { x: 0, y: 0, w: 64, h: 64 }, |_, _, _| {}).unwrap();
            let compositor = surface::compositor(ui).unwrap();
            let set = compositor.CreatePropertySet().unwrap();
            let visual = surface::root(ui, window).unwrap();
            let now = Instant::now();
            let later = now + Duration::from_millis(147);
            for timed in [Timed { curve: EASE, ms: 160 }, Timed { curve: EASE_IN_OUT, ms: 800 }] {
                let (into, delay) = (Duration::from_millis(3), Duration::from_millis(40));
                let clock = Clock::start(&compositor, timed, into, delay).unwrap();
                clock.scalar(&set, "Opacity", 0.0, 1.0).unwrap();
                let broken = clock.expression("Clamp((c.u, 0, 1").unwrap();
                assert!(visual.StartAnimation(&HSTRING::from("Opacity"), &broken).is_err());
                let unknown = clock.expression("c.u + c.nothing").unwrap();
                assert!(visual.StartAnimation(&HSTRING::from("Opacity"), &unknown).is_err());
            }
            let thumb = Motion::Spring(crate::spring::Spring { stiffness: 500.0, damping: 35.0 });
            let stretch = Motion::Timed(Timed { curve: EASE, ms: 147 });
            let legs = [
                (Leg::new(now, 0.0, 40.0, 0.0, thumb), false),
                (Leg::new(later, 40.0, 10.0, 0.0, thumb), false),
                (Leg::new(now, 1.0, 1.9, 0.0, stretch), true),
                (Leg::new(later, 1.9, 1.0, 0.0, stretch), true),
                (Leg::new(later, 0.0, 1.0, 0.0, Motion::Instant), true),
                (Leg::new(now - Duration::from_secs(2), 0.0, 1.0, 0.0, stretch), false),
            ];
            for (leg, clocked) in legs {
                let kept = drive(&compositor, &set, "OffsetY", &leg, now).unwrap();
                assert_eq!(kept.is_some(), clocked, "{leg:?}");
            }
            let mut ended = 0.0;
            set.TryGetScalar(&HSTRING::from("OffsetY"), &mut ended).unwrap();
            assert_eq!(ended, 1.0);
            surface::close(ui, window);
        });
        assert!(running.stop(Duration::from_secs(10)));
    }
}
