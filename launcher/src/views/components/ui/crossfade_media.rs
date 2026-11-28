// ------------ Crossfade Media ------------
// Shows a wallpaper or banner (image, looping video or the game's gradient) and fades to the next one when it changes,
// or, on a game switch, reveals it as a wave from the rail icon you clicked, with a video already moving.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use peebify_ui::event::{Event, Hit, Input, VideoId};
use peebify_ui::image::{self, Fit, ImageLook, Source};
use peebify_ui::look::{BoxLook, Clip, Content, Corners, Dim, Edges, Fill, Position, Style};
use peebify_ui::motion::Timed;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::video::{self, VideoError, VideoLook, VideoState};
use peebify_ui::{window, Curve};

use crate::backend::system::fs_util::ui_may_open;
use crate::views::app::Cx;
use crate::views::lib::custom_media::MediaSrc;
use crate::views::lib::motion::EASE_IN_OUT;

const FADE: Timed = Timed { curve: EASE_IN_OUT, ms: 600 };
const QUICK: Timed = Timed { curve: EASE_IN_OUT, ms: 200 };
const WAVE: Timed = Timed { curve: Curve { x1: 0.3, y1: 0.6, x2: 0.25, y2: 1.0 }, ms: 750 };
const HOLD: Duration = Duration::from_millis(1250);
const GIVE_UP: Duration = Duration::from_secs(4);

// ------------ The Layer Stack ------------
// Layers in drawing order, newest on top; a plain change keeps one ready layer under it, a wave keeps two.
// A change waits for a wave's reveal, or 4 s if it never gets ready; layers under a ready one go 1.25 s later.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wave {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub at: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct Layer {
    id: u32,
    src: MediaSrc,
    ready: bool,
    wave: Option<Wave>,
    instant: bool,
    settles: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Busy {
    id: u32,
    since: Instant,
    until: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Same,
    Wait(Duration),
    Push { id: u32, dropped: Vec<u32> },
}

#[derive(Clone, Debug, PartialEq)]
enum Failure {
    Reveal,
    Dropped(MediaSrc),
    Gone,
}

#[derive(Debug, Default)]
struct Stack {
    layers: Vec<Layer>,
    next: u32,
    used_wave: Option<u64>,
    busy: Option<Busy>,
    quick: bool,
}

impl Stack {
    // Pushes a hidden layer for a new source, or tells to wait while a wave still reveals.
    fn change(&mut self, src: &MediaSrc, wave: Option<Wave>, instant: bool, now: Instant) -> Step {
        let next = wave.filter(|wave| !instant && Some(wave.at) != self.used_wave);
        if let (Some(busy), None) = (self.busy, next) {
            let waiting = match busy.until {
                Some(until) => until.checked_duration_since(now).filter(|left| !left.is_zero()),
                None => (busy.since + GIVE_UP).checked_duration_since(now).filter(|left| !left.is_zero()),
            };
            if let Some(left) = waiting {
                return Step::Wait(left);
            }
            self.busy = None;
        }
        if let Some(wave) = next {
            self.used_wave = Some(wave.at);
        }
        if self.layers.last().is_some_and(|top| top.src == *src) {
            return Step::Same;
        }
        self.next = self.next.wrapping_add(1).max(1);
        let id = self.next;
        let keep = if next.is_some() { 2 } else { 1 };
        let ready: Vec<&Layer> = self.layers.iter().filter(|layer| layer.ready).collect();
        let settled = |layer: &&Layer| layer.settles.is_some_and(|at| at <= now);
        let fading = match (self.quick, ready.iter().rposition(settled)) {
            (false, _) => 0,
            (true, Some(at)) => ready.len() - at,
            (true, None) => ready.len(),
        };
        let from = ready.len().saturating_sub(keep.max(fading));
        let kept: Vec<u32> = ready[from..].iter().map(|layer| layer.id).collect();
        let dropped = self.layers.iter().map(|layer| layer.id).filter(|id| !kept.contains(id)).collect();
        self.layers.retain(|layer| kept.contains(&layer.id));
        let wave = next.filter(|_| !self.layers.is_empty());
        self.busy = wave.map(|_| Busy { id, since: now, until: None });
        self.layers.push(Layer { id, src: src.clone(), ready: false, wave, instant, settles: None });
        Step::Push { id, dropped }
    }

