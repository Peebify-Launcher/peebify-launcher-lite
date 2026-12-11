// ------------ App ------------
// The views' turn and the windows' trees: the context every screen is handed and the one way into it.
// The main window's shell (wallpaper, rail, sheet, page, chrome, banners, toasts, panel, dialogs), pages and drawer.

use std::time::{Duration, Instant};

use peebify_ui::event::{Event, Hit, Input};
use peebify_ui::image::ImageLook;
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Edges, Position, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::stage::Stage;
use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;
use peebify_ui::{image, motion};
use serde_json::Value;

use crate::views::assets::{fade, frame_style, Phase, ScaleTransition, PAGE_DISSOLVE};
use crate::views::data::GameId;
use crate::views::downloads::DownloadsPage;
use crate::views::gallery::CapturesTab;
use crate::views::home::Home;
use crate::views::layout::{
    self, report, Banners, FirstRunSetup, NotificationPanel, PageError, PageErrorOut, Reveal, Sidebar, ToastLayer,
    WallpaperLayer, WindowControls,
};
use crate::views::flyout::Flyout;
use crate::views::mods::ModsPage;
use crate::views::overlay::{self, OverlayApp};
use crate::views::playtime::PlaytimePage;
use crate::views::settings::SettingsPage;
use crate::views::store::{self, seen, Changed, Notifications, Stores, View};
use crate::views::widgets::{self, ModalRoot};
use crate::views::{actions, events, text, Recipe, RADIUS_UI, Z_PANEL, Z_TOAST};

const SHEET_IN: u32 = 140;
const SHEET_OUT: u32 = 100;
const SETUP_OUT: u32 = 250;
const DISSOLVE_DELAY: Duration = Duration::from_millis(16);

// ------------ Context ------------
// What a screen is handed for one turn: the UI thread, its window, the stores and the turn's time.

pub struct Cx<'a> {
    pub ui: &'a mut Ui,
    pub window: WindowId,
    pub stores: &'a mut Stores,
    pub now: Instant,
}

impl Cx<'_> {
    // Returns the scene of this turn's window, or nothing once the window is gone.
    pub fn scene(&mut self) -> Option<&mut Scene> {
        Stage::of(self.ui).scene(self.window)
    }

    // Runs a views job on this window after the given delay, as a turn of its own.
    pub fn after(&mut self, delay: Duration, f: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
        let window = self.window;
        self.ui.after(delay, move |ui| with(ui, window, f));
    }

    // Starts a one-shot timer that sends a timer event to the screens and returns its id.
    pub fn timer(&mut self, delay: Duration) -> u32 {
        let timers = self.ui.slot::<Timers>();
        timers.last = next_timer(timers.last);
        let id = timers.last;
        self.after(delay, move |cx, screens| {
            screens.event(cx, &Event::Timer(id));
        });
        id
    }

    // Turns the window's frame events on or off.
    pub fn frames(&mut self, on: bool) {
        peebify_ui::pacer::frames(self.ui, self.window, on);
    }
}

#[derive(Default)]
struct Timers {
    last: u32,
}

// Returns the next timer id, which never is 0.
fn next_timer(last: u32) -> u32 {
    last.wrapping_add(1).max(1)
}

// ------------ Page Registry ------------
// One arm per page; a page not built yet gives nothing, so only the sheet shows. A page whose data cannot be built
// gives its reason, and the page error stands in for it.

pub enum Page {
    Home(Home),
    Playtime(PlaytimePage),
    Gallery(CapturesTab),
    Mods(ModsPage),
    Settings(SettingsPage),
    Downloads(DownloadsPage),
}

impl Page {
    // Lets the shown page redraw what the turn changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        match self {
            Page::Home(home) => home.update(cx, changed),
            Page::Playtime(page) => page.update(cx, changed),
            Page::Gallery(page) => page.update(cx, changed),
            Page::Mods(page) => page.update(cx, changed),
            Page::Settings(page) => page.update(cx, changed),
            Page::Downloads(page) => page.update(cx, changed),
        }
    }

    // Hands an event to the shown page and tells whether it took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match self {
            Page::Home(home) => home.event(cx, event),
            Page::Playtime(page) => page.event(cx, event),
            Page::Gallery(page) => page.event(cx, event),
            Page::Mods(page) => page.event(cx, event),
            Page::Settings(page) => page.event(cx, event),
            Page::Downloads(page) => page.event(cx, event),
        }
    }

    // Takes the page's nodes and state out of the scene.
    pub fn remove(self, cx: &mut Cx) {
        match self {
            Page::Home(home) => home.remove(cx),
            Page::Playtime(page) => page.remove(cx),
            Page::Gallery(page) => page.remove(cx),
            Page::Mods(page) => page.remove(cx),
            Page::Settings(page) => page.remove(cx),
            Page::Downloads(page) => page.remove(cx),
        }
    }
}

