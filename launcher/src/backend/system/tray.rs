// ------------ Tray Menu ------------
// The tray icon's short right-click menu, its tooltip and its pixels from backend state, what each entry does, and the
// left click that opens the flyout.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use peebify_ui::thread::Ui;
use peebify_ui::tray::{Entry, Pixels, TrayEvent};
use serde_json::{json, Map, Value};

use crate::backend::BackendState;
use crate::backend::downloads::queue;
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util;
use crate::backend::system::host::{self, App};
use crate::views::assets;
use crate::views::text::{has, t, tv, Arg};

const ICON_ASSET: &str = "icons/app.png";
const SHOW_ID: u32 = 1;
const QUIT_ID: u32 = 2;
const FIRST_LAUNCH_ID: u32 = 100;
const MENU_GAMES: usize = 3;
const ADD_TRIES: u32 = 4;
const ADD_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(400);

// ------------ Menu Content ------------
// The facts the menu is built from, read on the caller's thread, and the entries they give: open, the three last played
// installed games of the library with the ones that cannot start greyed with their reason, and quit.

pub(crate) struct Snapshot {
    pub installed: Vec<String>,
    pub running: Vec<String>,
    pub updating: Vec<String>,
    pub quit_pending: bool,
}

// Reads the installed games, last played first, which of them run or update, and whether a quit waits.
pub(crate) fn snapshot(state: &BackendState) -> Snapshot {
    let visible: Vec<String> = match state.config.get("library.visible") {
        Value::Array(ids) => ids.iter().filter_map(|id| id.as_str()).map(str::to_string).collect(),
        _ => Vec::new(),
    };
    let mut installed: Vec<String> = listed(&visible)
        .into_iter()
        .filter(|id| state.config.get(&format!("games.{id}.gamePath")).as_str().is_some_and(|path| !path.is_empty()))
        .collect();
    let played = |id: &String| {
        state.config.get(&format!("games.{id}.playtime.mostRecentSession.startTime")).as_i64().unwrap_or(0)
    };
    installed.sort_by_key(|id| std::cmp::Reverse(played(id)));
    let running = installed.iter().filter(|id| state.game.is_game_active_id(id)).cloned().collect();
    let updating = installed
        .iter()
        .filter(|id| state.engine.queue.launch_blocker(id).is_some() || state.game.update_left_unfinished(id))
        .cloned()
        .collect();
    Snapshot { installed, running, updating, quit_pending: state.window.quit_pending() }
}

// Builds the menu entries from the facts and gives the game ids in launch-entry order.
pub(crate) fn entries(snapshot: &Snapshot) -> (Vec<Entry>, Vec<String>) {
    let games: Vec<String> = snapshot.installed.iter().take(MENU_GAMES).cloned().collect();
    let launches: Vec<Entry> = games
        .iter()
        .zip(FIRST_LAUNCH_ID..)
        .map(|(game, id)| {
            let name = game_profiles::display_name(game_profiles::profile(game)).to_string();
            let named = [("game", Arg::Text(name.clone()))];
            let (label, enabled) = if snapshot.running.contains(game) {
                (tv("tray.running", &named), false)
            } else if snapshot.updating.contains(game) {
                (tv("tray.updating", &named), false)
            } else {
                (name, true)
            };
            Entry { enabled, ..item(id, &label) }
        })
        .collect();
    let quit = if snapshot.quit_pending { t("tray.quitNow") } else { t("tray.quit") };
    let mut menu = vec![item(SHOW_ID, &t("tray.open")), separator()];
    if !launches.is_empty() {
        menu.extend(launches);
        menu.push(separator());
    }
    menu.push(item(QUIT_ID, &quit));
    (menu, games)
}