    // Returns the layer with the given id, if it is still in the stack.
    fn layer(&self, id: u32) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.id == id)
    }

    // Marks a layer ready and when its fade or wave ends, telling whether it was not ready yet.
    fn ready(&mut self, id: u32, now: Instant) -> bool {
        let waved = self.layer(id).is_some_and(|layer| layer.wave.is_some());
        let fade = match (waved, self.fades(id)) {
            (true, _) => Duration::from_millis(u64::from(WAVE.ms)),
            (false, true) => self.fade(),
            (false, false) => Duration::ZERO,
        };
        let Some(layer) = self.layers.iter_mut().find(|layer| layer.id == id && !layer.ready) else {
            return false;
        };
        layer.ready = true;
        layer.settles = Some(now + fade);
        if let Some(busy) = self.busy.as_mut().filter(|busy| busy.id == id) {
            busy.until = Some(now + Duration::from_millis(u64::from(WAVE.ms)));
        }
        true
    }

    // Returns how long a fade takes, shorter for a quick stack.
    fn fade(&self) -> Duration {
        let timed = if self.quick { QUICK } else { FADE };
        Duration::from_millis(u64::from(timed.ms))
    }

    // Tells whether a layer fades in, never the very first one or one made while instant.
    fn fades(&self, id: u32) -> bool {
        let first = id == 1 && self.layers.len() == 1;
        self.layer(id).is_some_and(|layer| !layer.instant && !first)
    }

    // Drops every layer under the given one and returns their ids.
    fn prune(&mut self, id: u32) -> Vec<u32> {
        let Some(at) = self.layers.iter().position(|layer| layer.id == id) else {
            return Vec::new();
        };
        self.layers.drain(..at).map(|layer| layer.id).collect()
    }

    // Records a layer's failure, which reveals it, or drops it when the caller takes failures.
    fn fail(&mut self, id: u32, taken: bool) -> Failure {
        let Some(at) = self.layers.iter().position(|layer| layer.id == id) else {
            return Failure::Gone;
        };
        if self.busy.is_some_and(|busy| busy.id == id) {
            self.busy = None;
        }
        if !taken {
            return Failure::Reveal;
        }
        Failure::Dropped(self.layers.remove(at).src)
    }

    // Tells whether the source is not yet the newest layer.
    fn pending(&self, src: &MediaSrc) -> bool {
        self.layers.last().is_none_or(|top| top.src != *src)
    }

    // Returns the source of the newest layer once it is ready.
    fn showing(&self) -> Option<&MediaSrc> {
        self.layers.last().filter(|top| top.ready).map(|top| &top.src)
    }

    // Returns the source of the newest layer, ready or not.
    fn newest(&self) -> Option<&MediaSrc> {
        self.layers.last().map(|top| &top.src)
    }
}

// ------------ The Widget ------------
// One group holds every layer so a mask goes on it; a video layer shows its first frame as a still until it plays.
// Videos play only while playing, one the device lost reopens on the next playing update, and all go with layers.