// Plants the page for a view under the parent, or gives the reason its data could not be built.
fn page_for(cx: &mut Cx, view: View, parent: NodeId) -> Option<Result<Page, String>> {
    match view {
        View::Home => Some(Home::plant(cx, parent).map(Page::Home)),
        View::Playtime => Some(PlaytimePage::plant(cx, parent).map(Page::Playtime)),
        View::Gallery => Some(CapturesTab::plant(cx, parent).map(Page::Gallery)),
        View::Mods => Some(ModsPage::plant(cx, parent).map(Page::Mods)),
        View::Settings => Some(SettingsPage::plant(cx, parent).map(Page::Settings)),
        View::Downloads => Some(DownloadsPage::plant(cx, parent).map(Page::Downloads)),
    }
}

struct PageFrame {
    view: View,
    node: NodeId,
    page: Option<Page>,
    error: Option<PageError>,
}

// Removes a page and its node from the scene.
fn gone(cx: &mut Cx, node: NodeId, page: Option<Page>) {
    if let Some(page) = page {
        page.remove(cx);
    }
    if let Some(scene) = cx.scene() {
        scene.remove(node);
    }
}

// Returns a style that fills its parent from edge to edge.
fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Opens a layer at the given height that fills the window and passes clicks to its children.
fn lifted(scene: &mut Scene, z: i32) -> NodeId {
    let (_, group) = layer::open_layer(scene, z, Dismiss::default());
    scene.set_style(group, filled());
    scene.set_input(group, Input { hit: Hit::Children, ..Input::default() });
    scene.set_clip(group, Clip::Rounded(Corners::default()));
    group
}

// Plants a page in its own frame, showing the page error when the page cannot be built.
fn plant_frame(cx: &mut Cx, parent: NodeId, view: View) -> PageFrame {
    let node = cx.scene().map_or(parent, |scene| {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, filled());
        scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
        node
    });
    let mut frame = PageFrame { view, node, page: None, error: None };
    match page_for(cx, view, node) {
        Some(Ok(page)) => frame.page = Some(page),
        Some(Err(reason)) => {
            report(cx, view, &reason);
            frame.error = Some(PageError::plant(cx, node, view));
        }
        None => {}
    }
    frame
}

// ------------ Shell ------------
// The main window's tree in paint order, under a frame that is rounded unless maximised and scaled on a size change.
// Toasts and the panel are layers cut at the window's edge, and an old page dissolves over the new one after a frame.

pub struct Shell {
    pub frame: NodeId,
    wallpaper: WallpaperLayer,
    content: NodeId,
    sidebar: Option<Sidebar>,
    sheets: NodeId,
    pages: NodeId,
    sheet: Option<NodeId>,
    page: Option<PageFrame>,
    fading: Vec<(u32, NodeId, Option<Page>)>,
    controls: Option<WindowControls>,
    notices: NodeId,
    pub banners: Banners,
    toasts: ToastLayer,
    panel: NotificationPanel,
    pub setup: NodeId,
    first_run: Option<FirstRunSetup>,
    setup_leaving: Option<(u32, FirstRunSetup)>,
    modal_root: ModalRoot,
    reveal: Reveal,
    scale: ScaleTransition,
    focused: bool,
    setup_open: bool,
    maximized: bool,
    resting: bool,
    power_save: bool,
    game: GameId,
}

// Returns the glass look of the sheet behind every page but Home.
fn sheet_look() -> Content {
    Content::Glass(super::glass(Recipe::Sheet))
}

