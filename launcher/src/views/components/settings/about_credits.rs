// ------------ About Credits ------------
// The top of the Launcher tab: the launcher's name, version, update line and links, then who made Peebify, XXMI and
// SCSKiller, each with a GitHub avatar and a Profile button.

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{Fit, ImageLook};
use peebify_ui::look::{Align, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill};
use peebify_ui::look::{Position, Shadow, Style};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::Color;

use super::settings_page::{banner_look, banner_shade};
use crate::views::app::Cx;
use crate::views::components::ui::{activated, flow, glyph, ink_to, label, lit, plain_text, plant_icon};
use crate::views::components::ui::{plate, pressable, Icon, Ink};
use crate::views::data::settings::{PEEBIFY_DISCORD_URL, PEEBIFY_SITE_URL, SCSKILLER_URL, XXMI_URL};
use crate::views::lib::assets;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{ARROW_UP_RIGHT, BRAND_DISCORD, BRAND_GITHUB, GLOBE};
use crate::views::lib::ipc::open_external;
use crate::views::lib::motion::{self, HOVER_MS};
use crate::views::lib::page_preload::{banner_art, warm_picture};
use crate::views::store::Changed;
use crate::views::theme::{self, art_mask, black, white, ON_ACCENT, RADIUS_UI};

pub const BRAND: &str = "Peebify Launcher";
const CARD_RADIUS: f32 = 11.0;
const PRESS: f32 = 0.97;
const ASIDE_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

struct Person {
    name: &'static str,
    github: &'static str,
    avatar: &'static str,
}

const DEVELOPER: Person = Person { name: "Acheuy", github: "Cheu3172", avatar: "/icons/credits/acheuy.webp" };
const CONTRIBUTORS: [Person; 2] = [
    Person { name: "Blackwolf", github: "blackwolf660", avatar: "/icons/credits/blackwolf.webp" },
    Person { name: "mrflashstudio", github: "mrflashstudio", avatar: "/icons/credits/mrflashstudio.webp" },
];
const XXMI_MAKERS: [Person; 2] = [
    Person { name: "SpectrumQT", github: "SpectrumQT", avatar: "/icons/credits/spectrumqt.webp" },
    Person { name: "leotorrez", github: "leotorrez", avatar: "/icons/credits/leotorrez.webp" },
];
const SCSKILLER_MAKERS: [Person; 1] =
    [Person { name: "BlueHeisenberg", github: "BlueHeisenberg", avatar: "/icons/credits/blueheisenberg.webp" }];

// ------------ Warming ------------
// The banner art, the launcher's icon and every avatar, decoded ahead at the sizes the tab draws them.
// Settings warms them each time it opens, so newer pages' pictures never push them out of the cache first.

// Decodes the tab's banner art, app icon and every maker's avatar ahead at their drawn sizes.
pub fn warm(cx: &mut Cx<'_>) {
    if let Some(source) = assets::source("/icons/about-banner.avif") {
        let art = banner_art(cx);
        warm_picture(cx, source, art);
    }
    if let Some(source) = assets::source("/icons/app.png") {
        warm_picture(cx, source, (60.0, 60.0));
    }
    let people = [DEVELOPER].into_iter().chain(CONTRIBUTORS).chain(XXMI_MAKERS).chain(SCSKILLER_MAKERS);
    for source in people.filter_map(|person| assets::source(person.avatar)) {
        warm_picture(cx, source, (48.0, 48.0));
    }
}

// Returns a brand mark icon filled solid in the given color.
fn mark(shape: &'static [&'static str], color: Color) -> Content {
    let fill = Some(Fill::Solid(color));
    Content::Path(PathLook {
        shape: Shape::Icon(shape),
        view: (24.0, 24.0),
        stroke: None,
        fill,
        round: false,
        fixed_stroke: false,
    })
}

// Gives a node a fixed square size that never shrinks.
fn sized(scene: &mut Scene, node: NodeId, side: f32) {
    scene.set_style(node, Style { size: (Dim::Px(side), Dim::Px(side)), shrink: 0.0, ..flow() });
}

// Returns the name's first letter in upper case, or an empty string for an empty name.
fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

// Builds a shadow cast outside a box.
const fn drop(dx: f32, dy: f32, blur: f32, spread: f32, color: Color) -> Shadow {
    Shadow { dx, dy, blur, spread, color, inset: false }
}

const LIFT: Shadow = drop(0.0, 8.0, 20.0, -8.0, black(0.7));