// Keeps the known games of the visible list, or gives every main game when none are known.
fn listed(visible: &[String]) -> Vec<String> {
    let known: Vec<String> =
        visible.iter().filter(|id| game_profiles::GAME_IDS.contains(&id.as_str())).cloned().collect();
    if known.is_empty() {
        let main = game_profiles::GAME_IDS.iter().filter(|id| !game_profiles::REGIONAL_IDS.contains(id));
        main.map(|id| (*id).to_string()).collect()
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

// ------------ Tooltip ------------
// One live fact: the download under way with its percent, the work a waiting quit still waits for, or the name.

// Returns the tooltip for the job under way, the work a waiting quit waits for, or the launcher's name.
fn tip(headline: Option<&queue::Headline>, quit_pending: bool, jobs_left: usize) -> String {
    if quit_pending {
        return match jobs_left {
            0 => t("tray.tipQuitAfterGame"),
            left => tv("tray.tipQuitAfter", &[("count", Arg::Number(left as f64))]),
        };
    }
    let Some(job) = headline else {
        return t("tray.tip");
    };
    let name = game_profiles::display_name(game_profiles::profile(&job.game_id)).to_string();
    if job.paused {
        return tv("tray.tipPaused", &[("game", Arg::Text(name))]);
    }
    let key = format!("tray.tipJob.{}", job.kind);
    let key = if has(&key) { key.as_str() } else { "tray.tipJobOther" };
    tv(key, &[("game", Arg::Text(name)), ("percent", Arg::Number(job.percent.floor()))])
}

// Sets the tray tooltip to the launcher's live fact.
pub(crate) fn refresh_tip(state: &BackendState) {
    let headline = queue::headline();
    peebify_ui::tray::set_tip(&tip(headline.as_ref(), state.window.quit_pending(), queue::jobs_left()));
}

// ------------ Icon And Menu ------------
// The tray window is made on the UI thread, the icon added and removed on the caller's thread, and menus posted to the
// UI thread. The icon is the built-in app.png at the small icon size, so no file beside the exe is needed.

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

// Shows the tray icon with a fresh menu, trying a few times, and fails when the tray window, icon or shell is missing.
pub(crate) fn add(state: &BackendState) -> Result<(), String> {
    if !ready() {
        return Err("the tray window is not ready".to_string());
    }
    let icon = icon()?;
    update(state);
    let tip = tip(queue::headline().as_ref(), state.window.quit_pending(), queue::jobs_left());
    for attempt in 0..ADD_TRIES {
        if attempt > 0 {
            std::thread::sleep(ADD_RETRY_DELAY);
        }
        if peebify_ui::tray::show(icon, &tip) {
            return Ok(());
        }
    }
    Err(format!("the shell refused the tray icon {ADD_TRIES} times"))
}

// Rebuilds the menu and the tooltip from backend state and posts the menu to the UI thread without waiting.
pub(crate) fn update(state: &BackendState) {
    let (menu, games) = entries(&snapshot(state));
    refresh_tip(state);
    let host = state.window.app().clone();
    host::post(move |ui| keep(ui, host, menu, games));
}

// Takes the tray icon away and closes the flyout with it.
pub(crate) fn remove() {
    peebify_ui::tray::hide();
    host::post(crate::views::flyout::close);
}

// Stores the app and game list beside the menu on the UI thread and sets the new menu.
fn keep(ui: &mut Ui, host: App, menu: Vec<Entry>, games: Vec<String>) {
    let kept = ui.slot::<Menu>();
    kept.host = Some(host);
    kept.games = games;
    peebify_ui::tray::set_menu(ui, menu);
}

// Gives the tray icon pixels, decoded once from the built-in app image at the small icon size.
fn icon() -> Result<&'static Pixels, String> {
    static ICON: OnceLock<Pixels> = OnceLock::new();
    if let Some(icon) = ICON.get() {
        return Ok(icon);
    }
    let pixels = decode(assets::get(ICON_ASSET), small_icon_side())?;
    Ok(ICON.get_or_init(|| pixels))
}

// Returns the side Windows draws small icons at, or 16 when it does not say.
fn small_icon_side() -> u32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};

    u32::try_from(unsafe { GetSystemMetrics(SM_CXSMICON) }).ok().filter(|side| *side > 0).unwrap_or(16)
}