// Puts a live copy of the wallpaper and the old sheet behind a page that is dissolving.
fn backdrop(scene: &mut Scene, node: NodeId, wallpaper: NodeId, frame: NodeId, sheet: Option<Content>) {
    let (Some(whole), Some(page)) = (scene.bounds(frame), scene.bounds(node)) else {
        return;
    };
    let quiet = Input { hit: Hit::None, ..Input::default() };
    let holder = scene.add(node, Content::Group);
    scene.set_style(holder, filled());
    scene.set_clip(holder, Clip::Rounded(Corners::default()));
    scene.set_input(holder, quiet);
    scene.reorder(holder, 0);
    let mirror = scene.add(holder, Content::Mirror(wallpaper));
    let inset = Edges { top: Dim::Px(whole.y - page.y), left: Dim::Px(whole.x - page.x), ..Edges::all(Dim::Auto) };
    let size = (Dim::Px(whole.w), Dim::Px(whole.h));
    scene.set_style(mirror, Style { position: Position::Absolute, inset, size, ..Style::default() });
    if let Some(look) = sheet {
        let copy = scene.add(node, look);
        scene.set_style(copy, filled());
        scene.set_input(copy, quiet);
        scene.reorder(copy, 1);
    }
}

// Returns the frame's clip, rounded corners unless the window is maximised.
fn rest_clip(maximized: bool) -> Clip {
    if maximized {
        Clip::None
    } else {
        Clip::Rounded(Corners::all(RADIUS_UI))
    }
}

// Tells whether first-run setup should show, once the library is read and setup is not complete.
fn setup_open(stores: &Stores) -> bool {
    stores.library.hydrated && !stores.library.setup_complete
}

impl Shell {
    // Plants the main window's shell and its first page, or returns nothing without a scene.
    fn plant(cx: &mut Cx) -> Option<Shell> {
        let scene = cx.scene()?;
        let root = scene.root();
        let frame = scene.add(root, Content::Group);
        scene.set_style(frame, frame_style(None));
        let wallpaper = WallpaperLayer::plant(cx, frame);
        let scene = cx.scene()?;
        let content = scene.add(frame, Content::Group);
        let row = Style { direction: Direction::Row, ..filled() };
        scene.set_style(content, row);
        let sidebar = Sidebar::plant(cx, content);
        let scene = cx.scene()?;
        let main = scene.add(content, Content::Group);
        scene.set_style(
            main,
            Style {
                grow: 1.0,
                min: (Dim::Px(0.0), Dim::Auto),
                align_self: Some(Align::Stretch),
                ..crate::views::widgets::flow()
            },
        );
        let sheets = scene.add(main, Content::Group);
        scene.set_style(sheets, filled());
        scene.set_input(sheets, Input { hit: Hit::None, ..Input::default() });
        let pages = scene.add(main, Content::Group);
        scene.set_style(pages, filled());
        scene.set_input(pages, Input { hit: Hit::Children, ..Input::default() });
        let notices = scene.add(frame, Content::Group);
        scene.set_style(notices, filled());
        scene.set_input(notices, Input { hit: Hit::Children, ..Input::default() });
        let banners = Banners::plant(cx, notices);
        let scene = cx.scene()?;
        let toast_root = lifted(scene, Z_TOAST);
        let toasts = ToastLayer::plant(cx, toast_root, false);
        let scene = cx.scene()?;
        let panel_root = lifted(scene, Z_PANEL);
        let panel = NotificationPanel::plant(cx, panel_root);
        let scene = cx.scene()?;
        let setup = scene.add(frame, Content::Group);
        scene.set_style(setup, filled());
        scene.set_input(setup, Input { hit: Hit::Children, ..Input::default() });
        let maximized = cx.stores.ui.maximized;
        if let Some(scene) = cx.scene() {
            scene.set_clip(frame, rest_clip(maximized));
        }
        let reveal = Reveal::start(cx);
        let mut shell = Shell {
            frame,
            wallpaper,
            content,
            sidebar,
            sheets,
            pages,
            sheet: None,
            page: None,
            fading: Vec::new(),
            controls: None,
            notices,
            banners,
            toasts,
            panel,
            setup,
            first_run: None,
            setup_leaving: None,
            modal_root: ModalRoot::default(),
            reveal,
            scale: ScaleTransition::holding(vec![toast_root, panel_root]),
            focused: false,
            setup_open: false,
            maximized,
            resting: false,
            power_save: false,
            game: cx.stores.ui.active_game,
        };
        shell.place_setup(cx, setup_open(cx.stores));
        shell.show_page(cx, cx.stores.ui.active_view);
        shell.update(cx, Changed::UI | Changed::MODAL | Changed::NOTIFICATIONS);
        Some(shell)
    }