#[derive(Clone, Debug, PartialEq)]
pub struct CrossfadeProps {
    pub src: MediaSrc,
    pub playing: bool,
    pub instant: bool,
    pub wave: Option<Wave>,
    pub mask: Option<Fill>,
    pub takes_failures: bool,
    pub at: Option<(f32, f32)>,
    pub quick: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MediaOut {
    Ready,
    Failed(MediaSrc),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Due {
    Retry,
    Prune(u32),
    Ready(u32),
    Fail(u32),
}

struct Shown {
    id: u32,
    node: NodeId,
    media: Option<NodeId>,
    still: Option<NodeId>,
    video: Option<(VideoId, PathBuf)>,
    lost: bool,
}

pub struct CrossfadeMedia {
    pub node: NodeId,
    stack: Stack,
    shown: Vec<Shown>,
    timers: Vec<(u32, Due)>,
    props: CrossfadeProps,
}

impl CrossfadeMedia {
    // Plants the group that holds the layers and starts showing the first source.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: CrossfadeProps) -> CrossfadeMedia {
        let mut media = CrossfadeMedia {
            node: parent,
            stack: Stack { quick: props.quick, ..Stack::default() },
            shown: Vec::new(),
            timers: Vec::new(),
            props: props.clone(),
        };
        let Some(scene) = cx.scene() else {
            return media;
        };
        media.node = scene.add(parent, Content::Group);
        scene.set_style(media.node, filled());
        scene.set_input(media.node, Input { hit: Hit::None, ..Input::default() });
        scene.set_clip(media.node, props.mask.clone().map_or(Clip::None, Clip::Mask));
        media.follow(cx);
        media
    }

    // Applies new props, updating the mask, playback and the source shown.
    pub fn set(&mut self, cx: &mut Cx, props: CrossfadeProps) {
        let old = std::mem::replace(&mut self.props, props);
        self.stack.quick = self.props.quick;
        if old.mask != self.props.mask {
            let clip = self.props.mask.clone().map_or(Clip::None, Clip::Mask);
            if let Some(scene) = cx.scene() {
                scene.set_clip(self.node, clip);
            }
        }
        if old.playing != self.props.playing {
            self.steer(cx);
        }
        if self.props.playing {
            self.reopen_lost(cx);
        }
        if old.src != self.props.src {
            self.follow(cx);
        }
    }

    // Handles image, video and timer events, returning Ready or a failure the caller takes.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<MediaOut> {
        match event {
            Event::Image { node, ok } => {
                if let Some(shown) = self.shown.iter().find(|shown| shown.still == Some(*node)) {
                    let id = shown.id;
                    return ok.then(|| self.reveal(cx, id)).flatten();
                }
                let id = self.shown.iter().find(|shown| shown.media == Some(*node))?.id;
                if *ok {
                    self.reveal(cx, id)
                } else {
                    self.fail(cx, id)
                }
            }
            Event::Video { video, state } => {
                let at = self.shown.iter().position(|shown| shown.video.as_ref().is_some_and(|(id, _)| id == video))?;
                let id = self.shown[at].id;
                match state {
                    VideoState::FirstFrame { .. } => {
                        self.shown[at].lost = false;
                        if let (Some(still), Some(scene)) = (self.shown[at].still.take(), cx.scene()) {
                            scene.remove(still);
                        }
                        self.reveal(cx, id)
                    }
                    VideoState::Failed(VideoError::DeviceLost) => {
                        self.shown[at].lost = true;
                        None
                    }
                    VideoState::Failed(_) => self.fail(cx, id),
                    VideoState::Released => None,
                }
            }
            Event::Timer(timer) => {
                let at = self.timers.iter().position(|(kept, _)| kept == timer)?;
                match self.timers.remove(at).1 {
                    Due::Retry => {
                        self.follow(cx);
                        None
                    }
                    Due::Prune(id) => {
                        self.prune(cx, id);
                        None
                    }
                    Due::Ready(id) => self.reveal(cx, id),
                    Due::Fail(id) => self.fail(cx, id),
                }
            }
            _ => None,
        }
    }

    // Returns the source now fully showing, if any.
    pub fn showing(&self) -> Option<&MediaSrc> {
        self.stack.showing()
    }

    // Returns the newest source asked for, even while it still loads.
    pub fn newest(&self) -> Option<&MediaSrc> {
        self.stack.newest()
    }

