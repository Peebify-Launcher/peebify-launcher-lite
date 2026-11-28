// ------------ Motion ------------
// Easing curves and tweens for state changes (stepper, badge, mood). Screens and text appear instantly. With
// Windows animations turned off, every tween becomes a short fade with no movement.

use eframe::egui;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Curve {
    Linear,
    Ease,
    Out,
    Spring,
    InOut,
    Sine,
}

// Returns the height of a cubic bezier easing curve at the given point along it.
fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let sample = |a1: f32, a2: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a1 + 3.0 * u * t * t * a2 + t * t * t
    };
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    let mut t = x;
    for _ in 0..24 {
        let guess = sample(x1, x2, t);
        if (guess - x).abs() < 1e-5 {
            break;
        }
        if guess < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) / 2.0;
    }
    sample(y1, y2, t)
}

impl Curve {
    // Returns how far along this curve is at a given fraction of its time, clamped to the ends.
    pub fn at(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 || t >= 1.0 {
            return t;
        }
        match self {
            Curve::Linear => t,
            Curve::Ease => bezier(0.25, 0.1, 0.25, 1.0, t),
            Curve::Out => bezier(0.22, 1.0, 0.36, 1.0, t),
            Curve::Spring => bezier(0.34, 1.56, 0.64, 1.0, t),
            Curve::InOut => bezier(0.65, 0.0, 0.35, 1.0, t),
            Curve::Sine => bezier(0.42, 0.0, 0.58, 1.0, t),
        }
    }
}

// Tells whether Windows animations are turned off, checked once per run.
pub fn reduced() -> bool {
    static REDUCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *REDUCED.get_or_init(|| !crate::win::animations_enabled())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spec {
    pub secs: f32,
    pub delay: f32,
    pub curve: Curve,
}

impl Spec {
    // Builds a tween timing from its length in milliseconds and its curve, with no delay.
    pub const fn new(ms: u32, curve: Curve) -> Self {
        Self {
            secs: ms as f32 / 1000.0,
            delay: 0.0,
            curve,
        }
    }

    // Returns the same timing started after the given delay in milliseconds.
    pub const fn after(self, ms: u32) -> Self {
        Self {
            delay: ms as f32 / 1000.0,
            ..self
        }
    }

    // Returns the timing to use, a short linear fade when Windows animations are off.
    fn effective(self) -> Self {
        if reduced() && self.secs > 0.0 {
            Self::new(160, Curve::Linear)
        } else {
            self
        }
    }

    // Returns the eased progress after the given seconds, zero during the delay.
    pub fn at(self, elapsed: f32) -> f32 {
        let spec = self.effective();
        if elapsed < spec.delay {
            return 0.0;
        }
        if spec.secs <= 0.0 {
            return 1.0;
        }
        spec.curve.at((elapsed - spec.delay) / spec.secs)
    }

    // Returns how long the tween runs in seconds, delay included.
    pub fn total(self) -> f32 {
        let spec = self.effective();
        spec.delay + spec.secs
    }
}

// Returns the window's clock in seconds.
pub fn now(ctx: &egui::Context) -> f64 {
    ctx.input(|i| i.time)
}

#[derive(Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start: f64,
    spec: Spec,
}

impl Tween {
    // Returns the tween's value at the given time.
    fn value(&self, now: f64) -> f32 {
        let k = self.spec.at((now - self.start) as f32);
        self.from + (self.to - self.from) * k
    }
}

// Returns a value easing toward its target, starting new targets from where it is now.
pub fn tween(ctx: &egui::Context, id: egui::Id, target: f32, spec: Spec) -> f32 {
    let now = now(ctx);
    let tween = ctx.data_mut(|d| {
        let tween = match d.get_temp::<Tween>(id) {
            Some(tween) if tween.to == target => tween,
            Some(tween) => Tween {
                from: tween.value(now),
                to: target,
                start: now,
                spec,
            },
            None => Tween {
                from: target,
                to: target,
                start: now,
                spec,
            },
        };
        d.insert_temp(id, tween);
        tween
    });
    if ((now - tween.start) as f32) < tween.spec.total() {
        ctx.request_repaint();
    }
    tween.value(now)
}

// Returns one for on and zero for off, as a tween target.
pub fn flag(on: bool) -> f32 {
    if on {
        1.0
    } else {
        0.0
    }
}

// Returns the slow back and forth position of the wallpaper drift, which stays still when reduced.
pub fn drift(ctx: &egui::Context) -> f32 {
    if reduced() {
        return 0.0;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(50));
    let t = (now(ctx) % 80.0) as f32;
    let swing = if t < 40.0 { t / 40.0 } else { 2.0 - t / 40.0 };
    Curve::Sine.at(swing)
}
