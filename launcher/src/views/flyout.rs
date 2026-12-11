// ------------ Tray Flyout ------------
// The glass window a left click on the tray icon opens: Quiet, the last played game, the other games, the download, a
// waiting update and the ways back in. Its slots are fixed at opening; it closes on focus loss, Escape or an action.

use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Event, Focus, Role};
use peebify_ui::image::{Fit, ImageLook};
use peebify_ui::look::{Align, Content, Corners, Dim, Direction, Edges, Position, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::surface::{self, WindowEvent};
use peebify_ui::text::TextLook;
use peebify_ui::thread::Ui;
use peebify_ui::window::{self, WindowId};
use peebify_ui::{frame, tray, Color, Px};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use crate::backend::system::platform;
use crate::views::actions::{can_pause_job, current_job, range_total, today, GameFilter};
use crate::views::app::{self, Cx, Screens};
use crate::views::assets::{icon_src_for, source};
use crate::views::data::{game, GameId};
use crate::views::ipc::{self, QueueJob};
use crate::views::store::{self, Changed, Stores, View};
use crate::views::text::{fmt_hm, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, label, plate, pressable, ActionButton, BarSize, ButtonProps, ProgressBar, ProgressProps, Size,
    Toggle, ToggleProps, Variant,
};
use crate::views::{home, sans, white, GLASS_BORDER, RADIUS_CARD, RADIUS_UI, TOOLTIP};

// ------------ Size ------------
// Every slot has a fixed height in CSS pixels; the strip of other games and the update slot are there only when the
// flyout opens with something to show in them.

const TITLE: &str = "Peebify";
const ZOOM: f32 = 1.0;
const WIDTH: f32 = 340.0;
const PAD: f32 = 14.0;
const GAP: f32 = 12.0;
const HEADER: f32 = 28.0;
const LAST_PLAYED: f32 = 56.0;
const OTHERS: f32 = 36.0;
const DOWNLOAD: f32 = 52.0;
const UPDATE: f32 = 32.0;
const FOOTER: f32 = 32.0;
const BIG_ICON: f32 = 48.0;
const SMALL_ICON: f32 = 32.0;
const MAX_OTHERS: usize = 7;
const REOPEN_AFTER: Duration = Duration::from_millis(300);

// Returns the flyout's height in CSS pixels for the slots it opens with.
fn height(others: bool, update: bool) -> f32 {
    let mut slots = vec![HEADER, LAST_PLAYED, DOWNLOAD, FOOTER];
    if others {
        slots.push(OTHERS);
    }
    if update {
        slots.push(UPDATE);
    }
    let gaps = (slots.len() - 1) as f32 * GAP;
    PAD * 2.0 + slots.iter().sum::<f32>() + gaps
}

// Returns the flyout's size in screen pixels at a monitor's dots per inch.
fn physical(others: bool, update: bool, dpi: u32) -> (i32, i32) {
    let scale = dpi.max(1) as f32 / 96.0;
    ((WIDTH * scale).round() as i32, (height(others, update) * scale).round() as i32)
}

// ------------ What It Shows ------------
// The installed games of the library, the last played first, and the update version on offer, read when it opens.

// Returns the installed games in library order with the most recently played first.
fn games_by_last_play(stores: &Stores) -> Vec<GameId> {
    let mut games: Vec<GameId> =
        stores.library.visible.iter().copied().filter(|id| stores.games.installed.contains(id)).collect();
    let played = |id: &GameId| stores.playtime.data.pill.get(game(*id).id).and_then(|pill| pill.last_played.clone());
    games.sort_by(|a, b| played(b).cmp(&played(a)));
    games
}

// Returns the launcher update version on offer, leaving out a roll back.
fn offered_update(stores: &Stores) -> Option<String> {
    let offer = stores.launcher_update.offer.as_ref().filter(|offer| !offer.is_downgrade)?;
    Some(offer.info.version.clone())
}

// Returns the words for a game's playtime today.
fn today_words(stores: &Stores, id: GameId) -> String {
    let minutes = range_total(today(), &stores.playtime.data.dashboard.daily, 1, GameFilter::Game(id), 0);
    if minutes < 1.0 {
        t("tray.notToday")
    } else {
        tv("tray.today", &[("time", Arg::Text(fmt_hm(minutes)))])
    }
}

// Tells whether a game is running or starting.
fn busy(stores: &Stores, id: GameId) -> bool {
    stores.games.running.contains(&id) || stores.games.launching.contains(&id)
}

// Returns the download slot's words for a job, or the idle words.
fn job_words(job: Option<&QueueJob>) -> String {
    let Some(job) = job else {
        return t("tray.idle");
    };
    let name = job.game_id.parse::<GameId>().map_or_else(|()| job.game_id.clone(), |id| game(id).name.to_string());
    if job.paused {
        tv("tray.jobPaused", &[("game", Arg::Text(name))])
    } else {
        tv("tray.job", &[("game", Arg::Text(name)), ("percent", Arg::Number(job.percent.floor()))])
    }
}

// ------------ Opening And Closing ------------
// A click on the icon opens it above the icon, or closes it when open. The click that took the focus away from it
// already closed it, so a reopen right after a close is ignored.

#[derive(Default)]
struct Kept {
    window: Option<WindowId>,
    closed: Option<Instant>,
}

// Opens the flyout above the tray icon, or closes it when it is open.
pub(crate) fn toggle(ui: &mut Ui, icon: Px) {
    let kept = ui.slot::<Kept>();
    if kept.window.is_some() {
        close(ui);
        return;
    }
    if kept.closed.is_some_and(|closed| closed.elapsed() < REOPEN_AFTER) {
        return;
    }
    open(ui, icon);
}

// Opens the flyout window above the icon, plants it and gives it the focus.
fn open(ui: &mut Ui, icon: Px) {
    let Some(main) = super::main_window(ui) else {
        return;
    };
    app::with(ui, main, |cx, _| store::refresh_playtime(cx));
    let (others, update) = {
        let stores = ui.slot::<Stores>();
        (games_by_last_play(stores).len() > 1, offered_update(stores).is_some())
    };
    let size = physical(others, update, tray::dpi_at(icon));
    let rect = tray::popup_rect(icon, size);
    let Some(window) = frame::open_panel(ui, TITLE, rect, on) else {
        log::warn!("tray: the flyout window could not be made");
        return;
    };
    window::set_zoom(ui, window, ZOOM);
    ui.slot::<Kept>().window = Some(window);
    let windows = ui.slot::<app::Windows>();
    windows.flyout = Some(window);
    windows.screens.push((window, Screens::default()));
    app::with(ui, window, |cx, screens| *app::flyout(screens) = Flyout::plant(cx, others, update));
    surface::place(ui, window, rect, true, true);
    frame::show(ui, window, true);
    if !frame::foreground(ui, window) {
        log::warn!("tray: the flyout did not take the focus, so it was closed rather than left over other windows");
        close(ui);
    }
}

// Closes the flyout window and forgets its screens, doing nothing when it is not open.
pub(crate) fn close(ui: &mut Ui) {
    let Some(window) = ui.slot::<Kept>().window.take() else {
        return;
    };
    ui.slot::<Kept>().closed = Some(Instant::now());
    let windows = ui.slot::<app::Windows>();
    windows.flyout = None;
    windows.screens.retain(|(open, _)| *open != window);
    surface::close(ui, window);
}

// Closes the flyout once the turn that asked for it has ended.
fn close_soon(ui: &mut Ui) {
    ui.after(Duration::ZERO, close);
}

// Hands the flyout window's events to its screens and closes it when it loses the focus or is closed.
fn on(ui: &mut Ui, window: WindowId, event: WindowEvent) {
    match event {
        WindowEvent::Input(input) => app::with(ui, window, |cx, screens| {
            screens.event(cx, &input);
        }),
        WindowEvent::Frame(now) => app::with(ui, window, |cx, screens| {
            screens.event(cx, &Event::Frame(now));
        }),
        WindowEvent::Resized | WindowEvent::Rescaled => app::with(ui, window, |cx, screens| screens.resized(cx)),
        WindowEvent::Activated(false) | WindowEvent::Close => close_soon(ui),
        WindowEvent::Activated(true) | WindowEvent::Maximized(_) | WindowEvent::Moved => {}
    }
}

// Runs a job in the main window's turn once this turn ends, so the backend's replies reach a window that stays open.
fn in_main(ui: &mut Ui, job: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    ui.after(Duration::ZERO, move |ui| {
        if let Some(main) = super::main_window(ui) {
            app::with(ui, main, job);
        }
    });
}

// Shows the launcher's main window through the backend.
fn show_launcher() {
    if let Some(state) = super::host().and_then(|host| host.try_backend()) {
        state.window.show_window();
    }
}

// ------------ The Flyout ------------
// A header with Quiet, the last played game with Launch, the other games as icons, the download slot with Pause, the
// update slot with Restart and the footer. Each slot keeps its nodes and changes only its words and states.

struct First {
    id: GameId,
    today: NodeId,
    launch: ActionButton,
}

pub struct Flyout {
    quiet: Toggle,
    first: Option<First>,
    others: Vec<(NodeId, GameId)>,
    job_words: NodeId,
    job_bar: ProgressBar,
    pause: ActionButton,
    restart: Option<ActionButton>,
    open: ActionButton,
    gallery: ActionButton,
    quit: ActionButton,
}

// Returns a single line text look that ends in an ellipsis when it is too long.
fn line(text: &str, size: f32, weight: u16, color: Color) -> Content {
    Content::Text(TextLook { trim: Trim::Ellipsis, ..label(text, sans(size, weight), color) })
}

// Adds a row of the given height that lays its children out in a line.
fn row(scene: &mut Scene, parent: NodeId, height: f32, gap: f32) -> NodeId {
    let node = scene.add(parent, Content::Group);
    let style = Style {
        direction: Direction::Row,
        align: Align::Center,
        gap: (gap, 0.0),
        size: (Dim::Auto, Dim::Px(height)),
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    node
}

// Adds a column that takes the room left in its row.
fn column(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Group);
    let style = Style {
        direction: Direction::Column,
        justify: Align::Center,
        gap: (0.0, 2.0),
        grow: 1.0,
        shrink: 1.0,
        min: (Dim::Px(0.0), Dim::Auto),
        ..flow()
    };
    scene.set_style(node, style);
    node
}

// Adds a picture of the given side, or an empty square when there is none.
fn picture(scene: &mut Scene, parent: NodeId, shown: Option<ImageLook>, side: f32) -> NodeId {
    let node = scene.add(parent, shown.map_or(Content::Group, Content::Image));
    scene.set_style(node, Style { size: (Dim::Px(side), Dim::Px(side)), shrink: 0.0, ..flow() });
    node
}

// Returns a game's icon look, rounded like the sidebar's.
fn game_icon(stores: &Stores, id: GameId) -> Option<ImageLook> {
    let shown = icon_src_for(id, &stores.customization.game_icons)?;
    Some(ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(shown) })
}