    // Returns where the notification bell is, or nothing when the controls have none.
    fn bell(&mut self, cx: &mut Cx) -> Option<peebify_ui::Rect> {
        let bell = self.controls.as_ref().and_then(|controls| controls.bell.as_ref()).map(|bell| bell.node)?;
        cx.scene().and_then(|scene| scene.bounds(bell))
    }

    // Returns the window controls' node, or the banner column while setup hides the controls.
    fn controls_node(&self) -> NodeId {
        self.controls.as_ref().map_or(self.notices, |controls| controls.node)
    }

    // Lets each part of the shell redraw what the turn changed, and follows the view, setup and window size.
    fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(layout::wallpaper_reads()) {
            let focused = self.focused;
            self.wallpaper.update(cx, focused);
        }
        if changed.meets(layout::sidebar_reads()) {
            if let Some(sidebar) = self.sidebar.as_mut() {
                sidebar.update(cx);
            }
        }
        let view = cx.stores.ui.active_view;
        if self.page.as_ref().is_none_or(|page| page.view != view) {
            self.show_page(cx, view);
        }
        if let Some(page) = self.page.as_mut().and_then(|frame| frame.page.as_mut()) {
            page.update(cx, changed);
        }
        let open = setup_open(cx.stores);
        if open != self.setup_open {
            self.place_setup(cx, open);
        }
        if cx.stores.library.hydrated {
            self.reveal.settled();
        }
        if let Some(setup) = self.first_run.as_mut().filter(|_| changed.meets(layout::first_run_reads())) {
            setup.update(cx, changed);
        }
        let maximized = cx.stores.ui.maximized;
        if maximized != self.maximized {
            self.maximized = maximized;
            if let Some(scene) = cx.scene() {
                scene.set_clip(self.frame, rest_clip(maximized));
            }
        }
        if cx.stores.ui.active_game != self.game {
            self.game = cx.stores.ui.active_game;
            let game = self.game;
            actions::game_changed(cx, game);
        }
        actions::appearance_changed(cx, changed);
        actions::resume(cx, changed);
        if changed.meets(layout::chrome_reads()) {
            if let Some(controls) = self.controls.as_mut() {
                controls.update(cx);
            }
        }
        if changed.meets(layout::banners_reads()) {
            self.banners.update(cx);
        }
        if changed.meets(layout::notifications_reads()) {
            let bell = self.bell(cx);
            self.toasts.update(cx, bell);
        }
        if changed.meets(layout::panel_reads()) {
            let controls = self.controls_node();
            self.panel.update(cx, controls);
        }
        if changed.meets(widgets::reads()) {
            self.modal_root.update(cx);
        }
    }

    // Shows the page for a view, dissolving the old one and showing the sheet for every page but Home.
    fn show_page(&mut self, cx: &mut Cx, view: View) {
        if let Some(old) = self.page.take() {
            self.dissolve(cx, old.node, old.page);
        }
        self.sheet(cx, view != View::Home);
        let frame = plant_frame(cx, self.pages, view);
        if let Some(scene) = cx.scene() {
            scene.reorder(frame.node, 0);
        }
        self.page = Some(frame);
    }

    // Fades the old page out over the new one, or removes it at once when motion is reduced.
    fn dissolve(&mut self, cx: &mut Cx, node: NodeId, page: Option<Page>) {
        if motion::reduced() {
            return gone(cx, node, page);
        }
        let sheet = self.sheet.map(|_| sheet_look());
        let (wallpaper, frame) = (self.wallpaper.node, self.frame);
        if let Some(scene) = cx.scene() {
            backdrop(scene, node, wallpaper, frame, sheet);
            scene.reorder(node, usize::MAX);
            scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
            scene.animate_after(node, &[(Property::Opacity, 0.0)], PAGE_DISSOLVE, DISSOLVE_DELAY);
        }
        let timer = cx.timer(DISSOLVE_DELAY + Duration::from_millis(u64::from(PAGE_DISSOLVE.ms)));
        self.fading.push((timer, node, page));
    }

    // Fades the sheet in or out to match whether the page wants it.
    fn sheet(&mut self, cx: &mut Cx, wanted: bool) {
        match (wanted, self.sheet) {
            (true, None) => {
                let look = sheet_look();
                if let Some(scene) = cx.scene() {
                    let sheet = scene.add(self.sheets, look);
                    scene.set_style(sheet, filled());
                    scene.set_input(sheet, Input { hit: Hit::None, ..Input::default() });
                    scene.set(sheet, Property::Opacity, 0.0);
                    scene.animate(sheet, &[(Property::Opacity, 1.0)], fade(SHEET_IN));
                    self.sheet = Some(sheet);
                }
            }
            (false, Some(sheet)) => {
                self.sheet = None;
                if let Some(scene) = cx.scene() {
                    scene.animate(sheet, &[(Property::Opacity, 0.0)], fade(SHEET_OUT));
                }
                let timer = cx.timer(Duration::from_millis(u64::from(SHEET_OUT)));
                self.fading.push((timer, sheet, None));
            }
            _ => {}
        }
    }

    // Opens or closes first-run setup, swapping the window controls and making the page inert while it shows.
    fn place_setup(&mut self, cx: &mut Cx, open: bool) {
        self.setup_open = open;
        match (open, self.controls.take()) {
            (true, Some(controls)) => controls.remove(cx),
            (false, None) => {
                let controls = WindowControls::plant(cx, self.frame, true);
                if let Some(scene) = cx.scene() {
                    scene.reorder(controls.node, 2);
                }
                self.controls = Some(controls);
            }
            (_, kept) => self.controls = kept,
        }
        if let Some(scene) = cx.scene() {
            scene.set_input(self.content, Input { hit: Hit::Children, disabled: open, ..Input::default() });
            let at = if open { usize::MAX } else { 3 };
            scene.reorder(self.notices, at);
        }
        match (open, self.first_run.take()) {
            (true, None) => self.first_run = FirstRunSetup::plant(cx, self.setup),
            (false, Some(setup)) => self.leave_setup(cx, setup),
            (_, kept) => self.first_run = kept,
        }
        layout::set_caption(cx, open);
    }

    // Fades first-run setup out and removes it when its timer fires, removing any earlier one at once.
    fn leave_setup(&mut self, cx: &mut Cx, setup: FirstRunSetup) {
        if let Some((_, old)) = self.setup_leaving.take() {
            old.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.set_input(setup.node, Input { hit: Hit::None, ..Input::default() });
            scene.animate(setup.node, &[(Property::Opacity, 0.0)], fade(SETUP_OUT));
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SETUP_OUT)));
        self.setup_leaving = Some((timer, setup));
    }

    // Pauses repeating motion while the window rests and rests the images while power save is on or unseen.
    fn rest(&mut self, cx: &mut Cx) {
        let (power_save, covered) = (cx.stores.ui.power_save, cx.stores.ui.covered || cx.stores.ui.away);
        let resting = power_save || covered;
        if resting != self.resting {
            self.resting = resting;
            if let Some(scene) = cx.scene() {
                scene.pause_repeats(resting);
            }
        }
        if power_save != self.power_save {
            self.power_save = power_save;
            text::set_now_suspended(cx.ui, power_save);
        }
        image::rest(cx.ui, power_save || !seen(&cx.stores.ui, self.focused));
    }

    // Hands an event to each part of the shell in turn, top layers first, and tells whether one took it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(id) = event {
            if let Some(at) = self.fading.iter().position(|(timer, _, _)| timer == id) {
                let (_, node, page) = self.fading.remove(at);
                gone(cx, node, page);
                return true;
            }
            if self.setup_leaving.as_ref().is_some_and(|(timer, _)| timer == id) {
                if let Some((_, setup)) = self.setup_leaving.take() {
                    setup.remove(cx);
                }
                return true;
            }
        }
        if self.reveal.event(event) {
            return true;
        }
        if self.scale.event(cx, self.frame, event) {
            return true;
        }
        if let Event::Wheel { node, .. } = event {
            if let Some(scene) = cx.scene() {
                layer::viewport_moved(scene, Some(*node));
            }
        }
        let everyone = matches!(event, Event::Focus { .. } | Event::Frame(_));
        let mut took = false;
        let focused = self.focused;
        if let Some(painted) = self.wallpaper.event(cx, event, focused) {
            if painted {
                self.reveal.painted();
            }
            took = true;
        }
        let bell =
            self.controls.as_ref().and_then(|controls| controls.bell.as_ref()).map_or(self.frame, |bell| bell.node);
        let setup = self.setup_open;
        took |= self.modal_root.event(cx, event);
        if (!took || everyone) && self.panel.event(cx, event, bell) {
            took = true;
        }
        if (!took || everyone) && self.toasts.event(cx, event, setup) {
            took = true;
        }
        if (!took || everyone) && self.banners.event(cx, event) {
            took = true;
        }
        if (!took || everyone) && self.first_run.as_mut().is_some_and(|setup| setup.event(cx, event)) {
            took = true;
        }
        if (!took || everyone) && self.controls.as_mut().is_some_and(|controls| controls.event(cx, event)) {
            took = true;
        }
        if (!took || everyone) && self.sidebar.as_mut().is_some_and(|sidebar| sidebar.event(cx, event)) {
            took = true;
        }
        if !took || everyone {
            took |= self.page_event(cx, event);
        }
        took
    }

    // Hands an event to the page, or acts on the page error's buttons when the page could not be built.
    fn page_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(frame) = self.page.as_mut() else {
            return false;
        };
        if let Some(page) = frame.page.as_mut() {
            return page.event(cx, event);
        }
        let Some(out) = frame.error.as_mut().and_then(|error| error.event(cx, event)) else {
            return false;
        };
        let view = frame.view;
        match out {
            PageErrorOut::Home => store::set_view(cx, View::Home),
            PageErrorOut::Retry => self.replant(cx, view),
            PageErrorOut::Reload => {
                read_stores(cx);
                self.replant(cx, view);
            }
            PageErrorOut::Logs => {}
        }
        true
    }

    // Builds the page for a view again in place, with no dissolve.
    fn replant(&mut self, cx: &mut Cx, view: View) {
        if let Some(old) = self.page.take() {
            gone(cx, old.node, old.page);
        }
        let frame = plant_frame(cx, self.pages, view);
        if let Some(scene) = cx.scene() {
            scene.reorder(frame.node, 0);
        }
        self.page = Some(frame);
    }

    // Tells the layers the viewport moved and sets the caption strips again after a resize.
    fn resized(&mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            layer::viewport_moved(scene, None);
        }
        layout::set_caption(cx, self.setup_open);
    }

    // Records whether the main window is focused and lets the wallpaper follow it.
    fn activated(&mut self, cx: &mut Cx, on: bool) {
        self.focused = on;
        store::set_focused(cx.stores, on);
        self.wallpaper.update(cx, on);
    }
}