// Adds a thin ring over the parent's edge that lets clicks pass through.
pub fn halo(scene: &mut Scene, parent: NodeId, radius: f32, color: Color) -> NodeId {
    let shadows = vec![drop(0.0, 0.0, 0.0, 1.0, color)];
    let look = BoxLook { radius: Corners::all(radius), shadows, ..BoxLook::default() };
    let node = scene.add(parent, Content::Box(look));
    let filled = Edges::all(Dim::Px(0.0));
    scene.set_style(node, Style { position: Position::Absolute, inset: filled, ..Style::default() });
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    node
}

// ------------ Link Buttons ------------
// The accent buttons of the banner: Discord with its mark, the website with a globe. They press in, and on hover a
// black veil over the whole button dims the gradient, the mark and the label together, as `brightness-95` does.

const DIM: Color = black(0.05);

struct LinkButton {
    node: NodeId,
    text: NodeId,
    veil: NodeId,
    url: &'static str,
    key: &'static str,
}

impl LinkButton {
    // Adds an accent banner button with its icon, label and hidden hover veil.
    fn plant(
        scene: &mut Scene,
        parent: NodeId,
        icon: Content,
        side: f32,
        key: &'static str,
        url: &'static str,
    ) -> LinkButton {
        let rest = BoxLook { fill: theme::accent_grad(), radius: Corners::all(RADIUS_UI), ..BoxLook::default() };
        let node = scene.add(parent, Content::Box(rest.clone()));
        let padding = Edges { top: 0.0, right: 14.0, bottom: 0.0, left: 14.0 };
        let style =
            Style { align: Align::Center, gap: (8.0, 0.0), padding, size: (Dim::Auto, Dim::Px(34.0)), ..flow() };
        scene.set_style(node, style);
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, rest.clone(), Some(PRESS)));
        let glyph_node = scene.add(node, icon);
        sized(scene, glyph_node, side);
        let text = scene.add(node, plain_text());
        scene.set_style(text, flow());
        let veil = scene.add(node, Content::Box(plate(DIM, None, RADIUS_UI)));
        let filled = Edges::all(Dim::Px(0.0));
        scene.set_style(veil, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        scene.set_input(veil, Input { hit: Hit::None, ..Input::default() });
        scene.set(veil, Property::Opacity, 0.0);
        let button = LinkButton { node, text, veil, url, key };
        button.dress(scene);
        button
    }

    // Fades the button's dimming veil in on hover and out when the pointer leaves.
    fn hover(&self, scene: &mut Scene, on: bool) {
        scene.animate(self.veil, &[(Property::Opacity, if on { 1.0 } else { 0.0 })], motion::css(HOVER_MS));
    }

    // Sets the button's label and accessible name in the current language.
    fn dress(&self, scene: &mut Scene) {
        let words = t(self.key);
        scene.set_content(self.text, Content::Text(label(&words, theme::sans(13.0, 500), ON_ACCENT)));
        scene.set_access(self.node, Access::new(Role::Button, &words));
    }
}

// ------------ Hero ------------
// The launcher's banner, built like the Games tab's: the art mirrored on the right behind the mask, the app icon, the
// name and version, a slot for the update line, and a row whose first slot is the update action.

pub struct AboutHero {
    pub node: NodeId,
    pub status: NodeId,
    pub actions: NodeId,
    version: NodeId,
    links: [LinkButton; 2],
}

