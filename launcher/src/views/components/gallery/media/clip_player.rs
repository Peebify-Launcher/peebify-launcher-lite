// ------------ Clip Player ------------
// The capture viewer's clip player: the playing clip with sound under its own bar of controls.

use std::path::{Path, PathBuf};
use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, PlayerId, Role, VideoId};
use peebify_ui::image::Fit;
use peebify_ui::look::{Align, BoxLook, Content, Corners, Dim, Direction, Edges, Fill, Position, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::TextLook;
use peebify_ui::video::{VideoError, VideoLook, VideoState};
use peebify_ui::{focus, player};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};

use super::{filled, put};
use crate::views::app::Cx;
use crate::views::components::ui::slider::{Slider, SliderOut, SliderProps};
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook};
use crate::views::components::ui::{activated, flow, label, plain_text, Icon, Ink};
use crate::views::lib::i18n::t;
use crate::views::lib::icons::{PAUSE, PLAY, VOLUME_2, VOLUME_X};
use crate::views::lib::motion::css;
use crate::views::theme::{black, sans, white, CLEAR, RADIUS_KEY};

const FRAME_RADIUS: f32 = 10.0;
const VOLUME_WIDTH: f32 = 72.0;
const SEEK_STEP_MS: u32 = 5000;
const BAR_IDLE_MS: u64 = 2500;
const BAR_FADE_MS: u32 = 300;

// ------------ The Clip Player ------------
// Plays at once at full volume; the bar fades a while after the pointer leaves a playing clip and returns on focus.
// It asks for frames only while playing, and a clip whose graphics device was lost reopens at the same place.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipOut {
    Shown { w: u32, h: u32 },
    Timed(u32),
}