// ------------ Screens ------------
// What one views window has mounted: the main window's shell, the drawer with the notifications it keeps for its own
// toasts, or the tray flyout.

#[derive(Default)]
pub struct Screens {
    shell: Option<Shell>,
    overlay: Option<OverlayApp>,
    notes: Option<Notifications>,
    flyout: Option<Flyout>,
}

// Returns the drawer's screens, which keep notifications of their own.
pub fn drawer_screens() -> Screens {
    Screens { notes: Some(Notifications::default()), ..Screens::default() }
}

// Returns the tray flyout slot of these screens, for planting it.
pub fn flyout(screens: &mut Screens) -> &mut Option<Flyout> {
    &mut screens.flyout
}

// Returns the main window's shell, or nothing for another window.
pub fn shell(screens: &mut Screens) -> Option<&mut Shell> {
    screens.shell.as_mut()
}

// Returns the overlay app slot of these screens, for planting or taking it.
pub fn overlay_app(screens: &mut Screens) -> &mut Option<OverlayApp> {
    &mut screens.overlay
}

// Returns the shell's dialog root, or nothing for a window without a shell.
pub fn modal_root(screens: &mut Screens) -> Option<&mut ModalRoot> {
    screens.shell.as_mut().map(|shell| &mut shell.modal_root)
}