// Decodes the built-in icon image into RGBA pixels of the given side, failing when it is missing or broken.
fn decode(png: Option<&[u8]>, side: u32) -> Result<Pixels, String> {
    let png = png.ok_or_else(|| format!("{ICON_ASSET} is not built in"))?;
    let image = image::load_from_memory(png).map_err(|e| format!("tray icon load failed: {e}"))?;
    let image = image.resize_exact(side, side, image::imageops::FilterType::Lanczos3).into_rgba8();
    let (width, height) = image.dimensions();
    Ok(Pixels { width, height, rgba: image.into_raw() })
}

// ------------ Menu Actions ------------
// What a click on the icon or a chosen entry does. Nothing is done while the launcher is leaving.

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Show,
    Flyout(peebify_ui::Px),
    Quit,
    Launch(String),
}

// Maps a tray click or menu choice to show, the flyout, quit or a game launch, or nothing while leaving.
fn action(event: TrayEvent, games: &[String], leaving: bool) -> Option<Action> {
    if leaving {
        return None;
    }
    match event {
        TrayEvent::Open | TrayEvent::Chosen(SHOW_ID) => Some(Action::Show),
        TrayEvent::Flyout(icon) => Some(Action::Flyout(icon)),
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
    let leaving = host::exiting() || state.window.is_quitting();
    match action(event, &menu.games, leaving) {
        Some(Action::Show) => {
            ui.after(std::time::Duration::ZERO, crate::views::flyout::close);
            state.window.show_window();
        }
        Some(Action::Flyout(icon)) => {
            ui.after(std::time::Duration::ZERO, move |ui| crate::views::flyout::toggle(ui, icon));
        }
        Some(Action::Quit) => state.window.request_quit(),
        Some(Action::Launch(game_id)) => launch_in_background(&app, game_id),
        None => {}
    }
}

// Starts a game in the background, as the tray, a shortcut or a link asks, reporting a launch that fails.
pub(super) fn launch_in_background(app: &App, game_id: String) {
    let app = app.clone();
    host::spawn(async move {
        let game = app.backend().game.clone();
        let result = game.launch_game(Some(&game_id)).await;
        report_launch(&app, Some(&game_id), &result);
    });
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
    let id = game_profiles::profile_id(profile);
    let _ = app.emit("game-launch-failed", json!({ "gameId": id, "reason": error }));
    let title = tv("app.launchFailed.title", &[("game", Arg::Text(game_profiles::display_name(profile).to_string()))]);
    let toast = super::platform::Toast::new(format!("launch-{id}"), title, error);
    super::platform::notify(app, toast.opens(super::platform::open_link("home", Some(id))));
}

// ------------ Interface State ------------
// What the interface keeps between runs that is not a setting: the last game, the download history and the
// notifications, in ui-state.json in the data folder. Wiping launcher data deletes it.

pub(crate) const FILE_NAME: &str = "ui-state.json";
const LIST_CAP: usize = 20;
const NOTIFICATIONS_CAP: usize = 50;

#[derive(Clone, Copy)]
enum Shape {
    Text,
    KeepFirst(usize),
}

const KEYS: [(&str, Shape); 3] = [
    ("activeGame", Shape::Text),
    ("downloadHistory", Shape::KeepFirst(LIST_CAP)),
    ("notifications", Shape::KeepFirst(NOTIFICATIONS_CAP)),
];

// Checks a value against its key's shape and caps its list, or refuses unknown keys.
fn fit(key: &str, value: Value) -> Option<Value> {
    let (_, shape) = KEYS.iter().find(|(name, _)| *name == key)?;
    match (*shape, value) {
        (Shape::Text, Value::String(text)) => Some(Value::String(text)),
        (Shape::KeepFirst(cap), Value::Array(mut items)) => {
            items.truncate(cap);
            Some(Value::Array(items))
        }
        _ => None,
    }
}

// Reads the stored state, dropping keys that do not fit, and starts empty when the file is unreadable.
fn load(path: &Path) -> Map<String, Value> {
    match fs_util::read_json_store(path) {
        Ok(Some(Value::Object(stored))) => stored
            .into_iter()
            .filter_map(|(key, value)| fit(&key, value).map(|value| (key, value)))
            .collect(),
        Ok(_) => Map::new(),
        Err(e) => {
            log::warn!("[ui-state] {e}, so the interface starts from its defaults");
            Map::new()
        }
    }
}

// ------------ The Store ------------
// A change is kept in memory at once and marked unsaved; the file is written later, off the interface's thread.

struct Store {
    dir: Option<PathBuf>,
    values: Option<Map<String, Value>>,
    unsaved: bool,
}

impl Store {
    // Makes an empty store with no data folder yet.
    const fn new() -> Self {
        Self { dir: None, values: None, unsaved: false }
    }

    // Points the store at a data folder and forgets what was loaded from the old one.
    fn set_dir(&mut self, dir: PathBuf) {
        self.dir = Some(dir);
        self.values = None;
        self.unsaved = false;
    }

    // Gives the state file's path, or nothing before the data folder is known.
    fn path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join(FILE_NAME))
    }

    // Gives the in-memory values, loading them from disk on first use.
    fn values(&mut self) -> &mut Map<String, Value> {
        let path = self.path();
        self.values
            .get_or_insert_with(|| path.map(|path| load(&path)).unwrap_or_default())
    }

    // Gives the stored value for a key, if any.
    fn get(&mut self, key: &str) -> Option<Value> {
        self.values().get(key).cloned()
    }

    // Stores a value in memory and tells whether a save is now needed, refusing wrong shapes.
    fn put(&mut self, key: &str, value: Value) -> Result<bool, String> {
        let value = fit(key, value)
            .ok_or_else(|| format!("{key} is not interface state, or its value has the wrong shape"))?;
        let values = self.values();
        if values.get(key) == Some(&value) {
            return Ok(false);
        }
        values.insert(key.to_string(), value);
        self.unsaved = self.dir.is_some();
        Ok(self.unsaved)
    }

    // Gives the file path and bytes to write when there are unsaved changes, clearing the mark.
    fn unsaved_file(&mut self) -> Option<(PathBuf, Vec<u8>)> {
        if !std::mem::take(&mut self.unsaved) {
            return None;
        }
        let path = self.path()?;
        match serde_json::to_vec_pretty(self.values()) {
            Ok(bytes) => Some((path, bytes)),
            Err(e) => {
                log::warn!("[ui-state] Could not write the interface state: {e}");
                None
            }
        }
    }

    // Empties the state and deletes the state file and its leftover temporary copies.
    fn wipe(&mut self) {
        self.values = Some(Map::new());
        self.unsaved = false;
        let Some(dir) = &self.dir else {
            return;
        };
        let leftovers = format!("{FILE_NAME}.");
        let files: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                name == FILE_NAME || name.starts_with(&leftovers)
            })
            .map(|entry| entry.path())
            .collect();
        for file in files {
            if let Err(e) = std::fs::remove_file(&file) {
                log::warn!("[ui-state] Could not delete {}: {e}", file.display());
            }
        }
    }
}

