// ------------ Start Bar ------------
// The Start button and the playtime pill beside it, in the slot that turns into the job card while a download, an
// upkeep job or a pre-launch shader compile runs for the selected game.

use std::time::Duration;

use chrono::{DateTime, Datelike, Local, NaiveDateTime, TimeZone};
use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Edges, Fill, Position, Style};
use peebify_ui::motion::{self, Timed};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::Color;

use super::start_morph::{StartMorph, Wanted, BUTTON_H, BUTTON_W};
use crate::views::app::Cx;
use crate::views::components::ui::expand_up::{ExpandProps, ExpandUp, Trigger};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{activated, flow, glyph, label, plain_box, plain_text, plant_icon, plate};
use crate::views::components::ui::{pressable, Icon};
use crate::views::data::games::{game, GameId, ResourceQuality};
use crate::views::lib::download::is_active_job;
use crate::views::lib::format::{fmt_date, fmt_date_time, fmt_hm, DateParts};
use crate::views::lib::game_actions::quality_label;
use crate::views::lib::hooks;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CLOCK_4, DOWNLOAD, LOADER_2, PLAY};
use crate::views::lib::install_preload::warm_install;
use crate::views::lib::ipc::PendingInstall;
use crate::views::lib::ipc_games::{download_enqueue, launch_game, resume_install, GameUpdateVersions};
use crate::views::lib::motion::{css, fade, ACTIVITY_BAR, EASE_BUD, EASE_OUT, SPRING_START};
use crate::views::lib::playtime::{range_total, today, GameFilter};
use crate::views::store::{games_store, modal_store, playtime_store, Changed};
use crate::views::theme::{self, pill, ripple, slosh, white, START, START_PRESSED, START_RAISED, TEXT};

const INK: Color = Color { r: 17, g: 17, b: 17, a: 1.0 };
const BUTTON_RADIUS: f32 = 12.0;
const GAP: f32 = 14.0;
const RIPPLE: f32 = 240.0;
const BAR_DELAY_MS: u64 = 180;
const ICON_IN: Timed = Timed { curve: EASE_BUD, ms: 280 };
const ICON_OUT: Timed = Timed { curve: EASE_BUD, ms: 220 };
const LABEL_IN: Timed = Timed { curve: EASE_BUD, ms: 240 };
const LABEL_OUT: Timed = Timed { curve: EASE_BUD, ms: 180 };
const RIPPLE_GROW: Timed = Timed { curve: EASE_BUD, ms: 700 };
const PRESS: Timed = Timed { curve: EASE_OUT, ms: 70 };
const SHADOW_MS: u32 = 200;
const IDLE_IN: u32 = 200;
const IDLE_IN_DELAY: Duration = Duration::from_millis(120);
const IDLE_OUT: u32 = 160;

// ------------ The Button's State ------------
// What the button reads and does: install, resume an unfinished install or a quality switch, update, launch, and
// while a launch is under way or the game runs, a state with no action.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonState {
    Install,
    Resume,
    Update,
    Launch,
    Starting,
    SteamWait,
    Running,
}

impl ButtonState {
    // Returns the words the button shows in this state.
    fn label(self) -> String {
        match self {
            ButtonState::Install => t("common.install"),
            ButtonState::Resume => t("common.resume"),
            ButtonState::Update => t("common.update"),
            ButtonState::Launch => t("home.startBar.buttons.launch"),
            ButtonState::Starting => t("home.startBar.buttons.starting"),
            ButtonState::SteamWait => t("home.startBar.buttons.waitingForSteam"),
            ButtonState::Running => t("home.startBar.buttons.running"),
        }
    }

    // Tells whether a launch is under way, starting or waiting for Steam.
    fn busy(self) -> bool {
        matches!(self, ButtonState::Starting | ButtonState::SteamWait)
    }