// Returns the settings page while it is the shown page, or nothing.
pub fn settings_page(screens: &mut Screens) -> Option<&mut SettingsPage> {
    match screens.shell.as_mut()?.page.as_mut()?.page.as_mut()? {
        Page::Settings(page) => Some(page),
        _ => None,
    }
}

impl Screens {
    // Hands an event to the shell, the overlay app and the flyout and tells whether any took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let took = self.shell.as_mut().is_some_and(|shell| shell.event(cx, event));
        let flown = self.flyout.as_mut().is_some_and(|flyout| flyout.event(cx, event));
        overlay::event(&mut self.overlay, cx, event) || took || flown
    }

    // Lets the shell, the overlay app and the flyout redraw what the turn changed.
    pub fn update(&mut self, cx: &mut Cx<'_>, changed: Changed) {
        if let Some(shell) = self.shell.as_mut() {
            shell.update(cx, changed);
        }
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.update(cx, changed);
        }
        if let Some(flyout) = self.flyout.as_mut() {
            flyout.update(cx, changed);
        }
    }

    // Tells the shell and the overlay app that the window was resized.
    pub fn resized(&mut self, cx: &mut Cx<'_>) {
        if let Some(shell) = self.shell.as_mut() {
            shell.resized(cx);
        }
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.resized(cx);
        }
    }

    // Tells the shell and the overlay app whether the window is active.
    pub fn activated(&mut self, cx: &mut Cx<'_>, on: bool) {
        if let Some(shell) = self.shell.as_mut() {
            shell.activated(cx, on);
        }
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.activated(cx, on);
        }
    }

    // Swaps the drawer's own notifications with the stores' ones, doing nothing for other screens.
    fn swap_notes(&mut self, cx: &mut Cx<'_>) {
        if let Some(notes) = self.notes.as_mut() {
            std::mem::swap(&mut cx.stores.notifications, notes);
        }
    }

    // Moves the frame's interface-size transition to the given phase.
    pub fn rescale(&mut self, cx: &mut Cx<'_>, phase: Phase) {
        if let Some(shell) = self.shell.as_mut() {
            let frame = shell.frame;
            shell.scale.phase(cx, frame, phase);
        }
    }

    // Parks the wallpaper at once, as the window goes to rest.
    pub fn rest(&mut self, cx: &mut Cx<'_>) {
        if let Some(shell) = self.shell.as_mut() {
            shell.wallpaper.park_now(cx, shell.focused);
        }
    }

    // Returns the wallpaper's current still, or nothing when no shell is planted.
    pub fn wallpaper_still(&self) -> Option<ImageLook> {
        self.shell.as_ref().and_then(|shell| shell.wallpaper.still())
    }
}

