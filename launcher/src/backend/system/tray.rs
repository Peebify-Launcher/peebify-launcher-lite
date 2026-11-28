// ------------ Tray Menu ------------
// The tray menu's content from backend state, what each entry does, and the icon's pixels.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use peebify_ui::thread::Ui;
use peebify_ui::tray::{Entry, Pixels, TrayEvent};
use serde_json::{json, Value};

use crate::backend::{library::game_profiles, BackendState};
use crate::views::lib::assets;
use super::host::{self, App};
use super::native;

const TOOLTIP: &str = "Peebify Launcher";
const ICON_ASSET: &str = "icons/app.png";
const SHOW_LABEL: &str = "Show Launcher";
const LAUNCH_LABEL: &str = "Launch a game";
const QUIT_LABEL: &str = "Quit";
const SHOW_ID: u32 = 1;
const QUIT_ID: u32 = 2;
const FIRST_LAUNCH_ID: u32 = 100;

// ------------ Menu Content ------------
// The facts the menu is built from, read on the caller's thread, and the entries they give: show, the games of the
// visible library with the ones that cannot start greyed, and quit.

pub(crate) struct Snapshot {
    pub visible: Vec<String>,
    pub installed: Vec<String>,
    pub blocked: Vec<String>,
}

// Reads which games are visible, installed and unable to start right now, for the menu.
pub(crate) fn snapshot(state: &BackendState) -> Snapshot {
    let visible: Vec<String> = match state.config.get("library.visible") {
        Value::Array(ids) => ids.iter().filter_map(|id| id.as_str()).map(str::to_string).collect(),
        _ => Vec::new(),
    };
    let installed: Vec<String> = listed(&visible)
        .into_iter()
        .filter(|id| state.config.get(&format!("games.{id}.gamePath")).as_str().is_some_and(|path| !path.is_empty()))
        .collect();
    let blocked = installed
        .iter()
        .filter(|id| {
            state.game.is_game_active_id(id)
                || state.engine.queue.launch_blocker(id).is_some()
                || state.game.update_left_unfinished(id)
        })
        .cloned()
        .collect();
    Snapshot { visible, installed, blocked }
}

// Builds the menu entries from the facts and gives the game ids in launch-entry order.
pub(crate) fn entries(snapshot: &Snapshot) -> (Vec<Entry>, Vec<String>) {
    let games = listed(&snapshot.visible);
    let launches = games
        .iter()
        .zip(FIRST_LAUNCH_ID..)
        .map(|(game, id)| Entry {
            enabled: snapshot.installed.contains(game) && !snapshot.blocked.contains(game),
            ..item(id, game_profiles::display_name(game_profiles::profile(game)))
        })
        .collect();
    let menu = vec![
        item(SHOW_ID, SHOW_LABEL),
        separator(),
        Entry { children: launches, ..item(0, LAUNCH_LABEL) },
        separator(),
        item(QUIT_ID, QUIT_LABEL),
    ];
    (menu, games)
}

// Keeps the known games of the visible list, or gives every game when none are known.
fn listed(visible: &[String]) -> Vec<String> {
    let known: Vec<String> =
        visible.iter().filter(|id| game_profiles::GAME_IDS.contains(&id.as_str())).cloned().collect();
    if known.is_empty() {
        game_profiles::GAME_IDS.iter().map(|id| (*id).to_string()).collect()
    } else {
        known
    }
}

// Makes an enabled menu entry with this id and label.
fn item(id: u32, label: &str) -> Entry {
    Entry { id, label: label.to_string(), enabled: true, ..Default::default() }
}

// Makes a separator line for the menu.
fn separator() -> Entry {
    Entry { separator: true, ..Default::default() }
}

// ------------ Icon And Menu ------------
// Making the tray window on the UI thread, adding and removing the icon on the caller's own thread, and posting a
// newer menu to the UI thread. The icon is the app.png built into the exe, so no file beside the exe is needed.

static READY: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Menu {
    host: Option<App>,
    games: Vec<String>,
}

// Makes the tray window on the UI thread and logs when it could not be made.
pub(crate) fn prepare(ui: &mut Ui) {
    let prepared = peebify_ui::tray::prepare(ui, on_event);
    READY.store(prepared, Ordering::SeqCst);
    if !prepared {
        log::error!("The tray window could not be made, so the launcher will minimize where it would hide.");
    }
}