    // Releases every video and removes the widget.
    pub fn remove(self, cx: &mut Cx) {
        for shown in &self.shown {
            if let Some((video, _)) = &shown.video {
                video::release(cx.ui, *video);
            }
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // ------------ Following The Source ------------

    // Moves the stack to the current source, retrying later when a wave still holds it.
    fn follow(&mut self, cx: &mut Cx) {
        let props = self.props.clone();
        match self.stack.change(&props.src, props.wave, props.instant, cx.now) {
            Step::Same => {}
            Step::Wait(left) => {
                self.timers.retain(|(_, due)| *due != Due::Retry);
                let timer = cx.timer(left);
                self.timers.push((timer, Due::Retry));
            }
            Step::Push { id, dropped } => {
                self.drop_layers(cx, &dropped);
                if self.plant_layer(cx, id, &props) && props.quick {
                    self.reveal(cx, id);
                }
            }
        }
    }

    // Plants a layer's media, telling whether its picture is already decoded and allowed.
    fn plant_layer(&mut self, cx: &mut Cx, id: u32, props: &CrossfadeProps) -> bool {
        let wave = self.stack.layer(id).and_then(|layer| layer.wave);
        let video = match &props.src {
            MediaSrc::Video(path) if ui_may_open(path) => {
                let video = open(cx, path, props.playing);
                (video != VideoId::default()).then(|| (video, path.clone()))
            }
            _ => None,
        };
        let refused = match &props.src {
            MediaSrc::Video(_) => video.is_none(),
            MediaSrc::Image(Source::File(path) | Source::Frame { path, .. }) => !ui_may_open(path),
            _ => false,
        };
        let content = match (&props.src, &video) {
            _ if refused => None,
            (MediaSrc::Image(source), _) => Some(Content::Image(cover(source.clone(), props.at))),
            (MediaSrc::Video(_), Some((video, _))) => Some(Content::Video(covering(*video, props.at))),
            _ => None,
        };
        let still = match (&props.src, &video, wave) {
            (MediaSrc::Video(path), Some(_), None) => {
                Some(cover(Source::Frame { path: path.clone(), at_ms: 0 }, props.at))
            }
            _ => None,
        };
        let scale = window::scale(cx.ui, cx.window);
        let painted = match (&props.src, &content, &still) {
            (MediaSrc::Gradient { .. }, _, _) => true,
            (_, _, Some(still)) => image::ready(still, scale),
            (_, Some(Content::Image(look)), None) => image::ready(look, scale),
            _ => false,
        };
        let at_once = painted && wave.is_none() && !self.stack.fades(id);
        let Some(scene) = cx.scene() else {
            return false;
        };
        let node = scene.add(self.node, Content::Group);
        scene.set_style(node, filled());
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
        match wave {
            Some(wave) => scene.set_clip(node, Clip::Circle { x: wave.x, y: wave.y, r: 0.0 }),
            None => scene.set(node, Property::Opacity, if at_once { 1.0 } else { 0.0 }),
        }
        let still = still.map(|still| layer_media(scene, node, Content::Image(still)));
        let media = content.map(|content| layer_media(scene, node, content));
        if let MediaSrc::Gradient { wash, glow } = &props.src {
            for fill in [wash, glow] {
                layer_media(scene, node, Content::Box(BoxLook { fill: fill.clone(), ..BoxLook::default() }));
            }
        }
        self.shown.push(Shown { id, node, media, still, video, lost: false });
        let due = match &props.src {
            _ if refused => Some(Due::Fail(id)),
            MediaSrc::Gradient { .. } => Some(Due::Ready(id)),
            _ => None,
        };
        if let Some(due) = due {
            let timer = cx.timer(Duration::ZERO);
            self.timers.push((timer, due));
        }
        painted && !refused
    }

    // ------------ Ready, Failed And Pruned ------------

    // Fades or waves a ready layer in, schedules pruning what is under it and moves on if needed.
    fn reveal(&mut self, cx: &mut Cx, id: u32) -> Option<MediaOut> {
        if !self.stack.ready(id, cx.now) {
            return None;
        }
        let layer = self.stack.layer(id)?.clone();
        let fades = self.stack.fades(id);
        let node = self.shown.iter().find(|shown| shown.id == id)?.node;
        if let Some(scene) = cx.scene() {
            match layer.wave {
                Some(wave) => scene.animate(node, &[(Property::ClipRadius, wave.r)], WAVE),
                None if fades => {
                    let timed = if self.props.quick { QUICK } else { FADE };
                    scene.animate(node, &[(Property::Opacity, 1.0)], timed);
                }
                None => scene.set(node, Property::Opacity, 1.0),
            }
        }
        let timer = cx.timer(HOLD);
        self.timers.push((timer, Due::Prune(id)));
        if self.stack.pending(&self.props.src) {
            self.follow(cx);
        }
        Some(MediaOut::Ready)
    }

    // Logs a load failure and reveals the layer, or drops it and reports the failed source.
    fn fail(&mut self, cx: &mut Cx, id: u32) -> Option<MediaOut> {
        if let Some(layer) = self.stack.layer(id) {
            log::warn!("[media] failed to load {}", named(&layer.src));
        }
        match self.stack.fail(id, self.props.takes_failures) {
            Failure::Gone => None,
            Failure::Reveal => self.reveal(cx, id),
            Failure::Dropped(src) => {
                self.drop_layers(cx, &[id]);
                Some(MediaOut::Failed(src))
            }
        }
    }

    // Removes the layers under a settled one and lifts its wave clip.
    fn prune(&mut self, cx: &mut Cx, id: u32) {
        let dropped = self.stack.prune(id);
        self.drop_layers(cx, &dropped);
        let node = self.shown.iter().find(|shown| shown.id == id).map(|shown| shown.node);
        if let (Some(node), Some(scene)) = (node, cx.scene()) {
            scene.set_clip(node, Clip::None);
        }
    }

    // Removes the given layers with their timers and releases their videos.
    fn drop_layers(&mut self, cx: &mut Cx, ids: &[u32]) {
        let (gone, kept): (Vec<Shown>, Vec<Shown>) = self.shown.drain(..).partition(|shown| ids.contains(&shown.id));
        self.shown = kept;
        self.timers
            .retain(|(_, due)| !matches!(due, Due::Prune(id) | Due::Ready(id) | Due::Fail(id) if ids.contains(id)));
        for shown in gone {
            if let Some(scene) = cx.scene() {
                scene.remove(shown.node);
            }
            if let Some((video, _)) = shown.video {
                video::release(cx.ui, video);
            }
        }
    }

    // ------------ Playing ------------

    // Plays or pauses every video to match the playing prop.
    fn steer(&mut self, cx: &mut Cx) {
        for (video, _) in self.shown.iter().filter_map(|shown| shown.video.as_ref()) {
            if self.props.playing {
                video::play(cx.ui, *video);
            } else {
                video::pause(cx.ui, *video);
            }
        }
    }

    // Opens again every video the graphics device lost and puts it in its layer.
    fn reopen_lost(&mut self, cx: &mut Cx) {
        let playing = self.props.playing;
        for at in 0..self.shown.len() {
            let (true, Some((old, path))) = (self.shown[at].lost, self.shown[at].video.clone()) else {
                continue;
            };
            let video = open(cx, &path, playing);
            if video == VideoId::default() {
                continue;
            }
            let point = self.props.at;
            if let (Some(scene), Some(media)) = (cx.scene(), self.shown[at].media) {
                scene.set_content(media, Content::Video(covering(video, point)));
            }
            video::release(cx.ui, old);
            (self.shown[at].video, self.shown[at].lost) = (Some((video, path)), false);
        }
    }
}

// Opens a video and starts it when it should be playing.
fn open(cx: &mut Cx, path: &Path, playing: bool) -> VideoId {
    let video = video::open(cx.ui, path);
    if playing {
        video::play(cx.ui, video);
    }
    video
}

// Returns an image look that covers the box at the given focus point.
fn cover(source: Source, at: Option<(f32, f32)>) -> ImageLook {
    ImageLook { fit: Fit::Cover, at: at.unwrap_or((0.5, 0.5)), ..ImageLook::of(source) }
}

// Returns a video look that covers the box at the given focus point.
fn covering(video: VideoId, at: Option<(f32, f32)>) -> VideoLook {
    VideoLook { video, fit: Fit::Cover, at: at.unwrap_or((0.5, 0.5)), radius: Corners::default() }
}

// Names a source for the log: its path, key or the gradient.
fn named(src: &MediaSrc) -> String {
    match src {
        MediaSrc::Image(Source::File(path) | Source::Frame { path, .. }) | MediaSrc::Video(path) => {
            path.display().to_string()
        }
        MediaSrc::Image(Source::Embedded { key, .. }) => key.to_string(),
        MediaSrc::Image(Source::Bytes { key, .. }) => format!("downloaded image {key:x}"),
        MediaSrc::Gradient { .. } => "the gradient".to_string(),
    }
}

// Returns a style that fills its parent from edge to edge.
fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Adds media to a layer, filling it and letting presses through.
fn layer_media(scene: &mut Scene, layer: NodeId, content: Content) -> NodeId {
    let node = scene.add(layer, content);
    scene.set_style(node, filled());
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    node
}

// ------------ Tests ------------
// How the layer stack shows, keeps, waits for waves, prunes and fails layers, plain and quick.
// Nothing under a wave goes before its circle has passed the farthest corner.

#[cfg(test)]
mod tests {
    use super::*;

    fn src(key: &'static str) -> MediaSrc {
        MediaSrc::Image(Source::Embedded { key, bytes: &[] })
    }

    fn wave(at: u64) -> Option<Wave> {
        Some(Wave { x: 30.0, y: 140.0, r: 1600.0, at })
    }

    fn pushed(step: Step) -> (u32, Vec<u32>) {
        match step {
            Step::Push { id, dropped } => (id, dropped),
            other => panic!("expected a push, got {other:?}"),
        }
    }

    fn ids(stack: &Stack) -> Vec<u32> {
        stack.layers.iter().map(|layer| layer.id).collect()
    }

    #[test]
    fn the_first_layer_shows_at_once_and_later_ones_fade_over_one_ready_layer() {
        let (mut stack, now) = (Stack::default(), Instant::now());
        assert_eq!(pushed(stack.change(&src("a"), wave(1), false, now)), (1, vec![]));
        assert_eq!(stack.layer(1).map(|layer| layer.wave), Some(None));
        assert!(!stack.fades(1));
        assert!(stack.ready(1, now) && !stack.ready(1, now));
        assert_eq!(stack.change(&src("a"), None, false, now), Step::Same);
        assert_eq!(pushed(stack.change(&src("b"), None, false, now)), (2, vec![]));
        assert!(stack.fades(2));
        assert_eq!(pushed(stack.change(&src("c"), None, false, now)), (3, vec![2]));
        assert_eq!(ids(&stack), [1, 3]);
        assert_eq!(pushed(stack.change(&src("d"), None, true, now)), (4, vec![3]));
        assert!(!stack.fades(4));
    }

    #[test]
    fn a_wave_keeps_two_ready_layers_and_is_used_once() {
        let (mut stack, now) = (Stack::default(), Instant::now());
        for (id, key) in [(1, "a"), (2, "b")] {
            pushed(stack.change(&src(key), None, false, now));
            stack.ready(id, now);
        }
        assert_eq!(ids(&stack), [1, 2]);
        assert_eq!(pushed(stack.change(&src("c"), wave(7), false, now)), (3, vec![]));
        assert_eq!(stack.layer(3).and_then(|layer| layer.wave), wave(7));
        assert!(stack.ready(3, now));
        let later = now + Duration::from_secs(1);
        assert_eq!(pushed(stack.change(&src("d"), wave(7), false, later)), (4, vec![1, 2]));
        assert_eq!(stack.layer(4).and_then(|layer| layer.wave), None);
        let mut quiet = Stack::default();
        pushed(quiet.change(&src("a"), None, false, now));
        quiet.ready(1, now);
        assert_eq!(pushed(quiet.change(&src("b"), wave(9), true, now)), (2, vec![]));
        assert_eq!((quiet.layer(2).and_then(|layer| layer.wave), quiet.used_wave), (None, None));
    }

    #[test]
    fn a_change_during_a_wave_waits_for_its_reveal_or_gives_up_after_four_seconds() {
        let (mut stack, now) = (Stack::default(), Instant::now());
        pushed(stack.change(&src("a"), None, false, now));
        stack.ready(1, now);
        pushed(stack.change(&src("b"), wave(1), false, now));
        assert_eq!(
            stack.change(&src("c"), None, false, now + Duration::from_secs(1)),
            Step::Wait(Duration::from_secs(3))
        );
        let stuck = now + GIVE_UP;
        assert_eq!(pushed(stack.change(&src("c"), None, false, stuck)), (3, vec![2]));
        let mut waved = Stack::default();
        pushed(waved.change(&src("a"), None, false, now));
        waved.ready(1, now);
        pushed(waved.change(&src("b"), wave(2), false, now));
        waved.ready(2, now);
        let soon = now + Duration::from_millis(500);
        assert_eq!(waved.change(&src("c"), None, false, soon), Step::Wait(Duration::from_millis(250)));
        assert!(waved.pending(&src("c")) && !waved.pending(&src("b")));
        let after = now + Duration::from_millis(750);
        assert_eq!(pushed(waved.change(&src("c"), None, false, after)), (3, vec![1]));
        assert_eq!(pushed(waved.change(&src("d"), wave(3), false, after)), (4, vec![3]));
        assert_eq!(waved.layer(4).and_then(|layer| layer.wave), wave(3));
    }

    #[test]
    fn nothing_under_a_wave_goes_before_its_circle_has_passed_the_farthest_corner() {
        let reveal = Duration::from_millis(u64::from(WAVE.ms));
        assert!(HOLD >= reveal + Duration::from_millis(250) && WAVE.curve.y(1.0) == 1.0);
        let (mut stack, now) = (Stack::default(), Instant::now());
        pushed(stack.change(&src("a"), None, false, now));
        stack.ready(1, now);
        pushed(stack.change(&src("b"), wave(1), false, now));
        let ready = now + Duration::from_millis(40);
        stack.ready(2, ready);
        for ms in [0, 375, 700, 749] {
            let at = ready + Duration::from_millis(ms);
            assert_eq!(stack.change(&src("c"), None, false, at), Step::Wait(reveal - Duration::from_millis(ms)));
            assert_eq!(ids(&stack), [1, 2]);
        }
        assert_eq!(pushed(stack.change(&src("c"), None, false, ready + reveal)), (3, vec![1]));
    }

    #[test]
    fn a_ready_layer_prunes_what_is_under_it_and_failures_reveal_or_drop() {
        let (mut stack, now) = (Stack::default(), Instant::now());
        for (id, key) in [(1, "a"), (2, "b")] {
            pushed(stack.change(&src(key), None, false, now));
            stack.ready(id, now);
        }
        pushed(stack.change(&src("c"), wave(4), false, now));
        assert_eq!(stack.prune(2), vec![1]);
        assert_eq!(stack.prune(2), Vec::<u32>::new());
        assert_eq!(stack.prune(9), Vec::<u32>::new());
        assert_eq!(stack.fail(3, true), Failure::Dropped(src("c")));
        assert!(stack.busy.is_none() && ids(&stack) == [2]);
        assert_eq!(stack.fail(3, true), Failure::Gone);
        pushed(stack.change(&src("d"), None, false, now));
        assert_eq!(stack.fail(4, false), Failure::Reveal);
        assert!(stack.ready(4, now));
        assert_eq!(stack.prune(4), vec![2]);
        assert_eq!(ids(&stack), [4]);
    }

    #[test]
    fn a_quick_stack_keeps_what_still_fades_under_a_new_layer_and_drops_what_never_showed() {
        let (mut stack, now) = (Stack { quick: true, ..Stack::default() }, Instant::now());
        pushed(stack.change(&src("a"), None, false, now));
        stack.ready(1, now);
        pushed(stack.change(&src("b"), None, false, now));
        stack.ready(2, now);
        let mid = now + Duration::from_millis(50);
        assert_eq!(pushed(stack.change(&src("c"), None, false, mid)), (3, vec![]));
        assert_eq!(ids(&stack), [1, 2, 3]);
        stack.ready(3, mid);
        let after = mid + Duration::from_millis(u64::from(QUICK.ms));
        assert_eq!(pushed(stack.change(&src("d"), None, false, after)), (4, vec![1, 2]));
        assert_eq!(stack.showing(), None);
        stack.ready(4, after);
        assert_eq!(stack.showing(), Some(&src("d")));
        pushed(stack.change(&src("e"), None, false, after));
        assert_eq!(pushed(stack.change(&src("f"), None, false, after)), (6, vec![5]));
        assert_eq!(ids(&stack), [3, 4, 6]);
    }
}