#[derive(Default)]
pub struct Windows {
    pub main: Option<WindowId>,
    pub drawer: Option<WindowId>,
    pub flyout: Option<WindowId>,
    pub screens: Vec<(WindowId, Screens)>,
}

// ------------ Booting ------------
// The main window's first turn: the saved view state and stores are read, the shell planted and boot sent.
// The graphics devices are made while the reads are out, and the page warm-up waits for the first show.

// Reads the settings, customisation, content, playtime, mods, library, window and update stores.
fn read_stores(cx: &mut Cx) {
    store::hydrate_settings(cx);
    store::hydrate_customization(cx, |_, _| {});
    store::hydrate_media(cx, |_, _| {});
    store::hydrate_links(cx);
    store::hydrate_playtime(cx);
    store::hydrate_master_enabled(cx);
    store::hydrate(cx);
    store::hydrate_app_info(cx);
    store::hydrate_active_game(cx);
    store::hydrate_online(cx);
    store::hydrate_maximized(cx);
    store::hydrate_update(cx, |cx, _| store::try_auto_update(cx));
    store::hydrate_whats_new(cx);
}

// Runs the main window's first turn, reading the stores, planting the shell and sending the boot event.
pub fn boot(cx: &mut Cx, screens: &mut Screens) {
    Stage::of(cx.ui).prepare_devices();
    cx.stores.ui.restore();
    cx.stores.downloads.restore();
    store::restore_notifications(cx.stores);
    read_stores(cx);
    screens.shell = Shell::plant(cx);
    events::route(cx, screens, "views-started", &Value::Null);
}

// ------------ The Turn ------------
// One turn lends the shared stores to a window's screens, redraws what changed, then lets other windows redraw it.
// The drawer always draws with its own notifications, and a turn started inside another one is refused.

#[derive(Default)]
struct Turn {
    busy: bool,
}

// Runs the main window's reactions to the turn's changes: download sampling, live playtime and rest.
fn react(cx: &mut Cx, screens: &mut Screens) {
    let changed = cx.stores.changed;
    if changed.meets(Changed::QUEUE) {
        store::sync_sampler(cx);
    }
    if changed.meets(Changed::GAMES | Changed::UI) {
        store::sync_live(cx);
    }
    if changed.meets(Changed::UI | Changed::GAMES) {
        if let Some(shell) = screens.shell.as_mut() {
            shell.rest(cx);
        }
    }
}

// Takes a window's screens out of the table for a turn, or nothing when the window has closed.
fn lend(ui: &mut Ui, window: WindowId) -> Option<Screens> {
    let windows = &mut ui.slot::<Windows>().screens;
    windows.iter_mut().find(|(open, _)| *open == window).map(|(_, kept)| std::mem::take(kept))
}