    // Tells whether the button can be pressed, which is neither while launching nor while running.
    fn idle(self) -> bool {
        !self.busy() && self != ButtonState::Running
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Press {
    Install,
    Enqueue,
    Launch,
    ResumeInstall(PendingInstall),
    Nothing,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub installed: bool,
    pub pending: Option<PendingInstall>,
    pub update: bool,
    pub switch_to: Option<ResourceQuality>,
    pub starting: bool,
    pub steam_wait: bool,
    pub running: bool,
}

// Picks the button's state and what a press does, with launching and running overriding the rest.
pub fn button_state(facts: &Facts) -> (ButtonState, Press) {
    let mut chosen = match (&facts.installed, &facts.pending) {
        (true, _) if facts.update => (ButtonState::Update, Press::Enqueue),
        (true, _) if facts.switch_to.is_some() => (ButtonState::Resume, Press::Enqueue),
        (true, _) => (ButtonState::Launch, Press::Launch),
        (false, Some(pending)) => (ButtonState::Resume, Press::ResumeInstall(pending.clone())),
        (false, None) => (ButtonState::Install, Press::Install),
    };
    if facts.starting {
        let state = if facts.steam_wait { ButtonState::SteamWait } else { ButtonState::Starting };
        chosen = (state, Press::Nothing);
    }
    if facts.running {
        chosen = (ButtonState::Running, Press::Nothing);
    }
    chosen
}

// Tells whether a version is plain dotted numbers with at least two parts.
fn plain_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() >= 2 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

// Returns the update tip naming the versions, or nothing when they are not plain or already match.
pub fn update_version_hint(versions: Option<&GameUpdateVersions>) -> Option<String> {
    let latest = versions?.latest_version.as_deref()?.trim();
    if latest.is_empty() || !plain_version(latest) {
        return None;
    }
    let current = versions?.current_version.as_deref().map(str::trim).unwrap_or_default();
    if current.is_empty() {
        return Some(tv("home.startBar.updateTo", &[("version", Arg::Text(latest.to_string()))]));
    }
    if !plain_version(current) || current == latest {
        return None;
    }
    let vars = [("current", Arg::Text(current.to_string())), ("latest", Arg::Text(latest.to_string()))];
    Some(tv("home.startBar.updateFromTo", &vars))
}

// Gathers the game's install, update, quality switch and launch facts from the stores.
fn facts_of(cx: &Cx, id: GameId) -> Facts {
    let games = &cx.stores.games;
    let chosen = cx.stores.customization.resource_quality.get(&id).copied();
    let switch_to = games.quality_switches.get(&id).copied().filter(|to| chosen.is_none_or(|chosen| chosen == *to));
    Facts {
        installed: games.installed.contains(&id),
        pending: games.pending_installs.get(&id).cloned(),
        update: games.updates.contains(&id),
        switch_to,
        starting: games.launching.contains(&id),
        steam_wait: games.launching_via_steam.contains(&id),
        running: games.running.contains(&id),
    }
}

// Returns the button's tip, the update versions or the quality a resume finishes switching to.
fn tip_of(cx: &Cx, id: GameId, state: ButtonState, facts: &Facts) -> Option<String> {
    match (state, facts.switch_to) {
        (ButtonState::Update, _) => update_version_hint(cx.stores.games.update_versions.get(&id)),
        (ButtonState::Resume, Some(quality)) if facts.installed => {
            Some(tv("home.startBar.finishSwitch", &[("quality", Arg::Text(quality_label(quality)))]))
        }
        _ => None,
    }
}

// Returns the job card wanted for the game, an active job first, else a pre-launch shader compile.
fn wanted_card(cx: &Cx, id: GameId) -> Option<Wanted> {
    let job = cx.stores.queue.jobs.iter().find(|job| job.game_id == id.as_str() && is_active_job(job));
    if let Some(job) = job {
        return Some(Wanted::Job(job.clone()));
    }
    let shader = cx.stores.shaders.jobs.get(id.as_str()).filter(|job| job.prelaunch);
    shader.map(|job| Wanted::Shader(job.clone()))
}

// Launches the game, marking it as starting and as waiting for Steam when Steam takes over.
fn launch(cx: &mut Cx, id: GameId) {
    games_store::set_launching(cx.stores, id, true, false);
    launch_game(cx, id, move |cx, _, launched| {
        let games = &cx.stores.games;
        if !launched.accepted || games.running.contains(&id) {
            games_store::set_launching(cx.stores, id, false, false);
        } else if launched.via_steam && games.launching.contains(&id) {
            games_store::set_launching(cx.stores, id, true, true);
        }
    });
}

// Runs what a press of the button does, opening the install dialog or starting the job or game.
fn run_press(cx: &mut Cx, id: GameId, press: &Press) {
    match press {
        Press::Install => modal_store::open_install(cx, id),
        Press::Enqueue => download_enqueue(cx, id, None),
        Press::Launch => launch(cx, id),
        Press::ResumeInstall(pending) => resume_install(cx, id, pending),
        Press::Nothing => {}
    }
}

// ------------ The Button's Lift ------------
// While it can be pressed the button rises a pixel under the pointer on the start spring, with a deeper shadow, and
// sinks a little while held; it stays raised while a dialog it opened sits under the pointer.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lift {
    Rest,
    Raised,
    Pressed,
}

// Returns how far the button lifts, raised on hover or while its dialog is held, sunk while pressed.
pub fn lift_of(idle: bool, hovered: bool, pressed: bool, held: bool) -> Lift {
    match (idle, hovered, pressed, held) {
        (false, ..) => Lift::Rest,
        (true, true, true, _) => Lift::Pressed,
        (true, true, false, _) | (true, false, _, true) => Lift::Raised,
        _ => Lift::Rest,
    }
}

// Returns the button's white plate with the shadow for its lift.
fn button_look(lift: Lift) -> BoxLook {
    let shadows = match lift {
        Lift::Rest => Vec::new(),
        Lift::Raised => vec![START_RAISED[0]],
        Lift::Pressed => vec![START_PRESSED],
    };
    BoxLook { shadows, ..plate(white(1.0), None, BUTTON_RADIUS) }
}

// Returns the soft shadow layer under the button.
fn under_look() -> BoxLook {
    BoxLook { fill: Fill::None, radius: Corners::all(BUTTON_RADIUS), shadows: vec![START], border: None }
}

// Moves the button and its shadow layer to a lift, springing up and pressing in quickly.
fn apply_lift(scene: &mut Scene, button: NodeId, under: NodeId, lift: Lift) {
    scene.set_content(button, Content::Box(button_look(lift)));
    for node in [button, under] {
        match lift {
            Lift::Rest => scene.animate(node, &[(Property::OffsetY, 0.0), (Property::Scale, 1.0)], SPRING_START),
            Lift::Raised => scene.animate(node, &[(Property::OffsetY, -1.0), (Property::Scale, 1.0)], SPRING_START),
            Lift::Pressed => scene.animate(node, &[(Property::OffsetY, 0.0), (Property::Scale, 0.975)], PRESS),
        }
    }
    let (shown, ms) = if lift == Lift::Pressed { (0.0, PRESS.ms) } else { (1.0, SHADOW_MS) };
    scene.animate(under, &[(Property::Opacity, shown)], css(ms));
}

// ------------ The Button's Face ------------
// The icon and label for one state. A new face comes in while the old one leaves and is then taken away.
// Running shows three moving bars and one ripple, and Starting a slow sheen across the button.

struct Face {
    node: NodeId,
    icon: NodeId,
    label: NodeId,
    ripple: Option<NodeId>,
    words: String,
    leaving: Option<u32>,
}

// Returns a dark icon path at a stroke width, filled when asked.
fn path(shape: &'static [&'static str], stroke: f32, filled: bool) -> Content {
    let fill = filled.then_some(Fill::Solid(INK));
    Content::Path(PathLook {
        shape: Shape::Icon(shape),
        view: (24.0, 24.0),
        stroke: Some((stroke, INK)),
        fill,
        round: true,
        fixed_stroke: false,
    })
}