impl AboutHero {
    // Builds the launcher's banner with its art, icon, name, version slot, update slot and link buttons.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<AboutHero> {
        let scene = cx.scene()?;
        let node = scene.add(parent, banner_look());
        let style = Style {
            wrap: true,
            align: Align::End,
            justify: Align::Between,
            gap: (28.0, 12.0),
            padding: Edges::all(23.0),
            min: (Dim::Auto, Dim::Px(176.0)),
            ..flow()
        };
        scene.set_style(node, style);
        scene.set_clip(node, Clip::Rounded(Corners::all(CARD_RADIUS)));
        scene.set_access(node, Access::new(Role::Region, BRAND));
        let art = scene.add(node, Content::Group);
        let inset = Edges { top: Dim::Px(1.0), right: Dim::Px(1.0), bottom: Dim::Px(1.0), left: Dim::Auto };
        let size = (Dim::Pct(62.0), Dim::Auto);
        scene.set_style(art, Style { position: Position::Absolute, inset, size, ..Style::default() });
        scene.set_input(art, Input { hit: Hit::None, ..Input::default() });
        scene.set_clip(art, Clip::Mask(art_mask()));
        if let Some(source) = assets::source("/icons/about-banner.avif") {
            let look = ImageLook { mirror: true, at: (0.4, 0.62), ..ImageLook::of(source) };
            let picture = scene.add(art, Content::Image(look));
            let filled = Edges::all(Dim::Px(0.0));
            scene.set_style(picture, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        }
        let shade = scene.add(node, banner_shade());
        scene.set_style(
            shade,
            Style { position: Position::Absolute, inset: Edges::all(Dim::Px(1.0)), ..Style::default() },
        );
        scene.set_input(shade, Input { hit: Hit::None, ..Input::default() });
        let left = scene.add(node, Content::Group);
        scene.set_style(
            left,
            Style { align: Align::Center, gap: (18.0, 0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
        );
        let look = BoxLook { shadows: vec![LIFT], ..plate(black(0.3), None, 16.0) };
        let frame = scene.add(left, Content::Box(look));
        scene.set_style(
            frame,
            Style { size: (Dim::Px(72.0), Dim::Px(72.0)), padding: Edges::all(6.0), shrink: 0.0, ..flow() },
        );
        halo(scene, frame, 16.0, white(0.12));
        if let Some(source) = assets::source("/icons/app.png") {
            let picture = scene.add(frame, Content::Image(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }));
            scene.set_style(picture, Style { grow: 1.0, ..flow() });
        }
        let words = scene.add(left, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let mut title = label(BRAND, theme::display(28.0, 600), white(1.0));
        (title.line_height, title.tracking_em) = (peebify_ui::text::LineHeight::Times(1.15), -0.01);
        let name = scene.add(words, Content::Text(title));
        scene.set_style(name, flow());
        let version = scene.add(words, plain_text());
        let status = scene.add(words, Content::Group);
        scene.set_style(status, Style { direction: Direction::Column, ..flow() });
        let actions = scene.add(node, Content::Group);
        scene.set_style(actions, Style { wrap: true, gap: (10.0, 10.0), ..flow() });
        let discord = LinkButton::plant(
            scene,
            actions,
            mark(BRAND_DISCORD, ON_ACCENT),
            16.0,
            "settings.about.discord",
            PEEBIFY_DISCORD_URL,
        );
        let globe = Content::Path(glyph(GLOBE, ON_ACCENT));
        let website = LinkButton::plant(scene, actions, globe, 15.0, "settings.about.website", PEEBIFY_SITE_URL);
        let mut hero = AboutHero { node, status, actions, version, links: [discord, website] };
        hero.update(cx);
        Some(hero)
    }

    // Shows the current version line, hidden while the version is unknown, and relabels the links.
    pub fn update(&mut self, cx: &mut Cx) {
        let version = cx.stores.ui.app_version.clone();
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut line = label(
            &tv("settings.about.version", &[("version", Arg::Text(version.clone()))]),
            theme::sans(13.0, 400),
            white(0.7),
        );
        (line.line_height, line.tabular) = (peebify_ui::text::LineHeight::Times(18.0 / 13.0), true);
        scene.set_content(self.version, Content::Text(line));
        let display = if version.is_empty() { Display::None } else { Display::Flex };
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.version, Style { display, margin, ..flow() });
        for link in &self.links {
            link.dress(scene);
        }
    }

    // Dims a link button on hover and opens its website when one is pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if let (Some(link), Some(scene)) = (self.links.iter().find(|link| link.node == *node), cx.scene()) {
                link.hover(scene, *on);
            }
        }
        let Some(url) = self.links.iter().find(|link| activated(cx, link.node, event)).map(|link| link.url) else {
            return false;
        };
        open_external(cx, url);
        true
    }
}

// ------------ Person Cards ------------
// A maker's avatar (or initial when it will not load), name and Profile button. The card lifts a pixel and brightens
// on hover, and its button brightens with it.

// Returns the Profile button's rest and hover looks, brighter while its card is hovered.
fn profile_looks(card_hovered: bool) -> (BoxLook, BoxLook) {
    let rest = if card_hovered {
        plate(white(0.09), Some((white(0.25), false)), RADIUS_UI)
    } else {
        plate(white(0.05), Some((white(0.15), false)), RADIUS_UI)
    };
    (rest, plate(white(0.12), Some((white(0.3), false)), RADIUS_UI))
}