// Puts a window's screens back in the table after a turn.
fn give(ui: &mut Ui, window: WindowId, screens: Screens) {
    if let Some((_, kept)) = ui.slot::<Windows>().screens.iter_mut().find(|(open, _)| *open == window) {
        *kept = screens;
    }
}

// Lets the screens redraw what changed, once more for what that changed, and returns all that changed.
fn settle(cx: &mut Cx, screens: &mut Screens, first: Changed) -> Changed {
    let (mut all, mut changed) = (Changed::NONE, first);
    for _ in 0..2 {
        changed.insert(std::mem::take(&mut cx.stores.changed));
        if changed == Changed::NONE {
            break;
        }
        all.insert(changed);
        screens.update(cx, std::mem::take(&mut changed));
    }
    all
}

// Runs a views turn for the window with its own notifications lent in.
pub fn with(ui: &mut Ui, window: WindowId, f: impl FnOnce(&mut Cx<'_>, &mut Screens)) {
    turn(ui, window, true, f);
}

// Runs a backend event's turn for the window with the main window's notifications.
pub fn heard(ui: &mut Ui, window: WindowId, f: impl FnOnce(&mut Cx<'_>, &mut Screens)) {
    turn(ui, window, false, f);
}

// Runs one views turn, then lets every other open window redraw what it changed, refusing a nested turn.
fn turn(ui: &mut Ui, window: WindowId, own: bool, f: impl FnOnce(&mut Cx<'_>, &mut Screens)) {
    if ui.slot::<Turn>().busy {
        log::error!("a views turn was started inside another one, so it was dropped");
        return;
    }
    let Some(mut screens) = lend(ui, window) else {
        return;
    };
    let main = ui.slot::<Windows>().main == Some(window);
    ui.slot::<Turn>().busy = true;
    let mut stores = std::mem::take(ui.slot::<Stores>());
    let mut cx = Cx { ui, window, stores: &mut stores, now: peebify_ui::clock::now() };
    if own {
        screens.swap_notes(&mut cx);
    }
    f(&mut cx, &mut screens);
    if main {
        react(&mut cx, &mut screens);
    }
    if !own {
        screens.swap_notes(&mut cx);
    }
    let all = settle(&mut cx, &mut screens, Changed::NONE);
    screens.swap_notes(&mut cx);
    give(cx.ui, window, screens);
    let others: Vec<WindowId> =
        cx.ui.slot::<Windows>().screens.iter().map(|(open, _)| *open).filter(|open| *open != window).collect();
    for other in others.into_iter().filter(|_| all != Changed::NONE) {
        let Some(mut theirs) = lend(cx.ui, other) else {
            continue;
        };
        cx.window = other;
        theirs.swap_notes(&mut cx);
        settle(&mut cx, &mut theirs, all);
        theirs.swap_notes(&mut cx);
        give(cx.ui, other, theirs);
    }
    stores.changed.clear();
    store::keep_notifications(&mut stores);
    *ui.slot::<Stores>() = stores;
    ui.slot::<Turn>().busy = false;
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ App Tests ------------
    // Timer ids count up from 1 and skip 0; a window's clip and first run follow the stores; only the drawer's screens
    // hold notifications of their own.

    #[test]
    fn timer_ids_start_at_one_and_never_give_zero() {
        assert_eq!(next_timer(0), 1);
        assert_eq!(next_timer(41), 42);
        assert_eq!(next_timer(u32::MAX), 1);
    }

    #[test]
    fn the_window_is_rounded_unless_maximised() {
        assert_eq!(rest_clip(false), Clip::Rounded(Corners::all(9.0)));
        assert_eq!(rest_clip(true), Clip::None);
    }

    #[test]
    fn only_the_drawer_keeps_notifications_of_its_own() {
        let drawer = drawer_screens();
        assert!(drawer.notes.is_some() && drawer.shell.is_none() && drawer.overlay.is_none());
        assert!(Screens::default().notes.is_none());
        assert_eq!(Windows::default().drawer, None);
    }

    #[test]
    fn first_run_opens_once_the_library_says_setup_is_not_done() {
        let mut stores = Stores::default();
        assert!(!setup_open(&stores));
        stores.library.hydrated = true;
        assert!(setup_open(&stores));
        stores.library.setup_complete = true;
        assert!(!setup_open(&stores));
    }
}