// Draws the state's mark, the three moving bars for Running or a spinner, play or download icon.
fn plant_mark(cx: &mut Cx, slot: NodeId, state: ButtonState) {
    let reduced = motion::reduced();
    let Some(scene) = cx.scene() else {
        return;
    };
    let sized = Style { size: (Dim::Px(16.0), Dim::Px(16.0)), shrink: 0.0, ..flow() };
    let icon = match state {
        ButtonState::Running => {
            let row = scene.add(slot, Content::Group);
            let (gap, middle) = ((2.5, 0.0), Align::Center);
            scene.set_style(
                row,
                Style { direction: Direction::Row, align: middle, justify: middle, gap, ..sized.clone() },
            );
            let bars: Vec<NodeId> = (0..3)
                .map(|_| {
                    let bar = scene.add(row, Content::Box(plate(INK, None, 2.0)));
                    scene.set_style(bar, Style { size: (Dim::Px(2.5), Dim::Px(14.0)), shrink: 0.0, ..flow() });
                    bar
                })
                .collect();
            if reduced {
                return;
            }
            for (index, bar) in bars.into_iter().enumerate() {
                cx.after(Duration::from_millis(BAR_DELAY_MS * index as u64), move |cx, _| {
                    if let Some(scene) = cx.scene() {
                        let wave = ACTIVITY_BAR;
                        scene.repeat(bar, wave.property, wave.from, wave.to, wave.timed, wave.alternate);
                    }
                });
            }
            return;
        }
        ButtonState::Starting | ButtonState::SteamWait => {
            plant_icon(scene, slot, Icon { shape: LOADER_2, size: 16.0, spin: !reduced }, INK)
        }
        ButtonState::Launch => scene.add(slot, path(PLAY, 1.5, true)),
        _ => scene.add(slot, path(DOWNLOAD, 2.4, false)),
    };
    scene.set_style(icon, sized);
}

// Returns the face's label look for the given words.
fn face_look(words: &str) -> Content {
    let mut look = label(words, theme::sans(15.0, 600), INK);
    look.tracking_em = -0.005;
    Content::Text(look)
}