// Tells whether the tray window was made.
pub(crate) fn ready() -> bool {
    READY.load(Ordering::SeqCst)
}

// Shows the tray icon with a fresh menu, failing when the tray window or icon is missing.
pub(crate) fn add(state: &BackendState) -> Result<(), String> {
    if !ready() {
        return Err("the tray window is not ready".to_string());
    }
    let icon = icon()?;
    update(state);
    if peebify_ui::tray::show(icon, TOOLTIP) {
        Ok(())
    } else {
        Err("the tray icon could not be made".to_string())
    }
}

// Rebuilds the menu from backend state and posts it to the UI thread without waiting.
pub(crate) fn update(state: &BackendState) {
    let (menu, games) = entries(&snapshot(state));
    let host = state.window.app().clone();
    native::post(move |ui| keep(ui, host, menu, games));
}

// Takes the tray icon away.
pub(crate) fn remove() {
    peebify_ui::tray::hide();
}

// Stores the app and game list beside the menu on the UI thread and sets the new menu.
fn keep(ui: &mut Ui, host: App, menu: Vec<Entry>, games: Vec<String>) {
    let kept = ui.slot::<Menu>();
    kept.host = Some(host);
    kept.games = games;
    peebify_ui::tray::set_menu(ui, menu);
}

// Gives the tray icon pixels, decoded once from the built-in app image.
fn icon() -> Result<&'static Pixels, String> {
    static ICON: OnceLock<Pixels> = OnceLock::new();
    if let Some(icon) = ICON.get() {
        return Ok(icon);
    }
    let pixels = decode(assets::get(ICON_ASSET))?;
    Ok(ICON.get_or_init(|| pixels))
}

// Decodes the built-in icon image into RGBA pixels, failing when it is missing or broken.
fn decode(png: Option<&[u8]>) -> Result<Pixels, String> {
    let png = png.ok_or_else(|| format!("{ICON_ASSET} is not built in"))?;
    let image = image::load_from_memory(png).map_err(|e| format!("tray icon load failed: {e}"))?.into_rgba8();
    let (width, height) = image.dimensions();
    Ok(Pixels { width, height, rgba: image.into_raw() })
}

// ------------ Menu Actions ------------
// What a click on the icon or a chosen entry does. Nothing is done while the launcher is leaving.

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Show,
    Quit,
    Launch(String),
}

// Maps a tray click or menu choice to show, quit or a game launch, or nothing while leaving.
fn action(event: TrayEvent, games: &[String], leaving: bool) -> Option<Action> {
    if leaving {
        return None;
    }
    match event {
        TrayEvent::Open | TrayEvent::Chosen(SHOW_ID) => Some(Action::Show),
        TrayEvent::Chosen(QUIT_ID) => Some(Action::Quit),
        TrayEvent::Chosen(id) => {
            let at = id.checked_sub(FIRST_LAUNCH_ID)? as usize;
            games.get(at).cloned().map(Action::Launch)
        }
    }
}

// Carries out what a tray click or menu choice asks for, launching games in the background.
fn on_event(ui: &mut Ui, event: TrayEvent) {
    let menu = ui.slot::<Menu>();
    let Some(app) = menu.host.clone() else {
        return;
    };
    let Some(state) = app.try_backend() else {
        return;
    };
    let leaving = native::exiting() || state.window.is_quitting();
    match action(event, &menu.games, leaving) {
        Some(Action::Show) => state.window.show_window(),
        Some(Action::Quit) => state.window.request_quit(),
        Some(Action::Launch(game_id)) => {
            let app = app.clone();
            host::spawn(async move {
                let game = app.backend().game.clone();
                let result = game.launch_game(Some(&game_id)).await;
                report_launch(&app, Some(&game_id), &result);
            });
        }
        None => {}
    }
}

