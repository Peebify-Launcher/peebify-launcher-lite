// ------------ Mod Detail ------------
// One GameBanana mod's page inside Browse: its name, byline and stats, its pictures with a full-size viewer, its
// description, and its files, each with Install, Update, Cancel or Installed.

use std::collections::HashSet;

use peebify_ui::event::Event;
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Property};
use peebify_ui::text::LineHeight;
use peebify_ui::Color;

use super::browse_mods::{line, margin_top, seeded_profile, shrinking, stat, Arrival, Inbox, Seed, WRAPS};
use super::lightbox::{glyph_style, GlyphButton, GlyphLook, Hero, Lightbox, LightboxOut, LightboxProps};
use super::lightbox::{warm_picture, Pictures, Strip};
use super::mod_progress_row::ModProgressRow;
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement};
use crate::views::components::ui::{flow, label, Icon, Ink};
use crate::views::data::games::{game, GameId};
use crate::views::lib::format::{fmt_bytes, fmt_compact, fmt_relative_days};
use crate::views::lib::gamebanana::{
    cancel_game_banana_install, game_banana_mod_profile, install_game_banana_mod, install_label,
    update_game_banana_mod, GameBananaFile, GameBananaProfile, InstallRequest, ModInstall,
};
use crate::views::lib::hooks::{self, now_ms};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{ARROW_LEFT, EXTERNAL_LINK, EYE, HEART};
use crate::views::lib::ipc::open_external;
use crate::views::lib::ipc_mods::{ModEntry, ModSourceKind};
use crate::views::store::mods_store::{self, active_install_for, mod_install_key};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::Changed;
use crate::views::theme::{self, white, RADIUS_TILE};
use file_rows::{files_kind, Files, Pressed, RowLook};

mod file_rows;

const WIDEST: f32 = 980.0;
const INSTALL_PERCENT: f64 = 90.0;
const EMERALD: Color = Color { a: 0.8, ..theme::EMERALD_300 };
const BACK: GlyphLook = GlyphLook {
    icon: Icon { shape: ARROW_LEFT, size: 18.0, spin: false },
    pad: 6.0,
    radius: RADIUS_TILE,
    fill: white(0.0),
    hover_fill: white(0.08),
    ink: Ink { rest: white(0.6), hover: white(1.0) },
};

// ------------ What The Page Shows ------------
// The page starts from what the list knew and fills in once the full page arrives.
// A file's button installs it, or updates an older copy of the same file family already installed.

// Returns the byline joining the submitter, category, version and last update that are known.
pub fn subline(profile: &GameBananaProfile, now: f64) -> String {
    let version = profile.version.as_deref().filter(|v| !v.is_empty()).map(|v| format!("v{v}"));
    let when = Some(fmt_relative_days(profile.updated_at, now));
    let parts = [profile.submitter.clone(), profile.category.clone(), version, when];
    parts.into_iter().flatten().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
}

// Tells whether the likes and views should show, once non-zero or the page has loaded.
pub fn stats_known(profile: &GameBananaProfile, loading: bool) -> bool {
    profile.likes > 0.0 || profile.views > 0.0 || (!loading && profile.files_error.is_none())
}