// Returns a small button's props with this label.
fn small(label: String, variant: Variant, disabled: bool) -> ButtonProps {
    ButtonProps { label, variant, size: Size::Sm, disabled, ..ButtonProps::default() }
}

// Returns the Launch button's props, saying Running and off while the game runs.
fn launch_props(stores: &Stores, id: GameId) -> ButtonProps {
    if busy(stores, id) {
        small(t("home.startBar.buttons.running"), Variant::Accent, true)
    } else {
        small(t("home.startBar.buttons.launch"), Variant::Accent, false)
    }
}

// Returns the Pause button's props for the job under way, off while nothing can be paused.
fn pause_props(job: Option<&QueueJob>) -> ButtonProps {
    let paused = job.is_some_and(|job| job.paused);
    let label = if paused { t("common.resume") } else { t("common.pause") };
    small(label, Variant::Neutral, !job.is_some_and(|job| job.paused || can_pause_job(job)))
}

// Returns the download bar's props for the job under way.
fn bar_props(job: Option<&QueueJob>) -> ProgressProps {
    let value = job.map_or(0.0, |job| job.percent as f32);
    ProgressProps { value, size: BarSize::Sm, aria: Some(job_words(job)), compact: true }
}

impl Flyout {
    // Builds the flyout's slots from the stores, with the strip and the update slot only when asked for.
    pub fn plant(cx: &mut Cx, others: bool, update: bool) -> Option<Flyout> {
        let games = games_by_last_play(cx.stores);
        let first = games.first().copied();
        let rest: Vec<(GameId, Option<ImageLook>)> = games
            .iter()
            .skip(1)
            .take(MAX_OTHERS)
            .map(|id| (*id, game_icon(cx.stores, *id)))
            .collect();
        let first_look = first.map(|id| (id, game_icon(cx.stores, id), today_words(cx.stores, id)));
        let job = current_job(&cx.stores.queue.jobs).cloned();
        let version = offered_update(cx.stores).filter(|_| update);
        let app_icon = source("/icons/app.png").map(|shown| ImageLook { fit: Fit::Contain, ..ImageLook::of(shown) });

        let scene = cx.scene()?;
        let root = scene.root();
        let pane = scene.add(root, Content::Box(plate(TOOLTIP, Some((GLASS_BORDER, false)), RADIUS_CARD)));
        let pane_style = Style {
            position: Position::Absolute,
            inset: Edges::all(Dim::Px(0.0)),
            direction: Direction::Column,
            gap: (0.0, GAP),
            padding: Edges::all(PAD),
            ..Style::default()
        };
        scene.set_style(pane, pane_style);
        let header = row(scene, pane, HEADER, 8.0);
        picture(scene, header, app_icon, 18.0);
        let name = scene.add(header, line("Peebify", 14.0, 600, white(1.0)));
        scene.set_style(name, Style { grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let quiet_words = scene.add(header, line(&t("tray.quiet"), 12.0, 500, white(0.6)));
        scene.set_style(quiet_words, Style { shrink: 0.0, ..flow() });

        let last = row(scene, pane, LAST_PLAYED, 12.0);
        let mut first_parts = None;
        match &first_look {
            Some((id, look, today)) => {
                picture(scene, last, look.clone(), BIG_ICON);
                let words = column(scene, last);
                scene.add(words, line(game(*id).name, 14.0, 600, white(1.0)));
                let today = scene.add(words, line(today, 12.0, 400, white(0.6)));
                first_parts = Some((*id, today));
            }
            None => {
                scene.add(last, line(&t("tray.noGames"), 13.0, 400, white(0.55)));
            }
        }

        let mut strip = Vec::new();
        if others {
            let shelf = row(scene, pane, OTHERS, 8.0);
            for (id, look) in rest {
                let node = picture(scene, shelf, look, SMALL_ICON);
                scene.set_input(node, pressable(Focus::Stop, false));
                let words = tv("tray.play", &[("game", Arg::Text(game(id).name.to_string()))]);
                scene.set_access(node, Access::new(Role::Button, &words));
                strip.push((node, id));
            }
        }

        let slot = row(scene, pane, DOWNLOAD, 12.0);
        let slot_words = column(scene, slot);
        let job_words_node = scene.add(slot_words, line(&job_words(job.as_ref()), 13.0, 500, white(0.85)));
        let restart_row = version.as_ref().map(|version| {
            let at = row(scene, pane, UPDATE, 12.0);
            let words = tv("layout.autoRestart.updateReady", &[("version", Arg::Text(version.clone()))]);
            let text = scene.add(at, line(&words, 13.0, 500, white(0.85)));
            scene.set_style(text, Style { grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
            at
        });
        let footer = row(scene, pane, FOOTER, 8.0);
        scene.set_style(
            footer,
            Style {
                direction: Direction::Row,
                align: Align::Center,
                justify: Align::Between,
                size: (Dim::Auto, Dim::Px(FOOTER)),
                shrink: 0.0,
                ..flow()
            },
        );

        let quiet = Toggle::plant(
            cx,
            header,
            ToggleProps { checked: platform::quiet(), compact: true, aria: Some(t("tray.quiet")), disabled: false },
        );
        let first = match first_parts {
            Some((id, today)) => {
                let launch = ActionButton::plant(cx, last, launch_props(cx.stores, id));
                Some(First { id, today, launch })
            }
            None => None,
        };
        let job_bar = ProgressBar::plant(cx, slot_words, bar_props(job.as_ref()));
        let pause = ActionButton::plant(cx, slot, pause_props(job.as_ref()));
        let restart = restart_row
            .map(|at| ActionButton::plant(cx, at, small(t("layout.autoRestart.restartNow"), Variant::Accent, false)));
        let open = ActionButton::plant(cx, footer, small(t("tray.open"), Variant::Neutral, false));
        let gallery = ActionButton::plant(cx, footer, small(t("common.gallery"), Variant::Neutral, false));
        let quit = ActionButton::plant(cx, footer, small(t("tray.quit"), Variant::Neutral, false));
        Some(Flyout {
            quiet,
            first,
            others: strip,
            job_words: job_words_node,
            job_bar,
            pause,
            restart,
            open,
            gallery,
            quit,
        })
    }

    // Changes the slots' words and states for what the turn changed, never their sizes.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(Changed::QUEUE | Changed::GAMES | Changed::PLAYTIME | Changed::LANGUAGE) {
            return;
        }
        let job = current_job(&cx.stores.queue.jobs).cloned();
        if let Some(first) = self.first.as_mut() {
            let today = today_words(cx.stores, first.id);
            first.launch.set(cx, launch_props(cx.stores, first.id));
            if let Some(scene) = cx.scene() {
                scene.set_content(first.today, line(&today, 12.0, 400, white(0.6)));
            }
        }
        if let Some(scene) = cx.scene() {
            scene.set_content(self.job_words, line(&job_words(job.as_ref()), 13.0, 500, white(0.85)));
        }
        self.job_bar.set(cx, bar_props(job.as_ref()));
        self.pause.set(cx, pause_props(job.as_ref()));
    }

    // Runs what a press inside the flyout asks for and closes it after an action that leaves it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Key(key) = event {
            if key.vk == VK_ESCAPE && key.down {
                close_soon(cx.ui);
                return true;
            }
        }
        if let Some(on) = self.quiet.event(cx, event) {
            if let Some(host) = super::host() {
                platform::set_quiet(host, on);
            }
            let props = ToggleProps { checked: on, compact: true, aria: Some(t("tray.quiet")), disabled: false };
            self.quiet.set(cx, props);
            return true;
        }
        let first = self.first.as_mut().and_then(|first| first.launch.event(cx, event).map(|()| first.id));
        let other = || self.others.iter().find(|(node, _)| activated(cx, *node, event)).map(|(_, id)| *id);
        let picked = first.or_else(other);
        if let Some(id) = picked {
            if !busy(cx.stores, id) {
                in_main(cx.ui, move |cx, _| home::launch(cx, id));
            }
            close_soon(cx.ui);
            return true;
        }
        if self.pause.event(cx, event).is_some() {
            if let Some(job) = current_job(&cx.stores.queue.jobs).cloned() {
                in_main(cx.ui, move |cx, _| {
                    if job.paused {
                        ipc::resume_job(cx, &job);
                    } else {
                        ipc::pause_job(cx, &job);
                    }
                });
            }
            return true;
        }
        if self.restart.as_mut().is_some_and(|restart| restart.event(cx, event).is_some()) {
            in_main(cx.ui, |cx, _| store::restart_for_update(cx));
            show_launcher();
            close_soon(cx.ui);
            return true;
        }
        if self.open.event(cx, event).is_some() {
            show_launcher();
            close_soon(cx.ui);
            return true;
        }
        if self.gallery.event(cx, event).is_some() {
            store::set_view(cx, View::Gallery);
            show_launcher();
            close_soon(cx.ui);
            return true;
        }
        if self.quit.event(cx, event).is_some() {
            close_soon(cx.ui);
            if let Some(state) = super::host().and_then(|host| host.try_backend()) {
                state.window.request_quit();
            }
            return true;
        }
        false
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flyout_keeps_one_height_for_the_slots_it_opened_with() {
        assert_eq!(height(false, false), 2.0 * PAD + HEADER + LAST_PLAYED + DOWNLOAD + FOOTER + 3.0 * GAP);
        assert_eq!(height(true, false), height(false, false) + OTHERS + GAP);
        assert_eq!(height(true, true), height(false, false) + OTHERS + UPDATE + 2.0 * GAP);
        assert_eq!(physical(false, false, 96), (340, height(false, false) as i32));
        assert_eq!(physical(true, true, 144).0, 510);
        assert!(physical(false, false, 0).0 > 0);
    }

    #[test]
    fn the_download_slot_names_its_game_and_whole_percent_or_says_it_is_idle() {
        let job = QueueJob { game_id: "zzz".to_string(), percent: 42.7, ..QueueJob::default() };
        assert!(job_words(Some(&job)).contains("42"));
        assert!(job_words(Some(&job)).contains(game(GameId::Zzz).name));
        assert!(!job_words(Some(&job)).contains("42.7"));
        let paused = QueueJob { paused: true, ..job };
        assert_ne!(job_words(Some(&paused)), job_words(None));
        assert_eq!(job_words(None), t("tray.idle"));
    }

    #[test]
    fn the_installed_games_come_last_played_first() {
        let mut stores = Stores::default();
        stores.library.visible = vec![GameId::Zzz, GameId::Hsr, GameId::Genshin];
        stores.games.installed = vec![GameId::Zzz, GameId::Hsr, GameId::Genshin];
        let played =
            |when: &str| crate::views::ipc::PillStats { last_played: Some(when.to_string()), ..Default::default() };
        stores.playtime.data.pill.insert(game(GameId::Hsr).id.to_string(), played("2026-12-08T10:00:00Z"));
        stores.playtime.data.pill.insert(game(GameId::Genshin).id.to_string(), played("2026-12-01T10:00:00Z"));
        assert_eq!(games_by_last_play(&stores), vec![GameId::Hsr, GameId::Genshin, GameId::Zzz]);
        stores.games.installed = vec![GameId::Genshin];
        assert_eq!(games_by_last_play(&stores), vec![GameId::Genshin]);
    }
}