struct PersonCard {
    node: NodeId,
    avatar: NodeId,
    ring: Option<NodeId>,
    face: NodeId,
    picture: Option<NodeId>,
    button: NodeId,
    text: NodeId,
    person: &'static Person,
}

impl PersonCard {
    // Adds a maker's card with avatar, name and Profile button, using the initial when there is no avatar.
    fn plant(scene: &mut Scene, parent: NodeId, person: &'static Person) -> PersonCard {
        let rest = plate(white(0.05), Some((white(0.08), false)), CARD_RADIUS);
        let hover = plate(white(0.08), Some((white(0.18), false)), CARD_RADIUS);
        let node = scene.add(parent, Content::Box(rest.clone()));
        let padding = Edges { top: 17.0, right: 19.0, bottom: 17.0, left: 19.0 };
        scene.set_style(node, Style { align: Align::Center, gap: (14.0, 0.0), padding, ..flow() });
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        scene.set_states(node, lit(&rest, hover, None));
        let look = BoxLook { radius: Corners::all(24.0), shadows: vec![LIFT], ..BoxLook::default() };
        let avatar = scene.add(node, Content::Box(look));
        let middle = Align::Center;
        scene.set_style(avatar, Style { size: (Dim::Px(48.0), Dim::Px(48.0)), shrink: 0.0, ..flow() });
        let ring = Some(halo(scene, avatar, 24.0, white(0.14)));
        let face = scene.add(avatar, Content::Group);
        let full = (Dim::Pct(100.0), Dim::Pct(100.0));
        scene.set_style(face, Style { size: full, align: middle, justify: middle, ..flow() });
        scene.set_clip(face, Clip::Rounded(Corners::all(24.0)));
        let picture = assets::source(person.avatar).map(|source| {
            let look = ImageLook { radius: Corners::all(24.0), ..ImageLook::of(source) };
            let picture = scene.add(face, Content::Image(look));
            scene.set_style(picture, Style { size: (Dim::Pct(100.0), Dim::Pct(100.0)), ..flow() });
            picture
        });
        let mut name = label(person.name, theme::sans(14.5, 600), white(1.0));
        name.trim = Trim::Ellipsis;
        let named = scene.add(node, Content::Text(name));
        scene.set_style(named, Style { grow: 1.0, basis: Dim::Pct(0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let (rest, hover) = profile_looks(false);
        let button = scene.add(node, Content::Box(rest.clone()));
        let padding = Edges { top: 0.0, right: 11.0, bottom: 0.0, left: 11.0 };
        scene.set_style(
            button,
            Style {
                align: Align::Center,
                gap: (7.0, 0.0),
                padding,
                size: (Dim::Auto, Dim::Px(30.0)),
                shrink: 0.0,
                ..flow()
            },
        );
        scene.set_input(button, pressable(Focus::Stop, false));
        scene.set_states(button, lit(&rest, hover, Some(PRESS)));
        let github = scene.add(button, mark(BRAND_GITHUB, white(1.0)));
        sized(scene, github, 14.0);
        let text = scene.add(button, plain_text());
        scene.set_style(text, flow());
        let mut card = PersonCard { node, avatar, ring, face, picture, button, text, person };
        if card.picture.is_none() {
            card.fall_back(scene);
        }
        card.dress(scene);
        card
    }

    // Swaps the avatar picture and ring for the maker's initial on a plain disc.
    fn fall_back(&mut self, scene: &mut Scene) {
        if let Some(picture) = self.picture.take() {
            scene.remove(picture);
        }
        if let Some(ring) = self.ring.take() {
            scene.remove(ring);
        }
        let letter = scene.add(
            self.face,
            Content::Text(label(&initial(self.person.name), theme::sans(48.0 * 0.38, 600), white(0.7))),
        );
        scene.set_style(letter, flow());
        scene.set_content(self.avatar, Content::Box(plate(white(0.08), None, 24.0)));
    }

    // Sets the Profile button's label and its accessible name naming the maker.
    fn dress(&self, scene: &mut Scene) {
        scene.set_content(
            self.text,
            Content::Text(label(&t("settings.about.profile"), theme::sans(12.5, 500), white(1.0))),
        );
        let name = tv("settings.about.profileOf", &[("name", Arg::Text(self.person.name.to_string()))]);
        scene.set_access(self.button, Access::new(Role::Button, &name));
    }

    // Lifts the card on hover, falls back to the initial when the avatar fails, and opens the GitHub profile.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Hover { node, on } if *node == self.node => {
                if let Some(scene) = cx.scene() {
                    scene.animate(
                        self.node,
                        &[(Property::OffsetY, if *on { -1.0 } else { 0.0 })],
                        motion::css(HOVER_MS),
                    );
                    let (rest, hover) = profile_looks(*on);
                    scene.set_content(self.button, Content::Box(rest.clone()));
                    scene.set_states(self.button, lit(&rest, hover, Some(PRESS)));
                }
                true
            }
            Event::Image { node, ok: false } if self.picture == Some(*node) => {
                if let Some(scene) = cx.scene() {
                    self.fall_back(scene);
                }
                true
            }
            _ if activated(cx, self.button, event) => {
                open_external(cx, &format!("https://github.com/{}", self.person.github));
                true
            }
            _ => false,
        }
    }
}