// Writes the state file atomically when there is something to write.
fn write(file: Option<(PathBuf, Vec<u8>)>) {
    if let Some((path, bytes)) = file {
        if let Err(e) = fs_util::write_atomic(&path, &bytes) {
            log::warn!("[ui-state] Could not keep the interface state: {e}");
        }
    }
}

// ------------ Saving ------------
// One write is queued at a time on the backend's blocking pool and takes whatever is newest when it runs; the exit
// writes what is left before the launcher ends.

static STORE: Mutex<Store> = Mutex::new(Store::new());
static WRITING: Mutex<()> = Mutex::new(());
static QUEUED: AtomicBool = AtomicBool::new(false);

// Runs the queued save and lets the next change queue another.
fn write_queued() {
    QUEUED.store(false, Ordering::SeqCst);
    flush();
}

// Sets the data folder the interface state lives in.
pub fn set_dir(dir: PathBuf) {
    STORE.lock().set_dir(dir);
}

// Gives the saved interface value for a key, if any.
pub fn get(key: &str) -> Option<Value> {
    STORE.lock().get(key)
}

// Keeps a value and queues one background save when it changed.
pub fn put(key: &str, value: Value) {
    match STORE.lock().put(key, value) {
        Ok(true) if !QUEUED.swap(true, Ordering::SeqCst) => {
            host::spawn_blocking(write_queued);
        }
        Ok(_) => {}
        Err(e) => log::warn!("[ui-state] Could not keep {key}: {e}"),
    }
}