// Builds a face for a state, growing its icon and raising its label in when animated.
fn plant_face(cx: &mut Cx, button: NodeId, state: ButtonState, animated: bool) -> Option<Face> {
    let words = state.label();
    let scene = cx.scene()?;
    let node = scene.add(button, Content::Group);
    let style = Style {
        position: Position::Absolute,
        inset: Edges::all(Dim::Px(0.0)),
        direction: Direction::Row,
        align: Align::Center,
        justify: Align::Center,
        gap: (10.0, 0.0),
        ..Style::default()
    };
    scene.set_style(node, style);
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    let icon = scene.add(node, Content::Group);
    let side = (Dim::Px(16.0), Dim::Px(16.0));
    scene.set_style(icon, Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
    let text = scene.add(node, face_look(&words));
    scene.set_style(text, Style { shrink: 0.0, ..flow() });
    if animated {
        scene.set(icon, Property::Opacity, 0.0);
        scene.set(icon, Property::Scale, 0.55);
        scene.animate(icon, &[(Property::Opacity, 1.0), (Property::Scale, 1.0)], ICON_IN);
        scene.set(text, Property::Opacity, 0.0);
        scene.set(text, Property::OffsetY, 6.0);
        scene.animate(text, &[(Property::Opacity, 1.0), (Property::OffsetY, 0.0)], LABEL_IN);
    }
    let ripple = (animated && state == ButtonState::Running && !motion::reduced()).then(|| {
        let look = BoxLook { fill: ripple(), radius: pill(RIPPLE), ..BoxLook::default() };
        let node = scene.add(node, Content::Box(look));
        let inset = Edges {
            top: Dim::Px(BUTTON_H / 2.0 - RIPPLE / 2.0),
            right: Dim::Auto,
            bottom: Dim::Auto,
            left: Dim::Px(BUTTON_W / 2.0 - RIPPLE / 2.0),
        };
        let size = (Dim::Px(RIPPLE), Dim::Px(RIPPLE));
        scene.set_style(node, Style { position: Position::Absolute, inset, size, ..Style::default() });
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
        scene.set(node, Property::Scale, 0.15);
        scene.animate(node, &[(Property::Scale, 1.0), (Property::Opacity, 0.0)], RIPPLE_GROW);
        node
    });
    plant_mark(cx, icon, state);
    Some(Face { node, icon, label: text, ripple, words, leaving: None })
}

// Fades a face's icon, label and ripple out and sets the timer that takes it away.
fn retire_face(cx: &mut Cx, face: &mut Face) {
    if let Some(scene) = cx.scene() {
        scene.animate(face.icon, &[(Property::Opacity, 0.0), (Property::Scale, 0.55)], ICON_OUT);
        scene.animate(face.label, &[(Property::Opacity, 0.0), (Property::OffsetY, -6.0)], LABEL_OUT);
        if let Some(ripple) = face.ripple {
            scene.animate(ripple, &[(Property::Opacity, 0.0)], fade(100));
        }
    }
    face.leaving = Some(cx.timer(Duration::from_millis(u64::from(ICON_OUT.ms))));
}

// ------------ The Idle Row ------------
// The Start button, in a Hint for its update or quality-switch tip, and the playtime pill beside it. Hovering or
// focusing an Install button starts loading the install dialog's data.

struct Idle {
    node: NodeId,
    hint: Hint,
    button: NodeId,
    under: NodeId,
    slosh: Option<NodeId>,
    clipped: bool,
    faces: Vec<Face>,
    state: ButtonState,
    press: Press,
    lift: Lift,
    hovered: bool,
    pressed: bool,
    pill: Option<PlaytimePill>,
}

// Returns the button's input, pressable while idle and disabled with a plain cursor otherwise.
fn button_input(idle: bool) -> Input {
    if idle {
        pressable(Focus::Stop, false)
    } else {
        Input { hit: Hit::Box, focus: Focus::None, cursor: Cursor::Default, disabled: true, drag: false, inert: false }
    }
}

impl Idle {
    // Builds the idle row with the Start button, its tip and the playtime pill unless hidden.
    fn plant(cx: &mut Cx, slot: NodeId, id: GameId, hide_playtime: bool, animated: bool) -> Option<Idle> {
        let facts = facts_of(cx, id);
        let (state, press) = button_state(&facts);
        let tip = tip_of(cx, id, state, &facts);
        let scene = cx.scene()?;
        let node = scene.insert(slot, 0, Content::Group);
        let inset = Edges { top: Dim::Auto, right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
        let style = Style {
            position: Position::Absolute,
            inset,
            direction: Direction::Row,
            align: Align::End,
            gap: (GAP, 0.0),
            ..Style::default()
        };
        scene.set_style(node, style);
        scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
        if animated {
            scene.set(node, Property::Opacity, 0.0);
            scene.animate_after(node, &[(Property::Opacity, 1.0)], fade(IDLE_IN), IDLE_IN_DELAY);
        }
        let mut hint = Hint::plant(cx, node, HintProps { tip, placement: Placement::Right, wrap: None });
        let scene = cx.scene()?;
        let under = scene.add(hint.node, Content::Box(under_look()));
        let filled = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
        scene.set_style(under, filled);
        scene.set_input(under, Input { hit: Hit::None, ..Input::default() });
        let button = scene.add(hint.node, Content::Box(button_look(Lift::Rest)));
        scene.set_style(button, Style { size: (Dim::Px(BUTTON_W), Dim::Px(BUTTON_H)), shrink: 0.0, ..flow() });
        scene.watch_size(button, true);
        scene.set_on_top(hint.node, true);
        hint.focus_with(button);
        let mut idle = Idle {
            node,
            hint,
            button,
            under,
            slosh: None,
            clipped: false,
            faces: Vec::new(),
            state,
            press,
            lift: Lift::Rest,
            hovered: false,
            pressed: false,
            pill: None,
        };
        if let Some(face) = plant_face(cx, button, state, false) {
            idle.faces.push(face);
        }
        idle.dress(cx, state, true);
        idle.set_pill(cx, id, hide_playtime);
        Some(idle)
    }

    // Refreshes the button's tip, press and face for the game, swapping faces when the state changes.
    fn update(&mut self, cx: &mut Cx, id: GameId, hide_playtime: bool, held: bool) {
        let facts = facts_of(cx, id);
        let (state, press) = button_state(&facts);
        let tip = tip_of(cx, id, state, &facts);
        self.hint.set(cx, HintProps { tip, placement: Placement::Right, wrap: None });
        self.press = press;
        if state != self.state {
            for face in self.faces.iter_mut().filter(|face| face.leaving.is_none()) {
                retire_face(cx, face);
            }
            if let Some(face) = plant_face(cx, self.button, state, true) {
                self.faces.push(face);
            }
            self.dress(cx, state, false);
        } else if let Some(face) = self.faces.iter_mut().rev().find(|face| face.leaving.is_none()) {
            let words = state.label();
            if words != face.words {
                if let Some(scene) = cx.scene() {
                    scene.set_content(face.label, face_look(&words));
                }
                face.words = words;
            }
        }
        self.set_pill(cx, id, hide_playtime);
        self.relift(cx, held);
    }

    // Sets the button's state, input and sheen, adding the sheen only while a launch is under way.
    fn dress(&mut self, cx: &mut Cx, state: ButtonState, first: bool) {
        self.state = state;
        let wants_slosh = state.busy() && !motion::reduced();
        let words = state.label();
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_input(self.button, button_input(state.idle()));
        scene.set_access(self.button, Access::new(Role::Button, &words));
        match (wants_slosh, self.slosh) {
            (true, None) => {
                let node = scene.add(self.button, Content::Box(BoxLook { fill: slosh(), ..BoxLook::default() }));
                let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
                let style = Style {
                    position: Position::Absolute,
                    inset,
                    size: (Dim::Pct(250.0), Dim::Auto),
                    ..Style::default()
                };
                scene.set_style(node, style);
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
                let wave = crate::views::lib::motion::slosh(BUTTON_W);
                scene.repeat(node, wave.property, wave.from, wave.to, wave.timed, wave.alternate);
                self.slosh = Some(node);
            }
            (false, Some(node)) => {
                scene.remove(node);
                self.slosh = None;
            }
            (true, Some(node)) => scene.reorder(node, usize::MAX),
            (false, None) => {}
        }
        if first {
            apply_lift(scene, self.button, self.under, Lift::Rest);
        }
        self.reclip(cx);
    }

    // Clips the button to its corners only while a sheen or ripple needs it.
    fn reclip(&mut self, cx: &mut Cx) {
        let wanted = self.slosh.is_some() || self.faces.iter().any(|face| face.ripple.is_some());
        if wanted == self.clipped {
            return;
        }
        self.clipped = wanted;
        if let Some(scene) = cx.scene() {
            let clip = if wanted { Clip::Rounded(Corners::all(BUTTON_RADIUS)) } else { Clip::None };
            scene.set_clip(self.button, clip);
        }
    }

    // Applies the lift for the current hover, press and held state when it changed.
    fn relift(&mut self, cx: &mut Cx, held: bool) {
        let lift = lift_of(self.state.idle(), self.hovered, self.pressed, held);
        if lift == self.lift {
            return;
        }
        self.lift = lift;
        if let Some(scene) = cx.scene() {
            apply_lift(scene, self.button, self.under, lift);
        }
    }

    // Adds, refreshes or removes the playtime pill to match the hide setting.
    fn set_pill(&mut self, cx: &mut Cx, id: GameId, hide_playtime: bool) {
        match (hide_playtime, self.pill.as_mut()) {
            (true, Some(_)) => {
                if let Some(pill) = self.pill.take() {
                    pill.remove(cx);
                }
            }
            (false, Some(pill)) => pill.update(cx, id),
            (false, None) => self.pill = Some(PlaytimePill::plant(cx, self.node, id)),
            (true, None) => {}
        }
    }

    // Handles face timers, hover, press and focus, and runs a press, warming the install dialog on hover.
    fn event(&mut self, cx: &mut Cx, id: GameId, held: bool, event: &Event) -> bool {
        if let Event::Timer(timer) = event {
            if let Some(at) = self.faces.iter().position(|face| face.leaving == Some(*timer)) {
                let face = self.faces.remove(at);
                if let Some(scene) = cx.scene() {
                    scene.remove(face.node);
                }
                self.reclip(cx);
                return true;
            }
        }
        let tipped = self.hint.event(cx, event);
        let mut took = tipped;
        match event {
            Event::Hover { node, on } if *node == self.button => {
                self.hovered = *on;
                if *on && self.state == ButtonState::Install {
                    warm_install(cx, id);
                }
                self.relift(cx, held);
                took = true;
            }
            Event::Press { node, on } if *node == self.button => {
                self.pressed = *on;
                self.relift(cx, held);
                took = true;
            }
            Event::Focus { node: Some(node), .. } if *node == self.button && self.state == ButtonState::Install => {
                warm_install(cx, id);
            }
            _ => {}
        }
        let clicked = matches!(event, Event::Click { node, .. } if *node == self.hint.node);
        if (activated(cx, self.button, event) || clicked) && self.state.idle() {
            let press = self.press.clone();
            run_press(cx, id, &press);
            took = true;
        }
        if let Some(pill) = self.pill.as_mut() {
            took |= pill.event(cx, event);
        }
        took
    }

    // Fades the idle row out, makes it ignore the pointer and returns the timer for its removal.
    fn leave(&mut self, cx: &mut Cx) -> u32 {
        if let Some(scene) = cx.scene() {
            scene.set_input(self.node, Input { hit: Hit::None, ..Input::default() });
            scene.animate(self.node, &[(Property::Opacity, 0.0)], fade(IDLE_OUT));
        }
        cx.timer(Duration::from_millis(u64::from(IDLE_OUT)))
    }

    // Removes the row's tip, its playtime pill and the row.
    fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
        if let Some(pill) = self.pill {
            pill.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ The Slot ------------
// The idle row and the job card share one slot. A job for the selected game (or its pre-launch compile) replaces the
// row with the card; when it ends the row fades back in under the card as it pours away.

pub struct StartBar {
    pub node: NodeId,
    morph: StartMorph,
    idle: Option<Idle>,
    leaving: Vec<(u32, Idle)>,
    warmed: Option<GameId>,
    held: bool,
}

impl StartBar {
    // Builds the start bar with the job card or the idle row, whichever the selected game needs.
    pub fn plant(cx: &mut Cx, parent: NodeId, hide_playtime: bool) -> StartBar {
        let id = cx.stores.ui.active_game;
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
            node
        });
        let wanted = wanted_card(cx, id);
        let carded = wanted.is_some();
        let morph = StartMorph::plant(cx, node, wanted, id);
        let idle = if carded { None } else { Idle::plant(cx, node, id, hide_playtime, false) };
        let mut bar = StartBar { node, morph, idle, leaving: Vec::new(), warmed: None, held: false };
        bar.warm(cx, id);
        bar
    }

    // Makes the job card move the given node with its top edge as it grows and shrinks.
    pub fn follow(&mut self, cx: &mut Cx, node: NodeId) {
        self.morph.follow(cx, node);
    }

    // Swaps between the idle row and the job card, keeping the button raised while its dialog is open.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed, hide_playtime: bool) {
        let id = cx.stores.ui.active_game;
        let wanted = wanted_card(cx, id);
        let carded = wanted.is_some();
        self.morph.set(cx, wanted, id);
        if changed.meets(Changed::MODAL) {
            let open = cx.stores.modal.modal.is_some();
            let hovered = self.idle.as_ref().is_some_and(|idle| idle.hovered);
            self.held = open && (self.held || hovered);
        }
        match (carded, self.idle.take()) {
            (true, Some(mut idle)) => {
                let timer = idle.leave(cx);
                self.leaving.push((timer, idle));
            }
            (false, None) => self.idle = Idle::plant(cx, self.node, id, hide_playtime, true),
            (false, Some(mut idle)) => {
                idle.update(cx, id, hide_playtime, self.held);
                self.idle = Some(idle);
            }
            (true, None) => {}
        }
        self.warm(cx, id);
    }

    // Takes away rows that faded out and passes events to the card and the idle row.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(timer) = event {
            if let Some(at) = self.leaving.iter().position(|(kept, _)| kept == timer) {
                let (_, idle) = self.leaving.remove(at);
                idle.remove(cx);
                return true;
            }
        }
        let id = cx.stores.ui.active_game;
        let mut took = self.morph.event(cx, event);
        let held = self.held;
        if let Some(idle) = self.idle.as_mut() {
            took |= idle.event(cx, id, held, event);
        }
        took
    }

    // Removes the card, the idle row, any rows still fading and the bar.
    pub fn remove(self, cx: &mut Cx) {
        self.morph.remove(cx);
        if let Some(idle) = self.idle {
            idle.remove(cx);
        }
        for (_, idle) in self.leaving {
            idle.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Starts loading the install dialog's data once for a game that is not installed.
    fn warm(&mut self, cx: &mut Cx, id: GameId) {
        let facts = facts_of(cx, id);
        let needs_install = !facts.installed && facts.pending.is_none();
        if !needs_install {
            self.warmed = None;
        } else if self.warmed != Some(id) {
            self.warmed = Some(id);
            warm_install(cx, id);
        }
    }
}

// ------------ Playtime Pill ------------
// Beside the Start button: the time played in total. It opens upwards to today, this week, this month, all time,
// the average session and when the game was last played, with the full date and time on hover.

// Reads the last played stamp, with or without a time zone, as milliseconds.
pub fn last_played_ms(raw: Option<&str>) -> Option<f64> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(stamp) = DateTime::parse_from_rfc3339(raw) {
        return Some(stamp.timestamp_millis() as f64);
    }
    let local = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
    Local.from_local_datetime(&local).earliest().map(|stamp| stamp.timestamp_millis() as f64)
}