// ------------ Credits ------------
// Developer, contributors, then the makers of XXMI and of SCSKiller, each with its link and a line about it; the
// pairs sit side by side and stack below 760 px.

pub struct AboutCredits {
    headings: Vec<(NodeId, &'static str)>,
    cards: Vec<PersonCard>,
    grids: Vec<NodeId>,
    projects: Vec<Project>,
}

struct Credit {
    heading: &'static str,
    link: &'static str,
    description: &'static str,
    url: &'static str,
    makers: &'static [Person],
}

const XXMI: Credit = Credit {
    heading: "settings.about.xxmiMakers",
    link: "settings.about.xxmiLink",
    description: "settings.about.xxmiDescription",
    url: XXMI_URL,
    makers: &XXMI_MAKERS,
};

const SCSKILLER: Credit = Credit {
    heading: "settings.about.scsKillerMaker",
    link: "settings.about.scsKillerLink",
    description: "settings.about.scsKillerDescription",
    url: SCSKILLER_URL,
    makers: &SCSKILLER_MAKERS,
};

struct Project {
    credit: &'static Credit,
    aside: NodeId,
    aside_text: NodeId,
    about: NodeId,
}

// Adds a credits section with its heading row and returns the section, heading row and title nodes.
fn section(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId, NodeId) {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, ..flow() });
    let head = scene.add(node, Content::Group);
    let margin = Edges { bottom: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
    let style = Style {
        wrap: true,
        align: Align::Baseline,
        justify: Align::Between,
        gap: (16.0, 4.0),
        margin,
        padding,
        ..flow()
    };
    scene.set_style(head, style);
    let title = scene.add(head, plain_text());
    scene.set_style(title, flow());
    (node, head, title)
}

// Adds a grid of maker cards, one column when narrow and two otherwise.
fn grid(scene: &mut Scene, parent: NodeId, narrow: bool) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, grid_style(narrow));
    node
}

// Returns the card grid's style, one column when narrow and two otherwise.
fn grid_style(narrow: bool) -> Style {
    let columns = Columns::Count(if narrow { 1 } else { 2 });
    Style { display: peebify_ui::look::Display::Grid, columns, gap: (12.0, 12.0), ..flow() }
}

impl AboutCredits {
    // Tells the page the credits only need redrawing when the language changes.
    pub fn reads() -> Changed {
        Changed::LANGUAGE
    }

    // Builds the developer, contributors, XXMI and SCSKiller sections with their cards and project links.
    pub fn plant(cx: &mut Cx, parent: NodeId, narrow: bool) -> Option<AboutCredits> {
        let scene = cx.scene()?;
        let mut headings = Vec::new();
        let mut cards = Vec::new();
        let (developer, _, title) = section(scene, parent);
        headings.push((title, "settings.about.developer"));
        cards.push(PersonCard::plant(scene, developer, &DEVELOPER));
        let (contributors, _, title) = section(scene, parent);
        headings.push((title, "settings.about.contributors"));
        let first = grid(scene, contributors, narrow);
        cards.extend(CONTRIBUTORS.iter().map(|person| PersonCard::plant(scene, first, person)));
        let mut grids = vec![first];
        let mut projects = Vec::new();
        for credit in [&XXMI, &SCSKILLER] {
            let (makers, head, title) = section(scene, parent);
            headings.push((title, credit.heading));
            let aside = scene.add(head, Content::Group);
            scene.set_style(aside, Style { align: Align::Center, gap: (5.0, 0.0), ..flow() });
            scene.set_input(aside, pressable(Focus::Stop, false));
            let aside_text = scene.add(aside, plain_text());
            scene.set_style(aside_text, flow());
            plant_icon(scene, aside, Icon { shape: ARROW_UP_RIGHT, size: 12.0, spin: false }, white(1.0));
            ink_to(scene, aside, ASIDE_INK, false);
            let about = scene.add(makers, plain_text());
            let margin = Edges { bottom: Dim::Px(12.0), left: Dim::Px(4.0), right: Dim::Px(4.0), top: Dim::Px(0.0) };
            scene.set_style(about, Style { margin, ..flow() });
            let people = grid(scene, makers, narrow);
            cards.extend(credit.makers.iter().map(|person| PersonCard::plant(scene, people, person)));
            grids.push(people);
            projects.push(Project { credit, aside, aside_text, about });
        }
        let credits = AboutCredits { headings, cards, grids, projects };
        credits.dress(scene);
        Some(credits)
    }