// Formats a time as minutes and seconds, adding hours when there are any.
fn clock(ms: u32) -> String {
    let total = (f64::from(ms) / 1000.0).floor() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// Tells whether a clip with a known length has reached its end.
fn ended(position: u32, duration: u32) -> bool {
    duration > 0 && position >= duration
}

pub struct ClipPlayer {
    pub node: NodeId,
    stage: NodeId,
    path: PathBuf,
    player: Option<PlayerId>,
    video: VideoId,
    bar: NodeId,
    play: IconButton,
    time: NodeId,
    scrub: Slider,
    mute: IconButton,
    volume: Slider,
    level: f32,
    muted: bool,
    pointed: bool,
    within: bool,
    bar_shown: bool,
    hide_timer: Option<u32>,
    wanted: bool,
    resting: bool,
    lost: bool,
    ticking: bool,
    position: u32,
    duration: u32,
    draft: Option<u32>,
    shown: String,
}

// Builds the play or pause button's props for whether the clip plays.
fn play_props(playing: bool) -> IconButtonProps {
    let (label, shape) = if playing { (t("common.pause"), PAUSE) } else { (t("gallery.viewer.play"), PLAY) };
    let look = IconLook {
        side: 30.0,
        radius: RADIUS_KEY,
        fill: white(0.0),
        hover_fill: white(0.12),
        ink: Ink { rest: white(0.9), hover: white(1.0) },
        press_scale: None,
    };
    let icon = Some(Icon { shape, size: 16.0, spin: false });
    IconButtonProps { label, tip: Some(String::new()), icon, look, ..IconButtonProps::default() }
}

// Builds the mute or unmute button's props for whether the clip is silent.
fn mute_props(silent: bool) -> IconButtonProps {
    let (key, shape) = if silent { ("gallery.viewer.unmute", VOLUME_X) } else { ("gallery.viewer.mute", VOLUME_2) };
    let label = t(key);
    let look = IconLook {
        side: 24.0,
        radius: RADIUS_KEY,
        fill: white(0.0),
        hover_fill: white(0.12),
        ink: Ink { rest: white(0.7), hover: white(1.0) },
        press_scale: None,
    };
    let icon = Some(Icon { shape, size: 15.0, spin: false });
    IconButtonProps { label, tip: Some(String::new()), icon, look, ..IconButtonProps::default() }
}

// Returns the dark fade behind the control bar.
fn bar_look() -> BoxLook {
    let fill = Fill::Linear { angle: 0.0, stops: vec![(0.0, black(0.6)), (1.0, CLEAR)] };
    BoxLook { fill, ..BoxLook::default() }
}

// Plants a column that holds a slider, fixed width when given and growing otherwise.
fn holder(scene: &mut Scene, parent: NodeId, width: Option<f32>) -> NodeId {
    let node = scene.add(parent, Content::Group);
    let size = (width.map_or(Dim::Auto, Dim::Px), Dim::Auto);
    let grow = if width.is_some() { 0.0 } else { 1.0 };
    let style =
        Style { direction: Direction::Column, size, grow, shrink: 0.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
    scene.set_style(node, style);
    node
}

impl ClipPlayer {
    // Opens the clip and starts it playing at full volume under its control bar.
    pub fn open(cx: &mut Cx, parent: NodeId, path: &Path, name: &str) -> ClipPlayer {
        let player = player::open(cx.ui, path);
        let video = player::video(cx.ui, player).unwrap_or_default();
        player::volume(cx.ui, player, 1.0);
        player::play(cx.ui, player);
        let (stage, node, bar, controls, time, scrub_at, sound_at, volume_at) = match cx.scene() {
            Some(scene) => {
                let stage = put(scene, parent, Content::Group, filled());
                scene.set_input(stage, Input { hit: Hit::Box, ..Input::default() });
                let look = VideoLook { video, fit: Fit::Contain, at: (0.5, 0.5), radius: Corners::all(FRAME_RADIUS) };
                let node = scene.add(stage, Content::Video(look));
                scene.set_style(node, filled());
                scene.set_input(node, Input { hit: Hit::Box, focus: Focus::Stop, ..Input::default() });
                scene.set_access(node, Access::new(Role::Image, name));
                let bar = scene.add(stage, Content::Box(bar_look()));
                let inset = Edges { top: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
                let style = Style {
                    position: Position::Absolute,
                    inset,
                    direction: Direction::Row,
                    align: Align::Center,
                    gap: (10.0, 0.0),
                    padding: Edges { top: 18.0, right: 14.0, bottom: 10.0, left: 10.0 },
                    ..Style::default()
                };
                scene.set_style(bar, style);
                let controls = put(scene, bar, Content::Group, Style { shrink: 0.0, ..flow() });
                let time = put(scene, bar, plain_text(), Style { shrink: 0.0, ..flow() });
                let scrub_at = holder(scene, bar, None);
                let sound_at = put(scene, bar, Content::Group, Style { shrink: 0.0, ..flow() });
                let volume_at = holder(scene, bar, Some(VOLUME_WIDTH));
                (stage, node, bar, controls, time, scrub_at, sound_at, volume_at)
            }
            None => (parent, parent, parent, parent, parent, parent, parent, parent),
        };
        let play = IconButton::plant(cx, controls, play_props(true));
        let scrub = Slider::plant(cx, scrub_at, SliderProps { compact: true, ..SliderProps::default() });
        let mute = IconButton::plant(cx, sound_at, mute_props(false));
        let volume = Slider::plant(cx, volume_at, SliderProps { compact: true, ..SliderProps::default() });
        let mut clip = ClipPlayer {
            node,
            stage,
            path: path.to_path_buf(),
            player: Some(player),
            video,
            bar,
            play,
            time,
            scrub,
            mute,
            volume,
            level: 1.0,
            muted: false,
            pointed: false,
            within: false,
            bar_shown: true,
            hide_timer: None,
            wanted: true,
            resting: false,
            lost: false,
            ticking: false,
            position: 0,
            duration: 0,
            draft: None,
            shown: String::new(),
        };
        clip.sync(cx);
        clip
    }

    // Tells whether the given node is the clip or one of its controls.
    pub fn holds(&self, focused: NodeId) -> bool {
        [self.node, self.play.node, self.scrub.node, self.mute.node, self.volume.node].contains(&focused)
    }

    // Pauses the clip while the window rests and picks up again after, reopening it if its device was lost.
    pub fn rest(&mut self, cx: &mut Cx, resting: bool) {
        if resting == self.resting {
            return;
        }
        self.resting = resting;
        match (self.player, resting) {
            (Some(player), true) => player::pause(cx.ui, player),
            (Some(player), false) if self.wanted => player::play(cx.ui, player),
            (None, false) => self.reopen(cx),
            _ => {}
        }
        self.sync(cx);
    }

    // Handles playback, the bar, arrow seeks and controls, reporting the first frame and the clip's length.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ClipOut> {
        match event {
            Event::Video { video, state } if *video == self.video && self.player.is_some() => {
                return self.told(cx, *state);
            }
            Event::Frame(_) if self.ticking => return self.tick(cx),
            Event::Hover { node, on } if *node == self.stage => {
                self.pointed = *on;
                self.reveal(cx);
                return None;
            }
            Event::Timer(id) if self.hide_timer == Some(*id) => {
                self.hide_timer = None;
                if !self.keeps_bar() {
                    self.fade_bar(cx, false);
                }
                return None;
            }
            Event::Focus { node, .. } => {
                self.within = (*node).is_some_and(|node| self.holds(node));
                self.reveal(cx);
            }
            Event::Key(key) if key.down && (key.vk == VK_LEFT || key.vk == VK_RIGHT) && self.nudges(cx) => {
                self.nudge(cx, key.vk == VK_RIGHT);
                return None;
            }
            _ if activated(cx, self.node, event) => {
                self.toggle(cx);
                return None;
            }
            _ => {}
        }
        if self.play.event(cx, event).is_some() {
            self.toggle(cx);
            return None;
        }
        if self.mute.event(cx, event).is_some() {
            if self.level <= 0.0 {
                (self.level, self.muted) = (1.0, false);
            } else {
                self.muted = !self.muted;
            }
            self.loudness(cx);
            self.sync(cx);
            return None;
        }
        match self.scrub.event(cx, event) {
            Some(SliderOut::Draft(draft)) => {
                self.draft = draft.map(|ms| ms.max(0.0) as u32);
                self.sync(cx);
            }
            Some(SliderOut::Commit(ms)) => self.seek(cx, ms.max(0.0) as u32),
            None => {}
        }
        if let Some(SliderOut::Draft(Some(level)) | SliderOut::Commit(level)) = self.volume.event(cx, event) {
            (self.level, self.muted) = (level, false);
            self.loudness(cx);
            self.sync(cx);
        }
        None
    }

    // Stops the frames, closes the player and removes the clip from the page.
    pub fn close(mut self, cx: &mut Cx) {
        self.frames(cx, false);
        if let Some(player) = self.player.take() {
            player::close(cx.ui, player);
        }
        self.play.remove(cx);
        self.mute.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.stage);
        }
    }

    // Returns the volume the clip plays at, zero while muted.
    fn audible(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.level
        }
    }

    // Applies the current volume to the player.
    fn loudness(&mut self, cx: &mut Cx) {
        if let Some(player) = self.player {
            player::volume(cx.ui, player, self.audible());
        }
    }

    // Tells whether the arrow keys should seek, which is while the focus is on the clip but not on a slider.
    fn nudges(&self, cx: &mut Cx) -> bool {
        let focused = cx.scene().and_then(|scene| focus::focused(scene));
        let sliding = focused.is_some_and(|node| node == self.scrub.node || node == self.volume.node);
        !sliding && focused.is_some_and(|node| self.holds(node))
    }

    // Seeks five seconds forward or back, staying within the clip's length.
    fn nudge(&mut self, cx: &mut Cx, forward: bool) {
        if self.duration == 0 {
            return;
        }
        let at = if forward {
            self.position.saturating_add(SEEK_STEP_MS).min(self.duration)
        } else {
            self.position.saturating_sub(SEEK_STEP_MS)
        };
        self.seek(cx, at);
    }

    // Tells whether the bar must stay, which is while paused, pointed at or focused.
    fn keeps_bar(&self) -> bool {
        !self.wanted || self.pointed || self.within
    }

    // Shows the bar while it must stay, else starts the timer that fades it out.
    fn reveal(&mut self, cx: &mut Cx) {
        if self.keeps_bar() {
            self.hide_timer = None;
            self.fade_bar(cx, true);
        } else if self.bar_shown && self.hide_timer.is_none() {
            self.hide_timer = Some(cx.timer(Duration::from_millis(BAR_IDLE_MS)));
        }
    }

    // Fades the bar in or out, doing nothing when it already is.
    fn fade_bar(&mut self, cx: &mut Cx, shown: bool) {
        if shown == self.bar_shown {
            return;
        }
        self.bar_shown = shown;
        if let Some(scene) = cx.scene() {
            scene.animate(self.bar, &[(Property::Opacity, if shown { 1.0 } else { 0.0 })], css(BAR_FADE_MS));
        }
    }

    // Reports the clip's size on its first frame, and closes it when its graphics device was lost.
    fn told(&mut self, cx: &mut Cx, state: VideoState) -> Option<ClipOut> {
        match state {
            VideoState::FirstFrame { w, h } => {
                self.read(cx);
                self.sync(cx);
                Some(ClipOut::Shown { w, h })
            }
            VideoState::Failed(VideoError::DeviceLost) => {
                if let Some(player) = self.player.take() {
                    player::close(cx.ui, player);
                }
                self.lost = true;
                self.sync(cx);
                None
            }
            VideoState::Failed(_) | VideoState::Released => None,
        }
    }

    // Reads the playback position each frame, stops at the end and reports the length once it is known.
    fn tick(&mut self, cx: &mut Cx) -> Option<ClipOut> {
        let (before, wanted) = (self.duration, self.wanted);
        self.read(cx);
        if ended(self.position, self.duration) {
            self.wanted = false;
        }
        match self.duration != before || self.wanted != wanted {
            true => self.sync(cx),
            false => self.follow(cx),
        }
        (self.duration != before && self.duration > 0).then_some(ClipOut::Timed(self.duration))
    }

    // Reads the player's position and length.
    fn read(&mut self, cx: &mut Cx) {
        if let Some(player) = self.player {
            self.position = player::position_ms(cx.ui, player);
            self.duration = player::duration_ms(cx.ui, player);
        }
    }

    // Pauses or plays the clip, reopening a lost one and starting over from the end.
    fn toggle(&mut self, cx: &mut Cx) {
        if self.wanted {
            self.wanted = false;
            if let Some(player) = self.player {
                player::pause(cx.ui, player);
            }
        } else {
            self.wanted = true;
            if self.player.is_none() {
                self.reopen(cx);
            }
            if let Some(player) = self.player {
                if ended(self.position, self.duration) {
                    self.position = 0;
                    player::seek(cx.ui, player, 0);
                }
                if !self.resting {
                    player::play(cx.ui, player);
                }
            }
        }
        self.sync(cx);
    }

    // Moves the clip to the given time and drops any drag in progress.
    fn seek(&mut self, cx: &mut Cx, ms: u32) {
        self.draft = None;
        self.position = ms;
        if let Some(player) = self.player {
            player::seek(cx.ui, player, ms);
        }
        self.sync(cx);
    }

    // Opens a clip again after its device was lost, at the same place and volume, doing nothing otherwise.
    fn reopen(&mut self, cx: &mut Cx) {
        if !self.lost {
            return;
        }
        self.lost = false;
        let player = player::open(cx.ui, &self.path);
        self.video = player::video(cx.ui, player).unwrap_or_default();
        player::volume(cx.ui, player, self.audible());
        if self.position > 0 {
            player::seek(cx.ui, player, self.position);
        }
        if self.wanted && !self.resting {
            player::play(cx.ui, player);
        }
        self.player = Some(player);
        let look =
            VideoLook { video: self.video, fit: Fit::Contain, at: (0.5, 0.5), radius: Corners::all(FRAME_RADIUS) };
        if let Some(scene) = cx.scene() {
            scene.set_content(self.node, Content::Video(look));
        }
    }

    // Starts or stops asking for frames, doing nothing when already so.
    fn frames(&mut self, cx: &mut Cx, on: bool) {
        if on != self.ticking {
            self.ticking = on;
            cx.frames(on);
        }
    }

    // Asks for frames only while playing and brings every control up to date.
    fn sync(&mut self, cx: &mut Cx) {
        let ticking = self.wanted && !self.resting && self.player.is_some();
        self.frames(cx, ticking);
        self.play.set(cx, play_props(self.wanted));
        self.follow(cx);
        self.mute.set(cx, mute_props(self.audible() <= 0.0));
        let volume = SliderProps {
            min: 0.0,
            max: 1.0,
            step: 0.01,
            value: self.audible(),
            aria: Some(t("gallery.viewer.volume")),
            compact: true,
            ..SliderProps::default()
        };
        self.volume.set(cx, volume);
    }

    // Updates the time text and the seek bar for the current or dragged position.
    fn follow(&mut self, cx: &mut Cx) {
        let at = self.draft.unwrap_or(self.position);
        let text = format!("{} / {}", clock(at), clock(self.duration));
        if text != self.shown {
            let look = label(&text, sans(11.5, 500), white(0.85));
            if let Some(scene) = cx.scene() {
                scene.set_content(self.time, Content::Text(TextLook { tabular: true, ..look }));
            }
            self.shown = text;
        }
        let scrub = SliderProps {
            min: 0.0,
            max: self.duration.max(1) as f32,
            step: 1.0,
            value: self.position.min(self.duration.max(1)) as f32,
            disabled: self.duration == 0,
            aria: Some(t("gallery.viewer.seek")),
            compact: true,
            ..SliderProps::default()
        };
        self.scrub.set(cx, scrub);
        self.reveal(cx);
    }
}

// ------------ Tests ------------
// The clock reads minutes and hours, and a clip has ended once it reaches its length.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_reads_minutes_and_hours_and_a_clip_ends_at_its_length() {
        assert_eq!([clock(0), clock(59_999), clock(83_250), clock(3_725_000)], ["0:00", "0:59", "1:23", "1:02:05"]);
        assert!(ended(60_000, 60_000) && ended(60_001, 60_000));
        assert!(!ended(59_999, 60_000) && !ended(0, 0));
    }
}