// Returns a file's size and version line, empty when neither is known.
pub fn file_meta(file: &GameBananaFile) -> String {
    let size = (file.size_bytes > 0.0).then(|| fmt_bytes(file.size_bytes));
    let version = file.version.as_deref().filter(|v| !v.is_empty()).map(|v| format!("v{v}"));
    [size, version].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledCopy {
    pub mod_id: String,
    pub file_id: Option<i64>,
}

// Returns the installed copy of an older file in the same family, which this file would update.
pub fn older_copy(files: &[GameBananaFile], copies: &[InstalledCopy], file: &GameBananaFile) -> Option<InstalledCopy> {
    let (family, added) = (file.family.as_deref()?, file.date_added?);
    copies
        .iter()
        .find(|copy| {
            let old = files.iter().find(|old| Some(old.id) == copy.file_id);
            old.is_some_and(|old| {
                old.id != file.id
                    && old.family.as_deref() == Some(family)
                    && old.date_added.is_some_and(|at| at < added)
            })
        })
        .cloned()
}

// Tells whether an installed copy comes from a file the page no longer lists.
pub fn other_file_installed(files: &[GameBananaFile], copies: &[InstalledCopy]) -> bool {
    copies.iter().filter_map(|copy| copy.file_id).any(|id| !files.iter().any(|file| file.id == id))
}

#[derive(Clone, Debug, PartialEq)]
pub enum ControlKind {
    Installed,
    Installing,
    Cancel { cancelling: bool },
    Install { update: bool, disabled: bool },
}

pub struct Situation {
    pub installed: bool,
    pub mine: bool,
    pub started: bool,
    pub cancelling: bool,
    pub update: bool,
    pub installable: bool,
    pub busy: bool,
}

// Returns which button or status a file's row shows for its install situation.
pub fn control_for(s: &Situation) -> ControlKind {
    match (s.installed, s.mine, s.started) {
        (true, _, _) => ControlKind::Installed,
        (false, true, true) => ControlKind::Installing,
        (false, true, false) => ControlKind::Cancel { cancelling: s.cancelling },
        (false, false, _) => ControlKind::Install { update: s.update, disabled: !s.installable || s.busy },
    }
}

// Returns the installed copies of this mod for the game, empty when another game's mods are loaded.
fn copies_of(cx: &Cx, id: GameId, mod_id: i64) -> Vec<InstalledCopy> {
    let store = &cx.stores.mods;
    if store.loaded_game.as_deref() != Some(id.as_str()) {
        return Vec::new();
    }
    let ours = |entry: &&ModEntry| {
        entry.source.kind == ModSourceKind::Gamebanana && entry.source.gb_mod_id.map(|at| at as i64) == Some(mod_id)
    };
    let copy = |entry: &ModEntry| InstalledCopy {
        mod_id: entry.mod_id.clone(),
        file_id: entry.source.gb_file_id.map(|at| at as i64),
    };
    store.mods.iter().filter(ours).map(copy).collect()
}

// ------------ Kept State ------------
// What the page knows: the mod's page, whether it is still loading, the picked picture and the install outcomes.

#[derive(Default)]
pub struct DetailState {
    pub profile: GameBananaProfile,
    pub loading: bool,
    pub hero: usize,
    pub installed: HashSet<i64>,
    pub install_error: Option<(i64, String)>,
    pub cancelling: bool,
    asked: u64,
    version: u64,
}

impl DetailState {
    // Starts the page state from what the list card knew, marked as loading.
    pub fn seeded(seed: Seed) -> DetailState {
        DetailState { profile: seeded_profile(seed), loading: true, ..DetailState::default() }
    }

    // Returns the picked picture's index, or the first when it is out of range.
    fn hero_at(&self) -> usize {
        (self.hero < self.profile.images.len()).then_some(self.hero).unwrap_or_default()
    }
}

pub enum Done {
    Profile { asked: u64, profile: Option<GameBananaProfile>, retry: bool },
    Installed { file_id: i64, outcome: ModInstall },
    Updated { file_id: i64, old_file: Option<i64>, ok: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailOut {
    Back,
    Took,
}

// ------------ The Page ------------
// A column at most 980 px wide in the middle: the header, the hero with its thumbnails, the tagline and
// description, then Downloads with the install progress and the files.

pub struct Owner {
    pub game: GameId,
    pub token: u64,
    pub inbox: Inbox,
}

pub struct ModDetail {
    pub node: NodeId,
    owner: Owner,
    state: DetailState,
    back: GlyphButton,
    title: Hint,
    title_text: NodeId,
    subline: NodeId,
    side: NodeId,
    head_drawn: Option<(String, String)>,
    stats: Option<(Option<NodeId>, (bool, u64, u64))>,
    external: Option<IconButton>,
    gallery_slot: NodeId,
    gallery: Option<NodeId>,
    hero: Option<Hero>,
    strip: Option<Strip>,
    texts: NodeId,
    words: Vec<NodeId>,
    texts_drawn: Option<u64>,
    progress: ModProgressRow,
    files_slot: NodeId,
    files: Option<Files>,
    lightbox: Option<Lightbox>,
}

// Tells whether an event should still reach the page while the viewer is open.
fn beneath(event: &Event) -> bool {
    matches!(event, Event::Frame(_) | Event::Focus { .. } | Event::Timer(_) | Event::Image { .. } | Event::Sized { .. })
}

// Returns a plain column style.
fn column() -> Style {
    Style { direction: Direction::Column, ..flow() }
}

// Returns margins with only the given space below.
fn bottom(px: f32) -> Edges<Dim> {
    Edges { bottom: Dim::Px(px), ..Edges::all(Dim::Px(0.0)) }
}

impl ModDetail {
    // Builds the page with its header, gallery, words, install progress and files slots.
    pub fn plant(cx: &mut Cx, at: NodeId, owner: Owner, state: DetailState, pictures: &mut Pictures) -> Option<Self> {
        let game = owner.game;
        let scene = cx.scene()?;
        let node = scene.add(at, Content::Group);
        let size = (Dim::Pct(100.0), Dim::Auto);
        let max = (Dim::Px(WIDEST), Dim::Auto);
        scene.set_style(node, Style { size, max, align_self: Some(Align::Center), ..column() });
        let header = scene.add(node, Content::Group);
        scene.set_style(header, Style { align: Align::Start, gap: (12.0, 0.0), margin: bottom(16.0), ..flow() });
        let back = GlyphButton::plant(scene, header, BACK, &t("mods.browse.backToList"));
        scene.set_style(back.node, Style { margin: margin_top(2.0), ..glyph_style(BACK) });
        let heading = scene.add(header, Content::Group);
        scene.set_style(heading, Style { direction: Direction::Column, grow: 1.0, ..shrinking() });
        let title = Hint::plant(cx, heading, HintProps::default());
        let scene = cx.scene()?;
        scene.set_style(title.node, shrinking());
        let mut name = line("", 18.0, 600, white(1.0));
        name.font = theme::display(18.0, 600);
        let title_text = scene.add(title.node, Content::Text(name));
        scene.set_style(title_text, Style { grow: 1.0, ..shrinking() });
        let subline = scene.add(heading, Content::Text(line("", 12.5, 400, white(0.5))));
        scene.set_style(subline, Style { margin: margin_top(2.0), ..shrinking() });
        let side = scene.add(header, Content::Group);
        scene.set_style(side, Style { align: Align::Center, gap: (12.0, 0.0), shrink: 0.0, ..flow() });
        let gallery_slot = scene.add(node, Content::Group);
        scene.set_style(gallery_slot, column());
        let texts = scene.add(node, Content::Group);
        scene.set_style(texts, column());
        let mut heading = label(&t("common.downloads"), theme::sans(12.0, 600), white(0.4));
        (heading.upper, heading.tracking_em) = (true, 0.07);
        let downloads = scene.add(node, Content::Text(heading));
        scene.set_style(downloads, Style { margin: bottom(10.0), ..flow() });
        let progress = ModProgressRow::plant(cx, node, game.as_str());
        let scene = cx.scene()?;
        let files_slot = scene.add(node, Content::Group);
        scene.set_style(files_slot, column());
        let mut detail = ModDetail {
            node,
            owner,
            state,
            back,
            title,
            title_text,
            subline,
            side,
            head_drawn: None,
            stats: None,
            external: None,
            gallery_slot,
            gallery: None,
            hero: None,
            strip: None,
            texts,
            words: Vec::new(),
            texts_drawn: None,
            progress,
            files_slot,
            files: None,
            lightbox: None,
        };
        detail.update(cx, pictures);
        Some(detail)
    }

    // Asks for the mod's full page, clearing the old error first when retrying.
    pub fn load(&mut self, cx: &mut Cx, retry: bool) {
        self.state.asked += 1;
        self.state.loading = true;
        if retry {
            self.state.profile.files_error = None;
        }
        let (inbox, token, asked) = (self.owner.inbox.clone(), self.owner.token, self.state.asked);
        game_banana_mod_profile(cx, self.state.profile.id, move |cx, _, profile| {
            inbox.post(cx, Arrival::Detail { token, done: Done::Profile { asked, profile, retry } });
        });
    }

    // Takes the full page or an install outcome, ignoring page answers from an older request.
    pub fn arrived(&mut self, done: Done) {
        let state = &mut self.state;
        match done {
            Done::Profile { asked, .. } if asked != state.asked => {}
            Done::Profile { profile, retry, .. } => {
                state.loading = false;
                state.version += 1;
                match profile {
                    Some(full) => state.profile = full,
                    None => {
                        let key = if retry { "mods.browse.noAnswer" } else { "mods.browse.loadFailed" };
                        state.profile.files_error = Some(t(key));
                    }
                }
            }
            Done::Installed { file_id, outcome } => match outcome {
                ModInstall::Installed { .. } => {
                    state.installed.insert(file_id);
                }
                ModInstall::Failed(text) if !text.is_empty() => state.install_error = Some((file_id, text)),
                ModInstall::Failed(_) | ModInstall::Cancelled => {}
            },
            Done::Updated { file_id, old_file, ok: true } => {
                if let Some(old) = old_file {
                    state.installed.remove(&old);
                }
                state.installed.insert(file_id);
            }
            Done::Updated { .. } => {}
        }
    }

    // Redraws the header, pictures, words, progress, files and the open viewer.
    pub fn update(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        self.draw_header(cx);
        self.draw_gallery(cx, pictures);
        self.draw_texts(cx);
        self.progress.update(cx, self.owner.game.as_str());
        self.draw_files(cx);
        if let Some(props) = self.lightbox.as_ref().and_then(|_| self.viewer_props(cx, pictures, true)) {
            if let Some(lightbox) = self.lightbox.as_mut() {
                lightbox.set(cx, props);
            }
        }
    }

    // Handles the viewer, back, the GameBanana link, pictures, progress and file buttons.
    pub fn event(&mut self, cx: &mut Cx, event: &Event, pictures: &mut Pictures) -> Option<DetailOut> {
        if let Some(lightbox) = self.lightbox.as_mut() {
            let out = lightbox.event(cx, event);
            match out {
                Some(LightboxOut::Close) => lightbox.close(cx),
                Some(LightboxOut::Step(at)) => self.show(cx, at, pictures),
                Some(LightboxOut::Gone) => self.lightbox = None,
                None if !beneath(event) => return None,
                None => {}
            }
            if out.is_some() {
                return Some(DetailOut::Took);
            }
        }
        if self.back.event(cx, event).is_some() {
            return Some(DetailOut::Back);
        }
        if self.title.event(cx, event) {
            return Some(DetailOut::Took);
        }
        if self.external.as_mut().and_then(|button| button.event(cx, event)).is_some() {
            if let Some(url) = self.state.profile.profile_url.clone() {
                open_external(cx, &url);
            }
            return Some(DetailOut::Took);
        }
        if let Some(open) = self.hero.as_mut().and_then(|hero| hero.event(cx, event)) {
            if open {
                self.open_viewer(cx, pictures);
            }
            return Some(DetailOut::Took);
        }
        if let Some(at) = self.strip.as_mut().and_then(|strip| strip.event(cx, event)) {
            self.show(cx, at, pictures);
            return Some(DetailOut::Took);
        }
        if self.progress.event(cx, event) {
            return Some(DetailOut::Took);
        }
        let pressed = self.files.as_mut().and_then(|files| files.event(cx, event))?;
        match pressed {
            Pressed::Retry => {
                self.load(cx, true);
                self.draw_files(cx);
            }
            Pressed::File(file_id) => self.pressed(cx, file_id),
        }
        Some(DetailOut::Took)
    }

    // Takes the page, its viewer and its tooltips out of the scene.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(lightbox) = self.lightbox {
            lightbox.remove(cx);
        }
        self.title.remove(cx);
        if let Some(external) = self.external {
            external.remove(cx);
        }
        if let Some(files) = self.files {
            files.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // ------------ The Header ------------
    // The back arrow, the name (its full text on hover) and byline, the likes and views once known, and the link to
    // the mod on GameBanana.

    // Draws the name, byline, stats and the GameBanana link, redrawing only what changed.
    fn draw_header(&mut self, cx: &mut Cx) {
        let now = hooks::now(cx.ui);
        let profile = &self.state.profile;
        let head = (profile.name.clone(), subline(profile, now));
        let known = stats_known(profile, self.state.loading);
        let stats = (known, profile.likes.to_bits(), profile.views.to_bits());
        let (likes, views) = (fmt_compact(profile.likes), fmt_compact(profile.views));
        let linked = profile.profile_url.is_some();
        if self.head_drawn.as_ref() != Some(&head) {
            let tip = HintProps { tip: Some(head.0.clone()), placement: Placement::Bottom, wrap: None };
            self.title.set(cx, tip);
            if let Some(scene) = cx.scene() {
                let mut name = line(&head.0, 18.0, 600, white(1.0));
                name.font = theme::display(18.0, 600);
                scene.set_content(self.title_text, Content::Text(name));
                scene.set_content(self.subline, Content::Text(line(&head.1, 12.5, 400, white(0.5))));
            }
            self.head_drawn = Some(head);
        }
        let side = self.side;
        if self.stats.as_ref().map(|(_, drawn)| *drawn) != Some(stats) {
            let Some(scene) = cx.scene() else {
                return;
            };
            if let Some((Some(old), _)) = self.stats.take() {
                scene.remove(old);
            }
            let group = known.then(|| {
                let group = scene.insert(side, 0, Content::Group);
                scene.set_style(group, Style { align: Align::Center, gap: (12.0, 0.0), ..flow() });
                scene.set(group, Property::Opacity, 0.45);
                stat(scene, group, HEART, 12.0, &likes, 12.0);
                stat(scene, group, EYE, 12.0, &views, 12.0);
                group
            });
            self.stats = Some((group, stats));
        }
        match (linked, self.external.is_some()) {
            (true, false) => {
                let look = IconLook {
                    side: 28.0,
                    radius: RADIUS_TILE,
                    fill: white(0.0),
                    hover_fill: white(0.08),
                    ink: Ink { rest: white(0.5), hover: white(1.0) },
                    press_scale: None,
                };
                let icon = Some(Icon { shape: EXTERNAL_LINK, size: 16.0, spin: false });
                let props =
                    IconButtonProps { label: t("mods.browse.openOnGameBanana"), icon, look, ..Default::default() };
                self.external = Some(IconButton::plant(cx, side, props));
            }
            (false, true) => {
                if let Some(external) = self.external.take() {
                    external.remove(cx);
                }
            }
            _ => {}
        }
    }

    // ------------ The Pictures ------------
    // The hero shows the picked picture (its small preview first, when GameBanana has one) with an "i of n" chip;
    // a thumbnail strip below picks another. A click on the hero opens the viewer at the same picture.

    // Draws the hero and thumbnail strip for the picked picture, or removes the gallery with no pictures.
    fn draw_gallery(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        let images = self.state.profile.images.clone();
        let Some(scene) = cx.scene() else {
            return;
        };
        if images.is_empty() {
            if let Some(gallery) = self.gallery.take() {
                scene.remove(gallery);
            }
            (self.hero, self.strip) = (None, None);
            return;
        }
        let gallery = *self.gallery.get_or_insert_with(|| {
            let gallery = scene.add(self.gallery_slot, Content::Group);
            scene.set_style(gallery, Style { margin: bottom(16.0), ..column() });
            gallery
        });
        let at = self.state.hero_at();
        let shown = &images[at];
        let preview = shown.hero_url.clone().filter(|preview| *preview != shown.url && !preview.is_empty());
        if self.hero.as_ref().is_none_or(|hero| hero.url != shown.url) {
            if let Some(old) = self.hero.take() {
                scene.remove(old.button);
            }
            self.hero = Some(Hero::plant(scene, gallery, shown.url.clone(), preview));
        }
        if let Some(hero) = self.hero.as_mut() {
            hero.chip(scene, at, images.len());
        }
        let thumbs: Vec<String> = images.iter().map(|image| image.thumb_url.clone()).collect();
        let wanted = images.len() > 1;
        if !wanted || self.strip.as_ref().is_some_and(|strip| strip.urls != thumbs) {
            if let Some(old) = self.strip.take() {
                scene.remove(old.node);
            }
        }
        if wanted && self.strip.is_none() {
            self.strip = Some(Strip::plant(scene, gallery, thumbs));
        }
        if let Some(strip) = self.strip.as_mut() {
            strip.select(scene, at);
        }
        if let Some(hero) = self.hero.as_mut() {
            hero.picture(cx, pictures);
        }
        if let Some(strip) = self.strip.as_mut() {
            strip.pictures(cx, pictures);
        }
    }

    // Shows the picture at the given index in the gallery and in the open viewer.
    fn show(&mut self, cx: &mut Cx, at: usize, pictures: &mut Pictures) {
        self.state.hero = at;
        self.draw_gallery(cx, pictures);
        let viewing = self.lightbox.is_some();
        if let Some(props) = self.viewer_props(cx, pictures, viewing) {
            if let Some(lightbox) = self.lightbox.as_mut() {
                lightbox.set(cx, props);
            }
        }
    }

    // Returns the viewer's settings for the picked picture, also asking for its neighbours.
    fn viewer_props(&self, cx: &mut Cx, pictures: &mut Pictures, viewing: bool) -> Option<LightboxProps> {
        let images = &self.state.profile.images;
        let at = self.state.hero_at();
        let url = images.get(at)?.url.clone();
        let picture = pictures.want(cx, &url);
        for near in [at.checked_sub(1), Some(at + 1)].into_iter().flatten() {
            if let Some(image) = images.get(near) {
                pictures.want(cx, &image.url);
                if viewing {
                    warm_picture(cx, &image.url);
                }
            }
        }
        let (title, index, count) = (self.state.profile.name.clone(), at, images.len());
        Some(LightboxProps { title, url, index, count, picture })
    }

    // Opens the full-size viewer at the picked picture, unless it is already open.
    fn open_viewer(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        if self.lightbox.is_some() {
            return;
        }
        if let Some(props) = self.viewer_props(cx, pictures, true) {
            self.lightbox = Lightbox::open(cx, props);
        }
    }

    // ------------ The Words ------------
    // The tagline and the description as GameBanana wrote them, its line breaks kept.

    // Draws the tagline and description, only when the page's content has changed.
    fn draw_texts(&mut self, cx: &mut Cx) {
        if self.texts_drawn == Some(self.state.version) {
            return;
        }
        self.texts_drawn = Some(self.state.version);
        let (texts, profile) = (self.texts, &self.state.profile);
        let Some(scene) = cx.scene() else {
            return;
        };
        for node in self.words.drain(..) {
            scene.remove(node);
        }
        if let Some(tagline) = profile.tagline.as_deref().filter(|tagline| !tagline.is_empty()) {
            let mut look = label(tagline, theme::sans(13.5, 500), white(0.8));
            look.wrap = Some(WRAPS);
            let node = scene.add(texts, Content::Text(look));
            scene.set_style(node, Style { margin: bottom(12.0), ..flow() });
            self.words.push(node);
        }
        if !profile.description.is_empty() {
            let mut look = label(&profile.description, theme::sans(13.0, 400), white(0.6));
            (look.wrap, look.line_height) = (Some(WRAPS), LineHeight::Times(1.6));
            let node = scene.add(texts, Content::Text(look));
            scene.set_style(node, Style { margin: bottom(20.0), ..flow() });
            self.words.push(node);
        }
    }

    // ------------ The Files ------------
    // Placeholders while the first answer is out, the failure with Retry, a line when there are no files, or one
    // row per file. Each row's button follows the install state the mods store holds.

    // Rebuilds the files section when its kind changes and updates each row's button and notes.
    fn draw_files(&mut self, cx: &mut Cx) {
        let profile = &self.state.profile;
        let kind = files_kind(profile, self.state.loading);
        let drawn = (kind, self.state.version);
        if self.files.as_ref().map(|files| (files.kind, files.version)) != Some(drawn) {
            if let Some(old) = self.files.take() {
                old.remove(cx);
            }
            self.files = Files::plant(cx, self.files_slot, kind, self.state.version, profile);
        }
        let game_id = self.owner.game.as_str();
        let copies = copies_of(cx, self.owner.game, profile.id);
        let installed_ids: HashSet<i64> = copies.iter().filter_map(|copy| copy.file_id).collect();
        let active = active_install_for(&cx.stores.mods.installing, game_id);
        let started = cx
            .stores
            .mods
            .progress
            .as_ref()
            .is_some_and(|progress| progress.game_id == game_id && progress.percentage >= INSTALL_PERCENT);
        let looks: Vec<RowLook> = profile
            .files
            .iter()
            .map(|file| {
                let older = older_copy(&profile.files, &copies, file).is_some();
                let situation = Situation {
                    installed: self.state.installed.contains(&file.id) || installed_ids.contains(&file.id),
                    mine: active.as_deref() == Some(mod_install_key(game_id, profile.id, file.id).as_str()),
                    started,
                    cancelling: self.state.cancelling,
                    update: older,
                    installable: file.installable,
                    busy: active.is_some(),
                };
                let error =
                    self.state.install_error.as_ref().filter(|(id, _)| *id == file.id).map(|(_, text)| text.clone());
                RowLook { control: control_for(&situation), older: older && file.installable, error }
            })
            .collect();
        let other = other_file_installed(&profile.files, &copies);
        if let Some(files) = self.files.as_mut() {
            files.refresh(cx, other, looks);
        }
    }

    // Cancels the running install of a file, or starts installing or updating it when nothing else runs.
    fn pressed(&mut self, cx: &mut Cx, file_id: i64) {
        let profile = &self.state.profile;
        let Some(file) = profile.files.iter().find(|file| file.id == file_id).cloned() else {
            return;
        };
        let (id, mod_id) = (self.owner.game, profile.id);
        let key = mod_install_key(id.as_str(), mod_id, file.id);
        let active = active_install_for(&cx.stores.mods.installing, id.as_str());
        if active.as_deref() == Some(key.as_str()) {
            self.state.cancelling = true;
            cancel_game_banana_install(cx, id);
            return self.draw_files(cx);
        }
        let copies = copies_of(cx, id, mod_id);
        let older = older_copy(&profile.files, &copies, &file);
        if active.is_some() || !cx.stores.mods.begin_install(&key) {
            return;
        }
        cx.stores.changed.insert(Changed::MODS);
        (self.state.install_error, self.state.cancelling) = (None, false);
        let (inbox, token, name) = (self.owner.inbox.clone(), self.owner.token, profile.name.clone());
        match older {
            Some(copy) => {
                let old_file = copy.file_id;
                update_game_banana_mod(cx, id, &copy.mod_id, Some(file.id), move |cx, _, folder| {
                    finish(cx, id, &key);
                    let ok = folder.is_some();
                    if ok {
                        let vars = [("name", Arg::Text(name)), ("file", Arg::Text(file.file_name.clone()))];
                        let text = tv("mods.browse.updatedText", &vars);
                        notify(cx, Notice::new(NotifType::Success, t("mods.toast.updatedTitle"), text));
                    } else {
                        mods_store::refresh_if_current(cx, id.as_str());
                    }
                    inbox.post(cx, Arrival::Detail { token, done: Done::Updated { file_id, old_file, ok } });
                });
            }
            None => {
                let label = install_label(&name, profile.files.len(), &file.file_name);
                let thumbnail_url = profile.images.first().map(|image| image.thumb_url.clone());
                let request = InstallRequest { mod_id, file_id: file.id, mod_name: label.clone(), thumbnail_url };
                install_game_banana_mod(cx, id, &request, move |cx, _, outcome| {
                    finish(cx, id, &key);
                    if let ModInstall::Installed { already_installed, .. } = &outcome {
                        notify(cx, installed_notice(*already_installed, &label, id));
                    }
                    inbox.post(cx, Arrival::Detail { token, done: Done::Installed { file_id, outcome } });
                });
            }
        }
        self.draw_files(cx);
    }
}

// Marks an install as ended and clears the game's install progress.
fn finish(cx: &mut Cx, id: GameId, key: &str) {
    cx.stores.mods.end_install(key);
    cx.stores.changed.insert(Changed::MODS);
    if cx.stores.mods.progress.as_ref().is_some_and(|progress| progress.game_id == id.as_str()) {
        mods_store::set_progress(cx, None);
    }
}

// Shows a notification now.
fn notify(cx: &mut Cx, notice: Notice) {
    cx.stores.notifications.push(notice, now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Returns the installed notice, or the already installed one when nothing changed.
fn installed_notice(already: bool, label: &str, id: GameId) -> Notice {
    let vars = [("name", Arg::Text(label.to_string())), ("game", Arg::Text(game(id).name.to_string()))];
    let (kind, title, text) = match already {
        true => (NotifType::Info, "mods.browse.alreadyInstalledTitle", "mods.browse.alreadyInstalledText"),
        false => (NotifType::Success, "mods.toast.installedTitle", "mods.toast.installedText"),
    };
    Notice::new(kind, t(title), tv(text, &vars))
}

// ------------ Tests ------------
// The page built from the list's card, the byline, when the stats show, a file's meta line, the older copy and
// other file rules, each file's button and the files section for each answer.

#[cfg(test)]
mod tests;