// Writes any unsaved interface state now, one writer at a time.
pub fn flush() {
    let _turn = WRITING.lock();
    let file = STORE.lock().unsaved_file();
    write(file);
}

// Clears all interface state from memory and disk.
pub fn wipe() {
    let _turn = WRITING.lock();
    STORE.lock().wipe();
    log::info!("[ui-state] Interface state cleared");
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use serde_json::json;

    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Tray Menu Tests ------------
    // The menu's entries and actions from made-up facts, the tooltip's words, the icon's pixels from the built-in
    // image, and a menu posted to a real UI thread that is busy. No test adds an icon.

    const LONG_WAIT: Duration = Duration::from_secs(30);

    fn facts(installed: &[&str], running: &[&str], updating: &[&str]) -> Snapshot {
        let strings = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect();
        Snapshot {
            installed: strings(installed),
            running: strings(running),
            updating: strings(updating),
            quit_pending: false,
        }
    }

    fn name_of(game: &str) -> String {
        game_profiles::display_name(game_profiles::profile(game)).to_string()
    }

    fn launches(menu: &[Entry]) -> Vec<&Entry> {
        menu.iter().filter(|entry| entry.id >= FIRST_LAUNCH_ID).collect()
    }

    #[test]
    fn the_tray_menu_lists_the_installed_games_in_their_given_order() {
        let [first, second, third, ..] = game_profiles::GAME_IDS;
        let (menu, games) = entries(&facts(&[third, first, second], &[], &[]));
        assert_eq!(games, vec![third.to_string(), first.to_string(), second.to_string()]);
        let listed: Vec<(u32, String)> = launches(&menu).iter().map(|entry| (entry.id, entry.label.clone())).collect();
        assert_eq!(listed, vec![(100, name_of(third)), (101, name_of(first)), (102, name_of(second))]);
        assert!(launches(&menu).iter().all(|entry| entry.enabled && !entry.separator && entry.children.is_empty()));
        assert!(menu[2..5].iter().all(|entry| entry.id >= FIRST_LAUNCH_ID));
    }

    #[test]
    fn the_tray_menu_lists_only_the_three_last_played_games() {
        let [first, second, third, fourth, ..] = game_profiles::GAME_IDS;
        let (menu, games) = entries(&facts(&[fourth, third, second, first], &[], &[]));
        assert_eq!(games, vec![fourth.to_string(), third.to_string(), second.to_string()]);
        assert_eq!(launches(&menu).len(), 3);
        assert_eq!(menu.len(), 7);
    }

    #[test]
    fn an_unknown_library_list_falls_back_to_every_main_game() {
        let main = game_profiles::GAME_IDS.iter().filter(|id| !game_profiles::REGIONAL_IDS.contains(id));
        let every: Vec<String> = main.map(|id| id.to_string()).collect();
        assert_eq!(every.len(), 18);
        assert_eq!(listed(&[]), every);
        assert_eq!(listed(&["not-a-game".to_string()]), every);
        assert_eq!(listed(&["zzz".to_string(), "nope".to_string()]), vec!["zzz".to_string()]);
    }

    #[test]
    fn a_running_or_updating_game_is_greyed_with_its_reason() {
        let [first, second, third, ..] = game_profiles::GAME_IDS;
        let (menu, _) = entries(&facts(&[first, second, third], &[second], &[third]));
        let shown: Vec<(bool, String)> =
            launches(&menu).iter().map(|entry| (entry.enabled, entry.label.clone())).collect();
        let named = |game: &str| [("game", Arg::Text(name_of(game)))];
        assert_eq!(
            shown,
            vec![
                (true, name_of(first)),
                (false, tv("tray.running", &named(second))),
                (false, tv("tray.updating", &named(third))),
            ]
        );
        assert_ne!(shown[1].1, name_of(second));
    }

    #[test]
    fn open_and_quit_are_always_enabled_and_games_show_only_when_installed() {
        let every = game_profiles::GAME_IDS;
        let (menu, _) = entries(&facts(&[], &[], &[]));
        let ids: Vec<(u32, bool)> = menu.iter().map(|entry| (entry.id, entry.separator)).collect();
        assert_eq!(ids, vec![(SHOW_ID, false), (0, true), (QUIT_ID, false)]);
        assert!(menu[0].enabled && menu[2].enabled);
        let (menu, _) = entries(&facts(&every, &every, &[]));
        assert!(menu[0].enabled && menu[menu.len() - 1].enabled);
        assert_eq!(launches(&menu).len(), 3);
        assert!(launches(&menu).iter().all(|entry| !entry.enabled));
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
        let icon = peebify_ui::Px { x: 10, y: 20, w: 16, h: 16 };
        assert_eq!(action(TrayEvent::Flyout(icon), &games, false), Some(Action::Flyout(icon)));
        for unknown in [0, 3, 99, 103, 1000, u32::MAX] {
            assert_eq!(action(TrayEvent::Chosen(unknown), &games, false), None);
        }
        assert_eq!(action(TrayEvent::Chosen(100), &[], false), None);
    }

    #[test]
    fn the_tray_menu_words_come_from_the_language_files() {
        let (menu, _) = entries(&facts(&[], &[], &[]));
        let shape: Vec<(u32, String, bool)> =
            menu.iter().map(|entry| (entry.id, entry.label.clone(), entry.separator)).collect();
        assert_eq!(
            shape,
            vec![(1, t("tray.open"), false), (0, String::new(), true), (2, t("tray.quit"), false)]
        );
        let waiting = Snapshot { quit_pending: true, ..facts(&[], &[], &[]) };
        assert_eq!(entries(&waiting).0[2].label, t("tray.quitNow"));
        assert!(shape.iter().all(|(_, label, separator)| *separator || !label.starts_with("tray.")));
    }

    #[test]
    fn the_tooltip_names_the_job_under_way_or_the_wait_to_quit() {
        let job = |kind: &str, paused: bool| queue::Headline {
            game_id: "zzz".to_string(),
            kind: kind.to_string(),
            percent: 42.6,
            paused,
        };
        assert_eq!(tip(None, false, 0), t("tray.tip"));
        let downloading = tip(Some(&job("install", false)), false, 1);
        assert!(downloading.contains(&name_of("zzz")) && downloading.contains("42") && !downloading.contains("42.6"));
        assert_ne!(downloading, tip(Some(&job("repair", false)), false, 1));
        assert!(tip(Some(&job("strange", false)), false, 1).contains("42"));
        assert!(tip(Some(&job("install", true)), false, 1).contains(&name_of("zzz")));
        assert_eq!(tip(Some(&job("install", false)), true, 0), t("tray.tipQuitAfterGame"));
        assert_eq!(tip(None, true, 2), tv("tray.tipQuitAfter", &[("count", Arg::Number(2.0))]));
        assert_ne!(tip(None, true, 1), tip(None, true, 2));
    }

    #[test]
    fn the_tray_icon_comes_from_the_built_in_app_png_at_the_small_icon_size() {
        let pixels = decode(assets::get(ICON_ASSET), 16).unwrap();
        assert_eq!((pixels.width, pixels.height), (16, 16));
        assert_eq!(pixels.rgba.len(), 16 * 16 * 4);
        let side = small_icon_side();
        assert!(side > 0);
        assert!(icon().is_ok_and(|icon| icon.width == side && icon.height == side));
        assert!(decode(None, 16).is_err());
        assert!(decode(Some(b"not a png"), 16).is_err());
    }

    #[test]
    fn a_tray_click_while_the_launcher_leaves_does_nothing() {
        let (menu, games) = entries(&facts(game_profiles::GAME_IDS.as_slice(), &[], &[]));
        let icon = peebify_ui::Px { x: 0, y: 0, w: 16, h: 16 };
        let mut events = vec![TrayEvent::Open, TrayEvent::Flyout(icon), TrayEvent::Chosen(1), TrayEvent::Chosen(2)];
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
            let (menu, games) = entries(&facts(&[second, first], &[], &[]));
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

    // ------------ Interface State Tests ------------

    fn store_in(dir: &TempDir) -> Store {
        let mut store = Store::new();
        store.set_dir(dir.path().to_path_buf());
        store
    }

    fn put_and_save(store: &mut Store, key: &str, value: Value) {
        store.put(key, value).unwrap();
        write(store.unsaved_file());
    }

    fn on_disk(dir: &TempDir) -> Value {
        serde_json::from_slice(&std::fs::read(dir.path().join(FILE_NAME)).unwrap()).unwrap()
    }

    #[test]
    fn a_put_is_saved_and_read_back_by_the_next_run() {
        let dir = TempDir::new("ui-state-roundtrip");
        let mut store = store_in(&dir);
        assert_eq!(store.get("activeGame"), None);
        put_and_save(&mut store, "activeGame", json!("zzz"));
        assert_eq!(on_disk(&dir), json!({ "activeGame": "zzz" }));
        assert!(!dir.path().join(format!("{FILE_NAME}.tmp")).exists());

        let mut next = store_in(&dir);
        assert_eq!(next.get("activeGame"), Some(json!("zzz")));
        put_and_save(&mut next, "activeGame", json!("wuwa"));
        assert_eq!(store_in(&dir).get("activeGame"), Some(json!("wuwa")));
    }

    #[test]
    fn a_put_stays_in_memory_until_it_is_written_and_is_written_once() {
        let dir = TempDir::new("ui-state-unsaved");
        let mut store = store_in(&dir);
        assert_eq!(store.put("activeGame", json!("hsr")), Ok(true));
        assert_eq!(store.get("activeGame"), Some(json!("hsr")));
        assert!(!dir.path().join(FILE_NAME).exists());
        assert_eq!(store.put("activeGame", json!("hsr")), Ok(false));
        assert!(store.unsaved_file().is_some());
        assert!(store.unsaved_file().is_none());
        let mut memory_only = Store::new();
        assert_eq!(memory_only.put("activeGame", json!("hsr")), Ok(false));
        assert!(memory_only.unsaved_file().is_none());
    }

    #[test]
    fn unknown_keys_and_wrong_shapes_are_refused() {
        let dir = TempDir::new("ui-state-refused");
        let mut store = store_in(&dir);
        assert!(store.put("lastPage", json!("wuwa")).is_err());
        assert!(store.put("activeView", json!("mods")).is_err());
        assert!(store.put("activeGame", json!(["wuwa"])).is_err());
        assert!(store.put("downloadHistory", json!("x")).is_err());
        assert_eq!(store.get("lastPage"), None);
        assert!(store.unsaved_file().is_none());
        assert!(!dir.path().join(FILE_NAME).exists());
    }

    #[test]
    fn the_notifications_keep_their_newest_fifty() {
        let dir = TempDir::new("ui-state-notifications");
        let mut store = store_in(&dir);
        let items: Vec<Value> = (0..60).map(|n| json!({ "title": n })).collect();
        put_and_save(&mut store, "notifications", Value::Array(items));
        let kept = store.get("notifications").unwrap();
        assert_eq!(kept.as_array().map(Vec::len), Some(50));
        assert_eq!(kept[0], json!({ "title": 0 }));
        assert!(store.put("notifications", json!("x")).is_err());
    }

    #[test]
    fn the_history_keeps_its_newest_twenty() {
        let dir = TempDir::new("ui-state-caps");
        let mut store = store_in(&dir);
        let numbers: Vec<Value> = (0..25).map(|n| json!(n)).collect();
        put_and_save(&mut store, "downloadHistory", Value::Array(numbers));

        let history = store.get("downloadHistory").unwrap();
        assert_eq!(history, Value::Array((0..20).map(|n| json!(n)).collect()));
        assert_eq!(on_disk(&dir)["downloadHistory"], history);
    }

    #[test]
    fn a_file_edited_by_hand_or_by_an_older_launcher_loses_unknown_keys_and_is_capped() {
        let dir = TempDir::new("ui-state-load");
        let long: Vec<String> = (0..30).map(|n| format!("job-{n}")).collect();
        dir.write(
            FILE_NAME,
            json!({ "activeView": "settings", "activeGame": 3, "junk": true, "downloadHistory": long })
                .to_string()
                .as_bytes(),
        );
        let mut store = store_in(&dir);
        assert_eq!(store.get("activeView"), None);
        assert_eq!(store.get("activeGame"), None);
        assert_eq!(store.get("junk"), None);
        let history = store.get("downloadHistory").unwrap();
        assert_eq!(history.as_array().map(Vec::len), Some(20));
        assert_eq!(history[0], json!("job-0"));
        put_and_save(&mut store, "activeGame", json!("zzz"));
        assert!(on_disk(&dir).get("activeView").is_none());
    }

    #[test]
    fn a_damaged_file_starts_empty_and_is_replaced_on_the_next_write() {
        let dir = TempDir::new("ui-state-damaged");
        dir.write(FILE_NAME, b"{\"activeGame\":");
        let mut store = store_in(&dir);
        assert_eq!(store.get("activeGame"), None);
        put_and_save(&mut store, "activeGame", json!("wuwa"));
        assert_eq!(on_disk(&dir), json!({ "activeGame": "wuwa" }));
    }

    #[test]
    fn a_wipe_clears_memory_every_file_of_the_state_and_what_was_not_written_yet() {
        let dir = TempDir::new("ui-state-wipe");
        let mut store = store_in(&dir);
        put_and_save(&mut store, "activeGame", json!("wuwa"));
        store.put("downloadHistory", json!([1])).unwrap();
        dir.write(&format!("{FILE_NAME}.tmp"), b"{}");
        dir.write(&format!("{FILE_NAME}.corrupt-1"), b"{");
        dir.write("launcher-config.json", b"{}");

        store.wipe();
        assert!(store.unsaved_file().is_none());

        assert_eq!(store.get("activeGame"), None);
        let listing = || -> Vec<String> {
            std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        };
        let wanted = vec!["launcher-config.json".to_string()];
        let mut left = listing();
        for _ in 0..50 {
            if left == wanted {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            left = listing();
        }
        assert_eq!(left, wanted);
        assert_eq!(store_in(&dir).get("activeGame"), None);
    }

    #[test]
    fn without_a_folder_the_state_lives_in_memory_only() {
        let mut store = Store::new();
        store.put("activeGame", json!("zzz")).unwrap();
        assert_eq!(store.get("activeGame"), Some(json!("zzz")));
        store.wipe();
        assert_eq!(store.get("activeGame"), None);
    }
}