// Tells the window and a background notice why a tray launch failed, staying quiet if the game runs.
fn report_launch(app: &App, target: Option<&str>, result: &Value) {
    if result["success"] == Value::Bool(true) {
        return;
    }
    let state = app.backend();
    let game_id = target
        .map(str::to_string)
        .unwrap_or_else(|| state.config.active_game_id());
    let profile = game_profiles::profile(&game_id);
    let error = result["error"]
        .as_str()
        .unwrap_or("The game could not be launched.");
    if state.game.is_game_active_id(game_profiles::profile_id(profile)) {
        log::info!("Tray launch skipped: {error}");
        return;
    }
    log::warn!("Tray launch failed: {error}");
    let _ = app
        .emit(
            "game-launch-failed",
            json!({ "gameId": game_profiles::profile_id(profile), "reason": error }),
        );
    super::platform::notify_if_backgrounded(
        app,
        &format!("{} did not start", game_profiles::display_name(profile)),
        error,
    );
}

// ------------ Tests ------------
// The menu's entries and actions from made-up facts, the icon's pixels from the built-in image, and a menu posted to
// a real UI thread that is busy. No test adds an icon.

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    const LONG_WAIT: Duration = Duration::from_secs(30);

    fn facts(visible: &[&str], installed: &[&str], blocked: &[&str]) -> Snapshot {
        let strings = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect();
        Snapshot { visible: strings(visible), installed: strings(installed), blocked: strings(blocked) }
    }

    fn name_of(game: &str) -> String {
        game_profiles::display_name(game_profiles::profile(game)).to_string()
    }

    fn launches(menu: &[Entry]) -> &[Entry] {
        &menu[2].children
    }

    #[test]
    fn the_tray_menu_lists_the_visible_library_in_its_order() {
        let [first, second, third, ..] = game_profiles::GAME_IDS;
        let (menu, games) = entries(&facts(&[third, "not-a-game", first, second], &[], &[]));
        assert_eq!(games, vec![third.to_string(), first.to_string(), second.to_string()]);
        let listed: Vec<(u32, String)> = launches(&menu).iter().map(|entry| (entry.id, entry.label.clone())).collect();
        assert_eq!(listed, vec![(100, name_of(third)), (101, name_of(first)), (102, name_of(second))]);
    }

    #[test]
    fn an_empty_library_list_shows_every_game() {
        let every: Vec<String> = game_profiles::GAME_IDS.iter().map(|id| id.to_string()).collect();
        for visible in [&[][..], &["not-a-game"][..]] {
            let (menu, games) = entries(&facts(visible, &[], &[]));
            assert_eq!(games, every);
            assert_eq!(launches(&menu).len(), every.len());
            for ((entry, game), id) in launches(&menu).iter().zip(&every).zip(100..) {
                assert_eq!((entry.id, &entry.label), (id, &name_of(game)));
            }
        }
    }

    #[test]
    fn an_uninstalled_game_is_greyed_not_hidden() {
        let [first, second, ..] = game_profiles::GAME_IDS;
        let (menu, games) = entries(&facts(&[first, second], &[second], &[]));
        assert_eq!(games.len(), 2);
        let enabled: Vec<bool> = launches(&menu).iter().map(|entry| entry.enabled).collect();
        assert_eq!(enabled, vec![false, true]);
        assert!(launches(&menu).iter().all(|entry| !entry.separator && entry.children.is_empty()));
    }

    #[test]
    fn a_running_queued_or_half_updated_game_is_greyed() {
        let [first, second, third, ..] = game_profiles::GAME_IDS;
        let (menu, _) = entries(&facts(&[first, second, third], &[first, second], &[second, third]));
        let enabled: Vec<bool> = launches(&menu).iter().map(|entry| entry.enabled).collect();
        assert_eq!(enabled, vec![true, false, false]);
    }

    #[test]
    fn show_and_quit_are_always_enabled() {
        let every = game_profiles::GAME_IDS;
        for snapshot in [facts(&[], &[], &[]), facts(&every, &every, &every), facts(&every, &[], &every)] {
            let (menu, _) = entries(&snapshot);
            assert!(menu[0].enabled && menu[2].enabled && menu[4].enabled);
            assert!(launches(&menu).iter().all(|entry| !entry.enabled));
        }
    }

    #[test]
    fn a_menu_id_names_its_game_and_unknown_ids_do_nothing() {
        let [first, second, third, ..] = game_profiles::GAME_IDS;
        let (menu, games) = entries(&facts(&[second, third, first], &[], &[]));
        for (entry, game) in launches(&menu).iter().zip(&games) {
            assert_eq!(action(TrayEvent::Chosen(entry.id), &games, false), Some(Action::Launch(game.clone())));
        }
        assert_eq!(action(TrayEvent::Chosen(100), &games, false), Some(Action::Launch(second.to_string())));
        assert_eq!(action(TrayEvent::Chosen(102), &games, false), Some(Action::Launch(first.to_string())));
        assert_eq!(action(TrayEvent::Chosen(1), &games, false), Some(Action::Show));
        assert_eq!(action(TrayEvent::Chosen(2), &games, false), Some(Action::Quit));
        assert_eq!(action(TrayEvent::Open, &games, false), Some(Action::Show));
        for unknown in [0, 3, 99, 103, 1000, u32::MAX] {
            assert_eq!(action(TrayEvent::Chosen(unknown), &games, false), None);
        }
        assert_eq!(action(TrayEvent::Chosen(100), &[], false), None);
    }

    #[test]
    fn the_tray_menu_text_and_tooltip_are_todays() {
        assert_eq!(TOOLTIP, "Peebify Launcher");
        let (menu, _) = entries(&facts(&[], &[], &[]));
        let shape: Vec<(u32, &str, bool, bool)> = menu
            .iter()
            .map(|entry| (entry.id, entry.label.as_str(), entry.separator, entry.children.is_empty()))
            .collect();
        assert_eq!(
            shape,
            vec![
                (1, "Show Launcher", false, true),
                (0, "", true, true),
                (0, "Launch a game", false, false),
                (0, "", true, true),
                (2, "Quit", false, true),
            ]
        );
    }

    #[test]
    fn the_tray_icon_comes_from_the_built_in_app_png_and_not_from_a_file() {
        let pixels = decode(assets::get(ICON_ASSET)).unwrap();
        assert!(pixels.width > 0 && pixels.height > 0);
        assert_eq!(pixels.rgba.len(), pixels.width as usize * pixels.height as usize * 4);
        assert!(icon().is_ok_and(|icon| icon.rgba == pixels.rgba));
        assert!(decode(None).is_err());
        assert!(decode(Some(b"not a png")).is_err());
    }

    #[test]
    fn a_tray_click_while_the_launcher_leaves_does_nothing() {
        let (menu, games) = entries(&facts(&[], &[], &[]));
        let mut events = vec![TrayEvent::Open, TrayEvent::Chosen(1), TrayEvent::Chosen(2)];
        events.extend(launches(&menu).iter().map(|entry| TrayEvent::Chosen(entry.id)));
        for event in events {
            assert_eq!(action(event, &games, true), None);
            assert!(action(event, &games, false).is_some());
        }
    }

    #[test]
    fn a_menu_rebuild_from_a_worker_returns_without_waiting() {
        let running = peebify_ui::thread::start(|_| {}).unwrap();
        assert!(running.wait_ready(LONG_WAIT));
        let (release, held) = mpsc::channel::<()>();
        let (entered, busy) = mpsc::channel::<()>();
        running.poster().post(move |_| {
            entered.send(()).unwrap();
            let _ = held.recv();
        });
        busy.recv_timeout(LONG_WAIT).unwrap();

        let poster = running.poster().clone();
        let worker = std::thread::spawn(move || {
            let [first, second, ..] = game_profiles::GAME_IDS;
            let (menu, games) = entries(&facts(&[second, first], &[first], &[]));
            let asked = Instant::now();
            poster.post(move |ui| keep(ui, App::new(), menu, games));
            asked.elapsed()
        });
        let took = worker.join().unwrap();
        assert!(took < Duration::from_secs(1));

        let (kept, read) = mpsc::channel();
        running.poster().post(move |ui| {
            let menu = ui.slot::<Menu>();
            kept.send((menu.host.is_some(), menu.games.clone())).unwrap();
        });
        assert!(read.recv_timeout(Duration::from_millis(100)).is_err());
        release.send(()).unwrap();
        let [first, second, ..] = game_profiles::GAME_IDS;
        assert_eq!(read.recv_timeout(LONG_WAIT).unwrap(), (true, vec![second.to_string(), first.to_string()]));
        assert!(running.stop(LONG_WAIT));
    }
}