    // Redraws every heading, project line and card in the current language.
    pub fn update(&mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            self.dress(scene);
        }
    }

    // Switches every card grid between one and two columns for the page width.
    pub fn fit(&mut self, cx: &mut Cx, narrow: bool) {
        if let Some(scene) = cx.scene() {
            for grid in &self.grids {
                scene.set_style(*grid, grid_style(narrow));
            }
        }
    }

    // Handles hover and clicks on the project links and the maker cards, opening the matching website.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        for project in &self.projects {
            if matches!(event, Event::Hover { node, .. } if *node == project.aside) {
                let on = matches!(event, Event::Hover { on: true, .. });
                if let Some(scene) = cx.scene() {
                    ink_to(scene, project.aside, ASIDE_INK, on);
                }
                return true;
            }
            if activated(cx, project.aside, event) {
                open_external(cx, project.credit.url);
                return true;
            }
        }
        self.cards.iter_mut().any(|card| card.event(cx, event))
    }

    // Sets every heading, project link, project description and card label in the current language.
    fn dress(&self, scene: &mut Scene) {
        for (node, key) in &self.headings {
            let mut look = label(&t(key), theme::sans(12.0, 600), white(0.55));
            (look.upper, look.tracking_em) = (true, 0.07);
            scene.set_content(*node, Content::Text(look));
        }
        for project in &self.projects {
            let link = t(project.credit.link);
            scene.set_content(project.aside_text, Content::Text(label(&link, theme::sans(12.5, 500), white(1.0))));
            scene.set_access(project.aside, Access::new(Role::Link, &link));
            let mut about = label(&t(project.credit.description), theme::sans(12.0, 400), white(0.55));
            (about.wrap, about.line_height) = (Some(100_000.0), theme::LEADING_SNUG);
            scene.set_content(project.about, Content::Text(about));
        }
        for card in &self.cards {
            card.dress(scene);
        }
    }
}

// ------------ Tests ------------
// The makers listed with their built-in avatars, the profile button brightening with its card, the dimmed accent and
// the stacked grid.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_maker_has_a_built_in_avatar_and_a_github_name() {
        for person in std::iter::once(&DEVELOPER).chain(&CONTRIBUTORS).chain(&XXMI_MAKERS).chain(&SCSKILLER_MAKERS) {
            assert!(assets::source(person.avatar).is_some(), "{}", person.name);
            assert!(!person.github.is_empty() && !person.github.contains('/'));
        }
        assert_eq!((initial("leotorrez"), initial("")), ("L".to_string(), String::new()));
    }

    #[test]
    fn the_profile_button_brightens_with_its_card_and_the_grid_stacks_when_narrow() {
        let (rest, hover) = profile_looks(false);
        assert_eq!(rest.border.map(|line| line.color), Some(white(0.15)));
        assert_eq!(hover.border.map(|line| line.color), Some(white(0.3)));
        assert_eq!(profile_looks(true).0.fill, Fill::Solid(white(0.09)));
        assert_eq!(grid_style(true).columns, Columns::Count(1));
        assert_eq!(grid_style(false).columns, Columns::Count(2));
        let dimmed = |c: u8| (f32::from(c) * (1.0 - DIM.a)).round() as u8;
        assert_eq!((DIM.r, dimmed(255), dimmed(212), dimmed(ON_ACCENT.b)), (0, 242, 201, 21));
        assert_eq!(BRAND, "Peebify Launcher");
    }
}