// Returns the local calendar day for a time in milliseconds.
fn local_day(ms: f64) -> Option<chrono::NaiveDate> {
    ms.is_finite().then(|| Local.timestamp_millis_opt(ms as i64).single()).flatten().map(|at| at.date_naive())
}

// Says when the game was last played, in minutes, hours, yesterday or a date.
pub fn fmt_last_played(ts: Option<f64>, now_ms: f64) -> String {
    let Some(ts) = ts else {
        return t("format.never");
    };
    let mins = ((now_ms - ts) / 60000.0).floor();
    if mins < 1.0 {
        return t("format.justNowCapital");
    }
    if mins < 60.0 {
        return tv("format.minutesAgo", &[("n", Arg::Number(mins))]);
    }
    let (Some(today), Some(day)) = (local_day(now_ms), local_day(ts)) else {
        return String::new();
    };
    match (today - day).num_days() {
        ..=0 => tv("format.hoursAgo", &[("n", Arg::Number((mins / 60.0).floor()))]),
        1 => t("home.playtimeTracker.yesterday"),
        _ => fmt_date(ts, DateParts { weekday: false, day: true, month: true, year: day.year() != today.year() }),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct PillLook {
    title: String,
    total: String,
    heading: String,
    rows: Vec<(String, String, Option<String>)>,
}

// Works out the pill's total and its rows for today, week, month, all time, average and last played.
fn pill_look(cx: &mut Cx, id: GameId) -> PillLook {
    let now = hooks::now(cx.ui);
    let time_format = cx.stores.settings.time_format();
    let data = &cx.stores.playtime.data;
    let day = today();
    let range = |days: u32| range_total(day, &data.dashboard.daily, days, GameFilter::Game(id), 0);
    let stats = data.pill.get(id.as_str());
    let all_time = stats.map_or(0.0, |stats| stats.all_time_minutes);
    let sessions = stats.map_or(0.0, |stats| stats.sessions);
    let last = last_played_ms(stats.and_then(|stats| stats.last_played.as_deref()));
    let average = if sessions > 0.0 { all_time / sessions } else { 0.0 };
    let rows = vec![
        (t("common.today"), fmt_hm(range(1)), None),
        (t("common.thisWeek"), fmt_hm(range(7)), None),
        (t("home.playtimeTracker.thisMonth"), fmt_hm(range(30)), None),
        (t("common.allTime"), fmt_hm(all_time), None),
        (t("home.playtimeTracker.avgSession"), fmt_hm(average), None),
        (
            t("home.playtimeTracker.lastPlayed"),
            fmt_last_played(last, now),
            last.map(|ts| fmt_date_time(ts, time_format)),
        ),
    ];
    PillLook {
        title: t("common.playtime"),
        total: fmt_hm(all_time),
        heading: tv("home.playtimeTracker.heading", &[("game", Arg::Text(game(id).name.to_string()))]),
        rows,
    }
}

struct PillRow {
    label: NodeId,
    hint: Hint,
    value: NodeId,
}

struct PlaytimePill {
    expand: ExpandUp,
    title: NodeId,
    total: NodeId,
    heading: NodeId,
    rows: Vec<PillRow>,
    look: Option<PillLook>,
}

// Returns the pill's fixed width and custom trigger props.
fn pill_props() -> ExpandProps {
    ExpandProps { width: Dim::Px(200.0), trigger: Trigger::Custom { gap: 8.0, pad: 16.0 } }
}

impl PlaytimePill {
    // Builds the playtime pill with its clock, total and six stat rows, and starts live playtime.
    fn plant(cx: &mut Cx, parent: NodeId, id: GameId) -> PlaytimePill {
        playtime_store::watch_live(cx, true);
        let expand = ExpandUp::plant(cx, parent, pill_props());
        let (button, body) = (expand.button, expand.body());
        let nodes = cx.scene().map(|scene| {
            let still = Input { hit: Hit::None, ..Input::default() };
            let icon = scene.add(button, Content::Path(glyph(CLOCK_4, white(1.0))));
            scene.set_style(icon, Style { size: (Dim::Px(14.0), Dim::Px(14.0)), shrink: 0.0, ..flow() });
            scene.set(icon, Property::Opacity, 0.75);
            let title = scene.add(button, plain_text());
            scene.set_style(title, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
            let total = scene.add(button, plain_text());
            scene.set_style(total, Style { shrink: 0.0, ..flow() });
            for node in [icon, title, total] {
                scene.set_input(node, still);
            }
            let panel = scene.add(body, Content::Group);
            let padding = Edges { top: 12.0, right: 16.0, bottom: 12.0, left: 16.0 };
            scene.set_style(panel, Style { direction: Direction::Column, padding, shrink: 0.0, ..flow() });
            let heading = scene.add(panel, plain_text());
            let margin = Edges { bottom: Dim::Px(9.0), ..Edges::all(Dim::Px(0.0)) };
            scene.set_style(heading, Style { margin, ..flow() });
            let list = scene.add(panel, Content::Group);
            scene.set_style(list, Style { direction: Direction::Column, gap: (0.0, 9.0), ..flow() });
            (title, total, heading, list)
        });
        let (title, total, heading, list) = nodes.unwrap_or((button, button, button, button));
        let mut rows = Vec::new();
        for at in 0..6 {
            let planted = cx.scene().map(|scene| {
                let row = scene.add(list, plain_box());
                let padding = Edges { top: if at == 3 { 9.0 } else { 0.0 }, ..Edges::all(0.0) };
                let style = Style {
                    direction: Direction::Row,
                    align: Align::Center,
                    justify: Align::Between,
                    padding,
                    ..flow()
                };
                scene.set_style(row, style);
                let label = scene.add(row, plain_text());
                scene.set_style(label, Style { shrink: 0.0, ..flow() });
                (row, label)
            });
            let Some((row, label)) = planted else {
                continue;
            };
            let hint = Hint::plant(cx, row, HintProps { tip: None, placement: Placement::Left, wrap: None });
            let value = cx.scene().map_or(hint.node, |scene| {
                let value = scene.add(hint.node, plain_text());
                scene.set_style(value, Style { shrink: 0.0, ..flow() });
                value
            });
            rows.push(PillRow { label, hint, value });
        }
        let mut pill = PlaytimePill { expand, title, total, heading, rows, look: None };
        pill.update(cx, id);
        pill
    }

    // Redraws the pill's words and tips when its numbers change.
    fn update(&mut self, cx: &mut Cx, id: GameId) {
        self.expand.set(cx, pill_props());
        let look = pill_look(cx, id);
        if self.look.as_ref() == Some(&look) {
            return;
        }
        for (row, (_, _, tip)) in self.rows.iter_mut().zip(&look.rows) {
            row.hint.set(cx, HintProps { tip: tip.clone(), placement: Placement::Left, wrap: None });
        }
        if let Some(scene) = cx.scene() {
            scene.set_content(self.title, Content::Text(label(&look.title, theme::sans(13.0, 500), white(0.7))));
            scene.set_content(self.total, Content::Text(label(&look.total, theme::sans(14.0, 600), TEXT)));
            let mut heading = label(&look.heading, theme::sans(10.0, 500), white(0.4));
            (heading.upper, heading.tracking_em) = (true, 0.1);
            scene.set_content(self.heading, Content::Text(heading));
            for (row, (name, value, _)) in self.rows.iter().zip(&look.rows) {
                scene.set_content(row.label, Content::Text(label(name, theme::sans(12.0, 400), white(0.55))));
                scene.set_content(row.value, Content::Text(label(value, theme::sans(13.0, 600), TEXT)));
            }
        }
        self.look = Some(look);
    }

    // Passes an event to the pill and its row tips and tells whether one took it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = self.expand.event(cx, event).is_some();
        for row in &mut self.rows {
            took |= row.hint.event(cx, event);
        }
        took
    }

    // Stops live playtime and removes the pill with its row tips.
    fn remove(self, cx: &mut Cx) {
        playtime_store::watch_live(cx, false);
        for row in self.rows {
            row.hint.remove(cx);
        }
        self.expand.remove(cx);
    }
}

// ------------ Tests ------------
// The button's state for each game situation, the update tip, the lift, and the last-played wording.

#[cfg(test)]
mod tests;
