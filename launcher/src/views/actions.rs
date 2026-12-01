// ------------ Actions And Loaders ------------
// The shared logic behind a game's buttons and the download queue's jobs, the latest-wins loader with the reads
// and preloads the pages open with, and the math behind the Playtime page.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use chrono::{Datelike, Days, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use peebify_ui::image::{self, ImageLook, Source};
use peebify_ui::thread::Ui;
use peebify_ui::window;
use serde_json::{json, Value};

use crate::views::app::{Cx, Screens};
use crate::views::assets::{icon_fallback, icon_src_for, MediaSrc};
use crate::views::data::{
    base_of, game, game_meta, is_managed, regions_of, supports_quick_repair, Game, GameId, Region, ResourceQuality,
};
use crate::views::dialogs::pictures;
use crate::views::gallery::tile_picture;
use crate::views::ipc::{
    self, check_game_update, check_resource_quality, clean_game_files, download_cancel, download_enqueue,
    game_config_keys, get_content_packs, get_default_install_path, get_disk_space, get_install_preview, get_mods_status,
    get_resource_quality, get_shader_overview, get_steam_install, last_repair_mode, list_mods, loader_settings_args,
    locate_game_install, mods_status, move_game, predownload_enqueue, preview_cleanup, repair_game, resource_quality,
    resume_install, steam_install, uninstall_game, whole_download_enqueue, ContentPack, DailyMap, DefaultInstallPath,
    DiskSpace, InstallPreview, QualityCheck, QualitySize, QueueJob, RepairMode, Reply, ResourceQualityInfo,
    SessionEntry, SteamInstall, DEFAULT_RESOURCE_QUALITY, ENDED_PHASES, RESOURCE_QUALITY_OPTIONS,
};
use crate::views::menus::SelectProps;
use crate::views::settings::{self, artwork_pictures};
use crate::views::settings_games::game_sources;
use crate::views::store::{self, refresh, refresh_profiles, Changed, Confirm, Notice, NotifType, Stores};
use crate::views::text::{fmt_bytes, fmt_clock_time, fmt_date, now_ms, pinned, t, tv, Arg, DateParts, TimeFormat};
use crate::views::{assets, layout, settings_games};

// ------------ Game Actions ------------
// The shared logic behind a game's buttons (update, repair, move, uninstall, locate, quality, region, Steam) and
// the rules for download queue jobs: what is active, what can pause or cancel, names, retries and stages.

// ------------ Game Buttons ------------
// The shared logic behind a game's buttons: update, repair, move, uninstall, locate an existing install, pick the
// download quality and the region, and add the game to Steam. Used by the home page, settings and the install dialog.

// Wraps a piece of text as a string variable.
fn text(value: &str) -> Arg {
    Arg::Text(value.to_string())
}

// Builds the single game name variable that notification strings take.
fn named(name: &str) -> [(&'static str, Arg); 1] {
    [("game", text(name))]
}

// Pushes a notification into the list and marks the notifications as changed.
fn push(stores: &mut Stores, kind: NotifType, title: String, text: String) {
    stores.notifications.push(Notice::new(kind, title, text), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// Shows a passing toast notification and marks the notifications as changed.
fn toast(stores: &mut Stores, kind: NotifType, title: String, text: String) {
    stores.notifications.toast(Notice::new(kind, title, text), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// ------------ Quality Check ------------
// What the quality check says: all of the selected quality's files are in place and it launches with them, they are in
// place but another quality launches, only some are there, or none are (naming the qualities that are on disk).

// Returns the on-screen name of a download quality, or its raw id when it has no option.
pub fn quality_label(quality: ResourceQuality) -> String {
    let option = RESOURCE_QUALITY_OPTIONS.iter().find(|option| option.value == quality);
    option.map_or_else(|| quality.as_str().to_string(), |option| option.label())
}

// Joins quality names into one phrase with the language's word for and.
fn join_labels(qualities: &[ResourceQuality]) -> String {
    qualities.iter().map(|quality| quality_label(*quality)).fold(String::new(), |first, second| {
        if first.is_empty() {
            second
        } else {
            tv("actions.game.joinAnd", &[("first", Arg::Text(first)), ("second", Arg::Text(second))])
        }
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualityNotice {
    pub kind: NotifType,
    pub title: String,
    pub text: String,
}

// Describes what the quality check found: all in place, another quality launches, some or none present.
pub fn describe_quality_check(check: &QualityCheck, game_name: &str) -> QualityNotice {
    let quality = quality_label(check.selected);
    let launch = quality_label(check.launch_with);
    let found = check.files.get(&check.selected);
    let whole = found.is_some_and(|found| found.total > 0.0 && found.present == found.total);
    let vars = [("game", text(game_name)), ("quality", text(&quality)), ("launch", text(&launch))];
    let said = |key: &str| tv(key, &vars);
    if whole && check.launch_with == check.selected {
        return QualityNotice {
            kind: NotifType::Success,
            title: said("maintenance.resourceQuality.check.okTitle"),
            text: said("maintenance.resourceQuality.check.okText"),
        };
    }
    if whole {
        return QualityNotice {
            kind: NotifType::Warning,
            title: said("maintenance.resourceQuality.check.behindTitle"),
            text: said("maintenance.resourceQuality.check.behindText"),
        };
    }
    if let Some(found) = found.filter(|found| found.present > 0.0) {
        let counts =
            [("quality", text(&quality)), ("present", Arg::Number(found.present)), ("total", Arg::Number(found.total))];
        return QualityNotice {
            kind: NotifType::Warning,
            title: said("maintenance.resourceQuality.check.incompleteTitle"),
            text: tv("maintenance.resourceQuality.check.incompleteText", &counts),
        };
    }
    let others: Vec<ResourceQuality> = check.on_disk.iter().copied().filter(|q| *q != check.selected).collect();
    let body = if others.is_empty() {
        said("maintenance.resourceQuality.check.missingNoneText")
    } else {
        let installed = [("quality", text(&quality)), ("installed", Arg::Text(join_labels(&others)))];
        tv("maintenance.resourceQuality.check.missingText", &installed)
    };
    let title = said("maintenance.resourceQuality.check.missingTitle");
    QualityNotice { kind: NotifType::Warning, title, text: body }
}

// ------------ Resource Quality ------------
// The quality a game downloads is the chosen one, HD unless set, unless its Steam copy locks it.
// The answer is kept per game and size flag, and a screen's own answer leads until a fresh one arrives.

#[derive(Default)]
struct Checking(HashSet<GameId>);

#[derive(Default)]
struct Answered(HashSet<(GameId, bool)>);

#[derive(Clone, Debug, PartialEq)]
pub struct QualityState {
    pub quality: ResourceQuality,
    pub steam_locked: bool,
    pub installed_label: String,
    pub loaded: bool,
    pub sizes: Option<HashMap<ResourceQuality, QualitySize>>,
    pub pending: bool,
    pub checking: bool,
    pub on_disk: Vec<ResourceQuality>,
}

// Builds a game's quality state, with the Steam copy's quality winning and pending when files differ.
fn quality_of(
    id: GameId,
    chosen: ResourceQuality,
    info: Option<&ResourceQualityInfo>,
    installed: bool,
    checking: bool,
) -> QualityState {
    let on_disk = info.map(|info| info.installed.clone()).unwrap_or_default();
    let steam = info.and_then(|info| info.steam_quality);
    let quality = steam.unwrap_or(chosen);
    QualityState {
        quality,
        steam_locked: steam.is_some(),
        installed_label: on_disk.iter().map(|q| quality_label(*q)).collect::<Vec<_>>().join(" + "),
        loaded: info.is_some(),
        sizes: info.and_then(|info| info.sizes.clone()),
        pending: installed && is_managed(id) && !on_disk.is_empty() && !on_disk.contains(&quality),
        checking,
        on_disk,
    }
}

// Returns a game's quality state, using the fresh answer once loaded and the preloaded one until then.
pub fn quality_state(
    cx: &mut Cx<'_>,
    id: GameId,
    installed: bool,
    with_sizes: bool,
    initial: Option<&ResourceQualityInfo>,
) -> QualityState {
    let chosen = cx.stores.customization.resource_quality.get(&id).copied().unwrap_or(DEFAULT_RESOURCE_QUALITY);
    let recalled = recall(cx.ui, &reads::resource_quality(id, with_sizes)).map(|raw| resource_quality(Some(raw)));
    let info = if cx.ui.slot::<Answered>().0.contains(&(id, with_sizes)) {
        recalled.or_else(|| initial.cloned())
    } else {
        initial.cloned().or(recalled)
    };
    let checking = cx.ui.slot::<Checking>().0.contains(&id);
    quality_of(id, chosen, info.as_ref(), installed, checking)
}

// Reads a game's quality info again, if the game offers a quality choice at all.
pub fn load_quality(cx: &mut Cx<'_>, id: GameId, with_sizes: bool) {
    if !game(id).resource_quality_choice {
        return;
    }
    cx.ui.slot::<Answered>().0.remove(&(id, with_sizes));
    fetch_remembered(cx, &reads::resource_quality(id, with_sizes), move |cx, _, _| {
        cx.ui.slot::<Answered>().0.insert((id, with_sizes));
        cx.stores.changed.insert(Changed::GAMES);
    });
}

// Saves the chosen download quality, unless the Steam copy locks it.
pub fn set_quality(cx: &mut Cx<'_>, id: GameId, quality: ResourceQuality, with_sizes: bool) {
    if !quality_state(cx, id, false, with_sizes, None).steam_locked {
        store::set_resource_quality(cx, id, quality);
    }
}

// Queues the download that switches a game to its chosen quality and tells it once queued.
pub fn apply_quality(cx: &mut Cx<'_>, id: GameId, with_sizes: bool) {
    let state = quality_state(cx, id, false, with_sizes, None);
    let (name, quality, from) = (game(id).name, quality_label(state.quality), join_labels(&state.on_disk));
    let on_queued = Box::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        let title = tv("actions.game.switchingQuality.title", &[("game", text(name)), ("quality", text(&quality))]);
        let said = tv("actions.game.switchingQuality.text", &[("quality", text(&quality)), ("from", text(&from))]);
        push(cx.stores, NotifType::Progress, title, said);
    });
    download_enqueue(cx, id, Some(on_queued));
}

// Checks a game's quality files on disk once at a time and tells what the check found.
pub fn check_quality(cx: &mut Cx<'_>, id: GameId, with_sizes: bool) {
    if !cx.ui.slot::<Checking>().0.insert(id) {
        return;
    }
    cx.stores.changed.insert(Changed::GAMES);
    let name = game(id).name;
    let quality = quality_label(quality_state(cx, id, false, with_sizes, None).quality);
    let title = tv("maintenance.resourceQuality.check.checkingTitle", &named(name));
    let said = tv("maintenance.resourceQuality.check.checkingText", &[("quality", Arg::Text(quality))]);
    toast(cx.stores, NotifType::Progress, title, said);
    check_resource_quality(cx, id, move |cx, _, result| {
        cx.ui.slot::<Checking>().0.remove(&id);
        cx.stores.changed.insert(Changed::GAMES);
        load_quality(cx, id, with_sizes);
        let notice = match result {
            Ok(check) => describe_quality_check(&check, name),
            Err(error) => QualityNotice {
                kind: NotifType::Warning,
                title: tv("maintenance.resourceQuality.check.failedTitle", &named(name)),
                text: error,
            },
        };
        push(cx.stores, notice.kind, notice.title, notice.text);
    });
}

// Tells whether the game's mods are on and force it to run in DirectX 11.
pub fn mods_force_dx11(ui: &mut Ui, id: GameId) -> bool {
    let status = recall(ui, &reads::mods_status(id)).map(|raw| mods_status(Some(raw)));
    status.is_some_and(|s| s.master_enabled && s.game_enabled && s.forces_dx11)
}

// Reads the game's mods status again so its DirectX 11 rule stays current.
pub fn load_mods_force_dx11(cx: &mut Cx<'_>, id: GameId) {
    fetch_remembered(cx, &reads::mods_status(id), |cx, _, _| cx.stores.changed.insert(Changed::MODS));
}

// ------------ Steam Install ------------
// Whether a game's install is a Steam copy, kept per game once read, with a page-preloaded answer used until then.

#[derive(Default)]
struct SteamInstalls(HashMap<GameId, SteamInstall>);

// Returns whether a game is a Steam copy, the read answer first and the preloaded one until then.
pub fn steam_of(ui: &mut Ui, id: GameId) -> Option<SteamInstall> {
    if let Some(known) = ui.slot::<SteamInstalls>().0.get(&id) {
        return Some(known.clone());
    }
    recall(ui, &reads::steam_install(id)).map(|raw| steam_install(Some(raw), true))
}

// Keeps a game's Steam install answer and marks the games as changed.
pub fn set_steam(cx: &mut Cx<'_>, id: GameId, info: SteamInstall) {
    cx.ui.slot::<SteamInstalls>().0.insert(id, info);
    cx.stores.changed.insert(Changed::GAMES);
}

// Asks the backend whether a game is a Steam copy and keeps the answer.
pub fn load_steam(cx: &mut Cx<'_>, id: GameId) {
    get_steam_install(cx, id, None, move |cx, _, info| set_steam(cx, id, info));
}

// ------------ Linked Installs ------------
// After an existing install is linked, a managed game gets a repair check (quick when it can), except the games whose
// files cannot be checked that way.

const SKIP_LINKED_CHECK: [GameId; 2] = [GameId::Bd2, GameId::Re1999];

// Returns the text that says the game has a job running.
pub fn job_active_blocker() -> String {
    t("actions.game.jobActiveBlocker")
}

// Returns the text that says a linked install was not checked.
pub fn linked_unchecked_text() -> String {
    t("actions.game.located.linkedUnchecked")
}

// Starts a repair check on a just-linked install and tells whether one started.
pub fn check_linked_install(cx: &mut Cx<'_>, id: GameId) -> bool {
    if SKIP_LINKED_CHECK.contains(&id) {
        return false;
    }
    repair_game(cx, id, supports_quick_repair(id), |_, _, _| {});
    true
}

// ------------ The Game's Actions ------------
// Uninstalling is blocked while the game runs or has a job, and a partial install can only be discarded.
// A Steam copy is uninstalled through Steam, and every action that changes files asks first.

pub struct GameActions {
    pub id: GameId,
    pub game: &'static Game,
    pub managed: bool,
    pub installed: bool,
    pub partial: bool,
    pub running: bool,
    pub job_active: bool,
    pub steam: Option<SteamInstall>,
    pub steam_copy: bool,
    pub uninstall_blocker: Option<String>,
}

// Returns the uninstall question's text, worded for a Steam copy and for installed mods.
fn uninstall_message(name: &str, steam_copy: bool, mod_count: usize) -> String {
    let counted = [("game", text(name)), ("count", Arg::Number(mod_count as f64))];
    match (steam_copy, mod_count) {
        (true, 0) => tv("actions.game.uninstall.steam", &counted),
        (true, _) => tv("actions.game.uninstall.steamMods", &counted),
        (false, 0) => t("actions.game.uninstall.files"),
        (false, _) => tv("actions.game.uninstall.filesMods", &counted),
    }
}

// Counts a game's installed mods, giving zero when the game has no mod support.
fn count_mods(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, usize) + 'static) {
    get_mods_status(cx, id, move |cx, _, status| {
        if !status.supports_mods {
            return then(cx, 0);
        }
        list_mods(cx, id, move |cx, _, listed| then(cx, listed.map_or(0, |mods| mods.len())));
    });
}

// Builds a confirm dialog with the given wording that runs the action when accepted.
fn confirm(
    title: String,
    message: String,
    label: String,
    danger: bool,
    on_confirm: impl Fn(&mut Cx<'_>) + 'static,
) -> Confirm {
    Confirm {
        title,
        message,
        confirm_label: Some(label),
        cancel_label: None,
        danger,
        on_confirm: Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| on_confirm(cx)),
    }
}

impl GameActions {
    // Reads a game's state for its buttons from the stores and its Steam answer.
    pub fn of(cx: &mut Cx<'_>, id: GameId) -> GameActions {
        let steam = steam_of(cx.ui, id);
        GameActions::read(cx.stores, id, steam)
    }

    // Builds a game's button state, with the reason uninstalling is blocked while it runs or has a job.
    fn read(stores: &Stores, id: GameId, steam: Option<SteamInstall>) -> GameActions {
        let game = game(id);
        let games = &stores.games;
        let installed = games.installed.contains(&id);
        let running = games.running.contains(&id);
        let job_active = stores.queue.jobs.iter().any(|job| job.game_id == id.as_str() && is_active_job(job));
        let uninstall_blocker = if running {
            Some(tv("actions.game.closeFirst", &named(game.name)))
        } else if job_active {
            Some(job_active_blocker())
        } else {
            None
        };
        GameActions {
            id,
            game,
            managed: is_managed(id),
            installed,
            partial: !installed && games.pending_installs.contains_key(&id),
            running,
            job_active,
            steam_copy: installed && steam.as_ref().is_some_and(|steam| steam.is_steam_install),
            steam,
            uninstall_blocker,
        }
    }

    // Checks a game for an update now and tells whether it is up to date or has one.
    pub fn check_updates(&self, cx: &mut Cx<'_>) {
        let (id, name) = (self.id, self.game.name);
        let title = tv("actions.game.checking.title", &named(name));
        toast(cx.stores, NotifType::Progress, title, t("actions.game.checking.text"));
        check_game_update(cx, id, true, move |cx, _, result| {
            let update = match result {
                Ok(update) => update,
                Err(error) => return push(cx.stores, NotifType::Warning, t("actions.game.checkFailed"), error),
            };
            store::set_update(cx.stores, id, update.available, Some(update.versions));
            if !update.available {
                let said = tv("actions.game.upToDate.text", &named(name));
                return toast(cx.stores, NotifType::Success, t("actions.game.upToDate.title"), said);
            }
            let said = tv("actions.game.updateAvailable.text", &named(name));
            push(cx.stores, NotifType::Info, t("actions.game.updateAvailable.title"), said);
        });
    }

    // Queues a quick repair of the game and tells once it is queued.
    pub fn quick_repair(&self, cx: &mut Cx<'_>) {
        let name = self.game.name;
        repair_game(cx, self.id, true, move |cx, _, queued| {
            if queued {
                let title = tv("actions.game.quickRepair.title", &named(name));
                push(cx.stores, NotifType::Progress, title, t("actions.game.quickRepair.text"));
            }
        });
    }

    // Asks first, then queues a full repair of the game and tells once it is queued.
    pub fn confirm_full_repair(&self, cx: &mut Cx<'_>) {
        let (id, name) = (self.id, self.game.name);
        let title = tv("actions.game.fullRepair.title", &named(name));
        let repair = move |cx: &mut Cx<'_>| {
            repair_game(cx, id, false, move |cx, _, queued| {
                if queued {
                    let title = tv("actions.game.repairing.title", &named(name));
                    push(cx.stores, NotifType::Progress, title, t("actions.game.repairing.text"));
                }
            });
        };
        let message = t("actions.game.fullRepair.message");
        let ask = confirm(title, message, t("actions.game.fullRepair.confirm"), false, repair);
        store::open_confirm(cx.stores, ask);
    }

    // Links an existing install of the game picked by the user, then checks it when managed.
    pub fn locate(&self, cx: &mut Cx<'_>) {
        let (id, name, managed) = (self.id, self.game.name, self.managed);
        locate_game_install(cx, id, move |cx, _, located| {
            if !located.ok {
                if let Some(error) = located.error.filter(|error| !error.is_empty()) {
                    push(cx.stores, NotifType::Warning, tv("actions.game.locateFailed", &named(name)), error);
                }
                return;
            }
            store::hydrate_customization(cx, |_, _| {});
            fetch_remembered(cx, &reads::install_path_health(id), |cx, _, _| cx.stores.changed.insert(Changed::GAMES));
            if !cx.stores.games.installed.contains(&id) {
                let mut installed = cx.stores.games.installed.clone();
                installed.push(id);
                cx.stores.games.set_installed(installed);
                cx.stores.changed.insert(Changed::GAMES);
            }
            get_steam_install(cx, id, None, move |cx, _, info| {
                set_steam(cx, id, info);
                let checking = managed && check_linked_install(cx, id);
                let said = match (checking, managed) {
                    (true, _) => t("actions.game.located.checking"),
                    (false, true) => linked_unchecked_text(),
                    (false, false) => t("actions.game.located.linked"),
                };
                push(cx.stores, NotifType::Success, tv("actions.game.located.title", &named(name)), said);
            });
        });
    }

    // Asks first, then moves the game's files to a new folder.
    pub fn confirm_move(&self, cx: &mut Cx<'_>) {
        let id = self.id;
        let title = tv("actions.game.move.title", &named(self.game.name));
        let ask = confirm(title, t("actions.game.move.message"), t("actions.game.move.confirm"), false, move |cx| {
            move_game(cx, id);
        });
        store::open_confirm(cx.stores, ask);
    }

    // Asks first, then discards a partial install's downloaded files.
    fn confirm_discard(&self, cx: &mut Cx<'_>) {
        let (id, name) = (self.id, self.game.name);
        let title = tv("actions.game.discard.title", &named(name));
        let discard = move |cx: &mut Cx<'_>| {
            let title = tv("actions.game.discarding.title", &named(name));
            push(cx.stores, NotifType::Progress, title, t("actions.game.discarding.text"));
            uninstall_game(cx, id, move |cx, _, ok| {
                if ok && cx.stores.games.pending_installs.remove(&id).is_some() {
                    cx.stores.changed.insert(Changed::GAMES);
                }
            });
        };
        let message = t("actions.game.discard.message");
        let ask = confirm(title, message, t("actions.game.discard.confirm"), true, discard);
        store::open_confirm(cx.stores, ask);
    }

    // Asks first, worded with its mod count, then uninstalls the game or discards a partial install.
    pub fn confirm_uninstall(&self, cx: &mut Cx<'_>) {
        if self.partial {
            return self.confirm_discard(cx);
        }
        let (id, name, steam_copy) = (self.id, self.game.name, self.steam_copy);
        count_mods(cx, id, move |cx, mod_count| {
            let title = tv("actions.game.uninstall.title", &named(name));
            let message = uninstall_message(name, steam_copy, mod_count);
            let ask = confirm(title, message, t("common.uninstall"), true, move |cx| {
                let title = tv("actions.game.uninstalling.title", &named(name));
                let steam = t("actions.game.uninstalling.textSteam");
                let said = if steam_copy { steam } else { t("actions.game.uninstalling.text") };
                push(cx.stores, NotifType::Progress, title, said);
                uninstall_game(cx, id, |_, _, _| {});
            });
            store::open_confirm(cx.stores, ask);
        });
    }
}

// ------------ Region Choice ------------
// A game's sidebar place shows its main entry (Global) or one of its regions, each with its own install. The choice
// lists Global first, then the ready regions, marking each one installed; it waits while the shown entry is busy.

// Lists the entries a game's place can show as wire id and label, or nothing when the game has no ready region.
pub fn region_options(id: GameId, ready: &[GameId], installed: &[GameId]) -> Option<Vec<(String, String)>> {
    let base = base_of(id);
    let regions: Vec<&Region> = regions_of(base).filter(|entry| ready.contains(&entry.id) || entry.id == id).collect();
    if regions.is_empty() {
        return None;
    }
    let marked = |entry: GameId, name: String| match installed.contains(&entry) {
        true => tv("games.regions.installed", &[("region", Arg::Text(name))]),
        false => name,
    };
    let global = (base.as_str().to_string(), marked(base, t("games.regions.global")));
    let listed = regions.iter().map(|entry| (entry.id.as_str().to_string(), marked(entry.id, t(entry.label))));
    Some([global].into_iter().chain(listed).collect())
}

// Returns the region dropdown for the entry a place shows, disabled while it runs or has a job, or nothing.
pub fn region_select(stores: &Stores, id: GameId, blocked: bool) -> Option<SelectProps> {
    let options = region_options(id, &stores.library.ready_regions, &stores.games.installed)?;
    let (value, aria) = (id.as_str().to_string(), Some(t("maintenance.region.title")));
    Some(SelectProps { value, options, disabled: blocked, aria })
}

// Shows the picked entry in its game's sidebar place and makes it the active game, when it is a known id.
pub fn pick_region(cx: &mut Cx<'_>, value: &str) {
    if let Ok(id) = value.parse::<GameId>() {
        store::switch_region(cx, id);
    }
}

// ------------ Clean-up and Whole Downloads ------------
// A clean-up first lists the files it would remove and asks; an update too old to patch asks before it downloads the
// whole game again.

const LISTED_MOST: usize = 200;

// Lists what a clean-up of the game would remove and asks first, or says there is nothing to remove.
pub fn confirm_clean_up(cx: &mut Cx<'_>, id: GameId) {
    let name = game(id).name;
    toast(cx.stores, NotifType::Progress, tv("actions.game.cleanUp.title", &named(name)), t("actions.game.cleanUp.checking"));
    preview_cleanup(cx, id, move |cx, _, preview| {
        let Some(preview) = preview else {
            return;
        };
        let title = tv("actions.game.cleanUp.title", &named(name));
        if preview.paths.is_empty() {
            return toast(cx.stores, NotifType::Success, title, tv("app.jobDone.text.cleanup", &named(name)));
        }
        let count = preview.paths.len();
        let sized = [("count", Arg::Number(count as f64)), ("size", text(&fmt_bytes(preview.bytes)))];
        let message = tv("actions.game.cleanUp.message", &sized);
        let mut listed: Vec<String> = preview.paths.iter().take(LISTED_MOST).cloned().collect();
        if count > LISTED_MOST {
            listed.push(tv("actions.game.cleanUp.more", &[("count", Arg::Number((count - LISTED_MOST) as f64))]));
        }
        let paths = preview.paths;
        let clean = move |cx: &mut Cx<'_>| clean_game_files(cx, id, paths.clone());
        let ask = confirm(title, message, t("maintenance.repair.cleanUp"), true, clean);
        store::open_listed_confirm(cx.stores, ask, listed);
    });
}

// Asks before an update too old to patch downloads the whole game again, naming what it fetches.
pub fn confirm_whole_download(cx: &mut Cx<'_>, id: GameId, bytes: f64) {
    let title = tv("actions.game.tooOld.title", &named(game(id).name));
    let message = tv("actions.game.tooOld.message", &[("size", text(&fmt_bytes(bytes)))]);
    let ask = confirm(title, message, t("common.update"), false, move |cx| whole_download_enqueue(cx, id));
    store::open_confirm(cx.stores, ask);
}

// ------------ Add to Steam ------------
// The game menu's Add to Steam action, answered with a passing notice.

// Adds the game to each Steam library on this PC, saying whether it was added or already there.
pub fn add_to_steam(cx: &mut Cx<'_>, id: GameId) {
    let args = vec![serde_json::json!(id.as_str())];
    let label = Some("actions.failed.addToSteam");
    super::ipc::action(cx, label, "add-to-steam", args, move |cx, _, reply| {
        if !reply.ok() {
            return;
        }
        let name = named(game(id).name);
        let (title, text) = match reply.get::<u64>("added") {
            Some(0) => (t("home.quickSettings.steamAlready"), tv("home.quickSettings.steamAlreadyText", &name)),
            _ => (t("home.quickSettings.steamAdded"), tv("home.quickSettings.steamAddedText", &name)),
        };
        toast(cx.stores, NotifType::Success, title, text);
    });
}

// ------------ Download Jobs ------------
// Rules for download queue jobs: whether one is still active, can be paused or cancelled, what to call it on screen,
// how to retry or cancel it, and how far along its stages it is.

// ------------ Job Helpers ------------
// Is a job still active, can it be paused or cancelled, what to call it on screen, and how to retry it after a
// failure.

// Tells whether a queue job has not yet reached an ended phase.
pub fn is_active_job(job: &QueueJob) -> bool {
    !ENDED_PHASES.contains(&job.phase.as_str())
}

// Returns the string key for a job's working phase, or nothing for a phase without one.
fn phase_key(phase: &str) -> Option<&'static str> {
    match phase {
        "verifying" => Some("stages.phase.verifying"),
        "scanning" => Some("stages.phase.checking"),
        "downloading" => Some("stages.phase.downloading"),
        "patching" => Some("stages.phase.patching"),
        "extracting" => Some("stages.phase.extracting"),
        "finalizing" | "installing" | "validating" | "moving" => Some("stages.phase.finalizing"),
        "repairing" => Some("stages.phase.repairing"),
        _ => None,
    }
}

// Returns the phase text a job shows, with waiting, paused and held states ahead of its phase.
pub fn phase_label(job: &QueueJob) -> String {
    if job.parked {
        return t("stages.phase.waiting");
    }
    if job.paused {
        return t("stages.phase.paused");
    }
    if job.waiting_network {
        return t("stages.phase.waitingNetwork");
    }
    if job.held_for_game {
        return t("stages.phase.heldForGame");
    }
    if job.checking {
        return t("stages.phase.checking");
    }
    match job.phase.as_str() {
        "queued" => return t("stages.phase.queued"),
        "done" => return t("stages.phase.done"),
        "cancelled" => return t("stages.phase.cancelled"),
        "deferred" => return t("stages.phase.deferred"),
        "error" => return t("stages.phase.error"),
        _ => {}
    }
    match job.kind.as_str() {
        "move" if job.phase == "moving" => t("stages.phase.removingOldCopy"),
        "move" => t("stages.phase.transferring"),
        "uninstall" => t("stages.phase.removing"),
        "cleanup" => t("stages.phase.cleaningUp"),
        "verify" => t("stages.phase.verifying"),
        "repair" => match phase_key(&job.phase) {
            None | Some("stages.phase.downloading") => t("stages.phase.verifying"),
            Some(key) => t(key),
        },
        _ => phase_key(&job.phase).map_or_else(|| job.phase.clone(), t),
    }
}

// Tells whether a job kind downloads game files, meaning an install, an update or a pre-download.
fn is_download_kind(kind: &str) -> bool {
    kind == "install" || kind == "update" || kind == "predownload"
}

// Tells whether a phase is past the point where a job can still pause, like extracting.
fn is_unpausable_phase(phase: &str) -> bool {
    phase == "extracting" || phase == "finalizing"
}

// Tells whether a download or repair job can pause now, never while extracting, finalizing or parked.
pub fn can_pause_job(job: &QueueJob) -> bool {
    (is_download_kind(&job.kind) || job.kind == "repair") && !is_unpausable_phase(&job.phase) && !job.parked
}

// Tells whether a job can be cancelled, which a move can no longer be once it removes the old copy.
pub fn can_cancel_job(job: &QueueJob) -> bool {
    is_download_kind(&job.kind)
        || job.kind == "repair"
        || job.kind == "cleanup"
        || (job.kind == "move" && job.phase != "moving")
}

// Tells whether an install or update is downloading right now and not paused.
pub fn is_job_downloading(job: &QueueJob) -> bool {
    is_download_kind(&job.kind) && job.phase == "downloading" && !job.paused
}

// Tells whether a job is in its patching phase.
pub fn is_patching(job: &QueueJob) -> bool {
    job.phase == "patching"
}

// Returns a copy of the job with its kind replaced.
pub fn with_kind(job: &QueueJob, kind: &str) -> QueueJob {
    QueueJob { kind: kind.to_string(), ..job.clone() }
}

// Returns the job the queue is working on, skipping queued, parked and ended ones.
pub fn current_job(jobs: &[QueueJob]) -> Option<&QueueJob> {
    jobs.iter().find(|job| is_active_job(job) && job.phase != "queued" && !job.parked)
}

// Tells whether starting a download or repair now would pause the job currently running.
pub fn start_now_pauses(current: Option<&QueueJob>, kind: Option<&str>) -> bool {
    match (current, kind) {
        (Some(current), Some(kind)) => {
            (is_download_kind(kind) || kind == "repair") && !is_unpausable_phase(&current.phase)
        }
        _ => false,
    }
}

// Tells whether a failed job of this kind offers a retry.
pub fn can_retry_kind(kind: &str) -> bool {
    is_download_kind(kind) || kind == "repair" || kind == "cleanup"
}

// Retries a failed job, repairing in its last mode, cleaning up, updating or resuming the install.
pub fn retry_job(cx: &mut Cx<'_>, game_id: &str, kind: &str) {
    let Ok(id) = game_id.parse::<GameId>() else {
        return;
    };
    if kind == "repair" {
        let quick =
            last_repair_mode(cx, id).map_or_else(|| supports_quick_repair(id), |mode| mode == RepairMode::Quick);
        repair_game(cx, id, quick, |_, _, _| {});
        return;
    }
    if kind == "cleanup" {
        confirm_clean_up(cx, id);
        return;
    }
    if kind == "predownload" {
        predownload_enqueue(cx, id);
        return;
    }
    if !is_download_kind(kind) {
        return;
    }
    if cx.stores.games.installed.contains(&id) {
        download_enqueue(cx, id, None);
        return;
    }
    if let Some(pending) = cx.stores.games.pending_installs.get(&id).cloned() {
        resume_install(cx, id, &pending);
        return;
    }
    store::open_install(cx, id);
}

// ------------ Job Stages ------------
// A patched update's download, patching and remaining download arrive as one Download stage percent.
// While the update patches, that Download stage is named Patch on screen.

pub struct JobStage {
    pub id: &'static str,
    label: &'static str,
    pub weight: f64,
}

impl JobStage {
    // Returns the stage's name in the current language.
    pub fn label(&self) -> String {
        t(self.label)
    }
}

// Builds a job stage from its id, label key and share of the overall percent.
const fn stage(id: &'static str, label: &'static str, weight: f64) -> JobStage {
    JobStage { id, label, weight }
}

static DOWNLOAD_STAGES: [JobStage; 3] = [
    stage("check", "stages.check", 18.0),
    stage("download", "common.download", 58.0),
    stage("finalize", "stages.finalize", 24.0),
];

static REPAIR_STAGES: [JobStage; 3] = [
    stage("scan", "stages.scan", 16.0),
    stage("verify", "stages.verify", 46.0),
    stage("replace", "stages.replace", 38.0),
];

static MOVE_STAGES: [JobStage; 1] = [stage("transfer", "stages.transfer", 100.0)];

static CLEANUP_STAGES: [JobStage; 1] = [stage("cleanup", "stages.cleanup", 100.0)];

static REMOVE_STAGES: [JobStage; 1] = [stage("remove", "common.remove", 100.0)];

// Returns the stages a job of this kind goes through, the download stages by default.
pub fn stages_for(kind: &str) -> &'static [JobStage] {
    match kind {
        "repair" => &REPAIR_STAGES,
        "move" => &MOVE_STAGES,
        "cleanup" => &CLEANUP_STAGES,
        "uninstall" => &REMOVE_STAGES,
        _ => &DOWNLOAD_STAGES,
    }
}

// Returns the stage ids a phase can belong to, in the order to look for them.
fn phase_stages(phase: &str) -> &'static [&'static str] {
    match phase {
        "scanning" => &["check", "verify"],
        "downloading" | "patching" => &["download", "transfer"],
        "repairing" => &["replace", "finalize"],
        "verifying" | "validating" => &["verify", "finalize"],
        "extracting" | "installing" => &["finalize", "replace"],
        "finalizing" => &["finalize"],
        "moving" => &["transfer", "finalize"],
        _ => &[],
    }
}

const PREPARING_STAGES: [&str; 3] = ["check", "download", "transfer"];

// Returns the index of a job's current stage, minus one while queued and the count once done.
pub fn stage_index_for(job: &QueueJob, stages: &[JobStage]) -> isize {
    match job.phase.as_str() {
        "queued" => return -1,
        "done" => return stages.len() as isize,
        _ => {}
    }
    let preparing = job.phase == "downloading" && job.total <= 0.0 && job.percent <= 0.0;
    let candidates: &[&str] = if preparing { &PREPARING_STAGES } else { phase_stages(&job.phase) };
    candidates.iter().find_map(|id| stages.iter().position(|stage| stage.id == *id)).map_or(0, |index| index as isize)
}

// Returns a stage's name for a job, calling the download stage Patch while it patches.
pub fn stage_label(job: &QueueJob, stage: &JobStage) -> String {
    match stage.id {
        "download" if is_patching(job) => t("stages.patch"),
        _ => stage.label(),
    }
}

// Returns the job's percent within its current stage, held between 0 and 100.
pub fn stage_percent(job: &QueueJob) -> f64 {
    job.percent.clamp(0.0, 100.0)
}

// Returns how far along all its weighted stages a job is, as a percent.
pub fn overall_percent(job: &QueueJob, kind: &str) -> f64 {
    let stages = stages_for(kind);
    let index = stage_index_for(job, stages);
    if index < 0 {
        return 0.0;
    }
    let total: f64 = stages.iter().map(|stage| stage.weight).sum();
    if total <= 0.0 {
        return 0.0;
    }
    let index = index as usize;
    if index >= stages.len() {
        return 100.0;
    }
    let done: f64 = stages[..index].iter().map(|stage| stage.weight).sum();
    (done + stages[index].weight * stage_percent(job) / 100.0) / total * 100.0
}

// ------------ Cancel Job ------------
// Cancels a download or other queue job. Installs ask first, because cancelling throws away the files downloaded so
// far.

// Cancels a queue job, asking first for an install since that throws away its downloaded files.
pub fn request_cancel_job(cx: &mut Cx<'_>, job: &QueueJob) {
    let kind = job.base_kind_or_kind().to_string();
    if kind != "install" {
        download_cancel(cx, &job.id, &kind);
        return;
    }
    let (id, game) = (job.id.clone(), game_meta(Some(&job.game_id)).name);
    let confirm = Confirm {
        title: tv("actions.cancelInstall.title", &[("game", Arg::Text(game))]),
        message: t("actions.cancelInstall.message"),
        confirm_label: Some(t("actions.cancelInstall.confirm")),
        cancel_label: Some(Some(t("actions.cancelInstall.keep"))),
        danger: true,
        on_confirm: Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| download_cancel(cx, &id, &kind)),
    };
    store::open_confirm(cx.stores, confirm);
}

// ------------ Loaders ------------
// The latest-wins loader, the remembered reads pages open with, and the preloads that fetch and decode what the
// pages and the install dialog show ahead of time, so each opens at its final size.

// ------------ Screen Loaders ------------
// The latest-wins loader a screen keeps for a value it reads, and the remembered reads pages open with: each read's
// last answer kept under a key, so a page opens at its final size and quietly takes the fresh answer.

// ------------ Latest-Wins Loader ------------
// Each ask takes a number; only the answer to the newest ask is kept, and nothing is shown until it is in.

pub struct Load<T> {
    asked: u64,
    value: Option<(u64, T)>,
}

impl<T> Default for Load<T> {
    // Returns a loader that has not been asked anything yet.
    fn default() -> Self {
        Load { asked: 0, value: None }
    }
}

impl<T> Load<T> {
    // Starts a new ask and returns its number, hiding any older answer.
    pub fn ask(&mut self) -> u64 {
        self.asked += 1;
        self.asked
    }

    // Keeps the answer only when it belongs to the newest ask, and tells whether it did.
    pub fn answer(&mut self, asked: u64, value: T) -> bool {
        let newest = asked == self.asked;
        if newest {
            self.value = Some((asked, value));
        }
        newest
    }

    // Returns the answer to the newest ask, or none while it is still out.
    pub fn get(&self) -> Option<&T> {
        self.value.as_ref().filter(|(asked, _)| *asked == self.asked).map(|(_, value)| value)
    }
}

// ------------ Remembered Reads ------------
// A read is a key, a channel and its arguments, and its raw reply is kept for the ipc readers.
// Only a key's newest fetch replaces its answer, and a failed read keeps the last good one.

#[derive(Clone, Debug, PartialEq)]
pub struct Remembered {
    pub key: String,
    pub channel: &'static str,
    pub args: Vec<Value>,
}

#[derive(Default)]
struct Answers {
    answers: HashMap<String, Value>,
    latest: HashMap<String, u64>,
    warming: HashSet<String>,
    seq: u64,
}

impl Answers {
    // Marks a new fetch as the newest for its key and returns its number.
    fn begin(&mut self, key: &str) -> u64 {
        self.seq += 1;
        self.latest.insert(key.to_string(), self.seq);
        self.seq
    }

    // Keeps a fetch's answer only if it is the key's newest and did not fail.
    fn settle(&mut self, key: &str, seq: u64, answer: Option<&Value>) {
        if let Some(answer) = answer.filter(|_| self.latest.get(key) == Some(&seq)) {
            self.answers.insert(key.to_string(), answer.clone());
        }
    }

    // Tells whether a warm-up should start, only when nothing is kept or running for the key.
    fn warms(&mut self, key: &str) -> bool {
        !self.answers.contains_key(key) && self.warming.insert(key.to_string())
    }

    // Tells whether a refresh should start, only when no read for the key is running.
    fn refreshes(&mut self, key: &str) -> bool {
        self.warming.insert(key.to_string())
    }
}

// Reads the remembered read afresh, keeps a good newest answer, and hands the reply back.
pub fn fetch_remembered(
    cx: &mut Cx<'_>,
    read: &Remembered,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Value>) + 'static,
) {
    let key = read.key.clone();
    let seq = cx.ui.slot::<Answers>().begin(&key);
    ipc::read(cx, read.channel, read.args.clone(), move |cx, screens, reply| {
        let answer = reply.map(Reply::into_value);
        cx.ui.slot::<Answers>().settle(&key, seq, answer.as_ref());
        then(cx, screens, answer);
    });
}

// Returns the last kept answer of a remembered read, without fetching.
pub fn recall<'u>(ui: &'u mut Ui, read: &Remembered) -> Option<&'u Value> {
    ui.slot::<Answers>().answers.get(&read.key)
}

// Stores an answer for a remembered read, as if it had just been fetched.
pub fn remember_answer(ui: &mut Ui, read: &Remembered, value: Value) {
    ui.slot::<Answers>().answers.insert(read.key.clone(), value);
}

// Fetches a remembered read in the background unless it already has an answer or is running.
pub fn warm_remembered(cx: &mut Cx<'_>, read: &Remembered) {
    if cx.ui.slot::<Answers>().warms(&read.key) {
        fetch_warming(cx, read);
    }
}

// Fetches a remembered read again over its kept answer, unless one is already running.
pub fn refresh_remembered(cx: &mut Cx<'_>, read: &Remembered) {
    if cx.ui.slot::<Answers>().refreshes(&read.key) {
        fetch_warming(cx, read);
    }
}

// Fetches a remembered read and clears its running mark once it answers.
fn fetch_warming(cx: &mut Cx<'_>, read: &Remembered) {
    let key = read.key.clone();
    fetch_remembered(cx, read, move |cx, _, _| {
        cx.ui.slot::<Answers>().warming.remove(&key);
    });
}

// ------------ The Reads ------------
// Every read the pages remember, each under a key of its own, per game where it reads one game.

pub mod reads {
    use super::*;

    // Builds a remembered read for one game, keyed by the prefix and the game id.
    fn per_game(prefix: &str, channel: &'static str, id: GameId) -> Remembered {
        Remembered { key: format!("{prefix}:{}", id.as_str()), channel, args: vec![json!(id.as_str())] }
    }

    // Returns the remembered read of whether the game is a Steam install.
    pub fn steam_install(id: GameId) -> Remembered {
        per_game("steam-install", "get-steam-install", id)
    }

    // Returns the remembered read of the game's install folder check.
    pub fn install_path_health(id: GameId) -> Remembered {
        per_game("install-path-health", "get-install-path-health", id)
    }

    // Returns the remembered read of the game's applied voice packs.
    pub fn applied_voice_packs(id: GameId) -> Remembered {
        per_game("applied-voice-packs", "get-applied-voice-packs", id)
    }

    // Returns the remembered read of the game's resource quality, with or without sizes.
    pub fn resource_quality(id: GameId, with_sizes: bool) -> Remembered {
        Remembered {
            key: format!("resource-quality:{}:{with_sizes}", id.as_str()),
            channel: "get-resource-quality",
            args: vec![json!(id.as_str()), json!(with_sizes)],
        }
    }

    // Returns the remembered read of the game's update and launch preferences.
    pub fn game_config(id: GameId) -> Remembered {
        Remembered {
            key: format!("game-config:{}", id.as_str()),
            channel: "get-config",
            args: vec![json!(game_config_keys(id))],
        }
    }

    // Returns the remembered read of the game's content packs.
    pub fn content_packs(id: GameId) -> Remembered {
        per_game("content-packs", "get-content-packs", id)
    }

    // Returns the remembered read of the game's FPS unlock settings.
    pub fn fps_unlock(id: GameId) -> Remembered {
        per_game("fps-unlock", "get-fps-unlock", id)
    }

    // Returns the remembered read of the game's mod status.
    pub fn mods_status(id: GameId) -> Remembered {
        per_game("mods-status", "mods-status", id)
    }

    // Returns the remembered read of the overlay's config.
    pub fn overlay_config() -> Remembered {
        Remembered { key: "overlay-config".to_string(), channel: "get-overlay-config", args: Vec::new() }
    }

    // Returns the remembered read of the overlay's status.
    pub fn overlay_status() -> Remembered {
        Remembered { key: "overlay-status".to_string(), channel: "get-overlay-status", args: Vec::new() }
    }

    // Returns the remembered read of the loader's shared settings the overlay shows.
    pub fn overlay_loader_settings() -> Remembered {
        let args = loader_settings_args(None);
        Remembered { key: "overlay-loader-settings".to_string(), channel: "mod-ini-settings", args }
    }
}

// ------------ Page Preload ------------
// Fetches and decodes what the pages show a little at a time, once the window is shown and while no game runs.
// Pages then open at their final size: launcher-wide reads first, then the picked game's, then the drawer's.

const SETTLE: Duration = Duration::from_secs(2);
const GAP: Duration = Duration::from_millis(120);
const RETURN_CAP: Duration = Duration::from_millis(400);
const RETURN_POLL: Duration = Duration::from_millis(16);
const REWARM_AFTER_MS: f64 = 120_000.0;
const THUMB_FETCHES: usize = 4;
const RAIL: f32 = 60.0;
const PAGE_PADDING: f32 = 80.0;
const CONTENT_MAX: f32 = 1260.0;
const BANNER_ART: (f32, f32) = (0.62, 174.0);
const SCROLL_BAR: f32 = 6.0;
const GALLERY_TILES: usize = 24;
const GALLERY_COLUMN: (f32, f32) = (200.0, 12.0);
const HUB_THUMB: (f32, f32) = (64.0, 40.0);
const DRAWER_TILE: (f32, f32) = (190.0, 107.0);
const DRAWER_THUMBS: [(f32, f32); 2] = [(36.0, 36.0), HUB_THUMB];
const ICON_SIDES: [f32; 5] = [22.0, 24.0, 30.0, 36.0, 84.0];

type Step = Box<dyn FnOnce(&mut Cx<'_>)>;
pub type Shown = Rc<Cell<Option<Box<dyn FnOnce()>>>>;

#[derive(Default)]
struct Preload {
    run: u64,
    shown: bool,
    began: bool,
    ticking: bool,
    queue: VecDeque<(Option<u64>, Step)>,
    warmed_at: Option<f64>,
}

// ------------ Pictures ------------
// Pictures are decoded into the kit's cache at the size a page shows them, a video by its first frame.
// Every sidebar game's banner is warmed so picking another game shows its art on that same turn.

// Decodes a picture look into the kit's cache at the given area.
pub fn warm_look(cx: &mut Cx<'_>, look: &ImageLook, area: (f32, f32)) {
    image::warm(cx.ui, cx.window, look, area);
}

// Decodes a picture source into the kit's cache at the given area with its plain look.
pub fn warm_picture(cx: &mut Cx<'_>, source: Source, area: (f32, f32)) {
    warm_look(cx, &ImageLook::of(source), area);
}

// Gives the look to warm for a media source, a video by its first frame, or none for a gradient.
pub fn media_look(src: &MediaSrc) -> Option<ImageLook> {
    match src {
        MediaSrc::Image(source) => Some(ImageLook::of(source.clone())),
        MediaSrc::Video(path) => Some(ImageLook::of(Source::Frame { path: path.clone(), at_ms: 0 })),
        MediaSrc::Gradient { .. } => None,
    }
}

// Warms a media source at the given area, doing nothing for a gradient.
pub fn warm_media(cx: &mut Cx<'_>, src: &MediaSrc, area: (f32, f32)) {
    if let Some(look) = media_look(src) {
        warm_look(cx, &look, area);
    }
}

// Downloads a web picture and warms every look the caller builds from it once it arrives.
pub fn warm_remote(cx: &mut Cx<'_>, url: &str, looks: impl FnOnce(Source) -> Vec<(ImageLook, (f32, f32))> + 'static) {
    assets::fetch(cx, url, move |cx, _, source| {
        for (look, area) in source.map(looks).unwrap_or_default() {
            warm_look(cx, &look, area);
        }
    });
}

// Returns the width the pages lay out in, the window less the rail and page padding.
pub fn page_width(cx: &mut Cx<'_>) -> f32 {
    (window::client(cx.ui, cx.window).w - RAIL - PAGE_PADDING).max(0.0)
}

// Returns the Settings column width, the page width less the scroll bar and capped at the content maximum.
pub fn settings_column(cx: &mut Cx<'_>) -> f32 {
    (page_width(cx) - SCROLL_BAR).min(CONTENT_MAX)
}

// Returns the size the Games banner's art box will have in the Settings column.
pub fn banner_art(cx: &mut Cx<'_>) -> (f32, f32) {
    (settings_column(cx) * BANNER_ART.0, BANNER_ART.1)
}

// Warms every sidebar game's banner pictures at the art box size the layout will give.
pub fn warm_banners(cx: &mut Cx<'_>) {
    let art = banner_art(cx);
    warm_banners_at(cx, art);
}

// Warms the banner art, icon and animation first frame of every sidebar game and the one Settings shows.
pub fn warm_banners_at(cx: &mut Cx<'_>, art: (f32, f32)) {
    let mut listed = cx.stores.library.visible.clone();
    listed.push(cx.stores.session.settings_game);
    for id in listed {
        let (still, icon, moving) = game_sources(cx.stores, id, &[]);
        warm_media(cx, &still, art);
        warm_media(cx, &icon, (72.0, 72.0));
        if let Some(moving) = moving {
            warm_media(cx, &moving, art);
        }
    }
}

// Warms the Settings page pictures for its game: banner, icon, Appearance tab, game icons and credits.
fn settings_pictures(cx: &mut Cx<'_>) {
    let id = cx.stores.session.settings_game;
    let (art, icon) = super::settings_games::sources(cx, &[]);
    let banner = banner_art(cx);
    warm_media(cx, &art, banner);
    warm_media(cx, &icon, (72.0, 72.0));
    warm_appearance(cx);
    let mut listed = cx.stores.library.visible.clone();
    if listed.is_empty() {
        listed = GameId::BASE.to_vec();
    }
    listed.push(id);
    for shown in GameId::ALL {
        let Some(source) = icon_src_for(shown, &cx.stores.customization.game_icons) else {
            continue;
        };
        let sides: &[f32] = if listed.contains(&shown) { &ICON_SIDES } else { &ICON_SIDES[3..4] };
        for side in sides {
            warm_picture(cx, source.clone(), (*side, *side));
        }
    }
    settings_games::warm(cx);
}

// ------------ Appearance ------------
// The Appearance tab's pictures come from the same lists its Home preview and artwork cards draw by.
// Once warmed, they warm again whenever what they show changes, such as a wallpaper picked or reset.

type Pictures = Vec<(ImageLook, (f32, f32))>;

#[derive(Default)]
struct Appearance {
    warmed: Option<Pictures>,
}

// Lists the Appearance tab's pictures for the Settings game from its Home preview and artwork cards.
fn appearance_pictures(cx: &mut Cx<'_>) -> Pictures {
    let id = cx.stores.session.settings_game;
    let column = settings_column(cx);
    let mut pictures = settings::pictures(cx.stores, id);
    pictures.extend(artwork_pictures(cx.stores, id, column));
    pictures
}

// Warms the given Appearance pictures and remembers them as the ones last warmed.
fn warm_pictures(cx: &mut Cx<'_>, pictures: Pictures) {
    for (look, area) in &pictures {
        warm_look(cx, look, *area);
    }
    cx.ui.slot::<Appearance>().warmed = Some(pictures);
}

// Warms the Appearance tab's pictures for the game Settings shows.
pub fn warm_appearance(cx: &mut Cx<'_>) {
    let pictures = appearance_pictures(cx);
    warm_pictures(cx, pictures);
}

// Warms the Appearance pictures again when a change alters them, only after they were first warmed.
pub fn appearance_changed(cx: &mut Cx<'_>, changed: Changed) {
    let reads = Changed::CUSTOMIZATION | Changed::REMOTE | Changed::SETTINGS | Changed::SESSION | Changed::LIBRARY;
    if !changed.meets(reads) || cx.ui.slot::<Appearance>().warmed.is_none() {
        return;
    }
    let pictures = appearance_pictures(cx);
    if cx.ui.slot::<Appearance>().warmed.as_ref() != Some(&pictures) {
        warm_pictures(cx, pictures);
    }
}

// Works out the Gallery's tile size from the page width and warms the first capture tiles at it.
fn gallery_pictures(cx: &mut Cx<'_>) {
    let width = page_width(cx);
    let (least, gap) = GALLERY_COLUMN;
    let columns = ((width + gap) / (least + gap)).floor().max(1.0);
    let tile = (width - gap * (columns - 1.0)) / columns;
    capture_tiles(cx, (tile, tile * 9.0 / 16.0));
}

// Warms the capture tiles at the given size, waiting a moment first when the captures are not loaded yet.
fn capture_tiles(cx: &mut Cx<'_>, tile: (f32, f32)) {
    if !cx.stores.media.hydrated {
        cx.after(SETTLE, move |cx, _| warm_tiles(cx, tile));
        return;
    }
    warm_tiles(cx, tile);
}

// Warms the thumbnails of the first gallery captures at the given tile size.
fn warm_tiles(cx: &mut Cx<'_>, tile: (f32, f32)) {
    let items: Vec<_> = cx.stores.media.items.iter().take(GALLERY_TILES).cloned().collect();
    for item in items {
        if let Some(source) = tile_picture(cx.ui, &item) {
            warm_look(cx, &ImageLook { thumb: true, ..ImageLook::of(source) }, tile);
        }
    }
}

// ------------ Mod Thumbnails ------------
// The loaded mods' thumbnails are fetched a few at a time, each next one once one in flight lands; the main window's
// stop as soon as the warm-up pauses, the drawer's keep going.

#[derive(Default)]
struct Fetching {
    left: VecDeque<(String, bool)>,
    running: usize,
}

impl Fetching {
    // Takes the next thumbnails to fetch, starting only as many as keep the in-flight count at its cap.
    fn take(&mut self) -> Vec<(String, bool)> {
        let mut next = Vec::new();
        while self.running < THUMB_FETCHES {
            let Some(thumb) = self.left.pop_front() else {
                break;
            };
            self.running += 1;
            next.push(thumb);
        }
        next
    }

    // Notes that one thumbnail fetch in flight has landed.
    fn landed(&mut self) {
        self.running = self.running.saturating_sub(1);
    }
}

// Fetches and warms the loaded mods' thumbnails when they are the given game's, grayed if disabled.
fn hub_pictures(cx: &mut Cx<'_>, id: GameId, sides: &'static [(f32, f32)], gated: bool) {
    if cx.stores.mods.loaded_game.as_deref() != Some(id.as_str()) {
        return;
    }
    let left = cx
        .stores
        .mods
        .mods
        .iter()
        .filter_map(|entry| entry.thumbnail_url.clone().filter(|url| !url.is_empty()).map(|url| (url, !entry.enabled)))
        .collect();
    fetch_thumbs(cx, Rc::new(RefCell::new(Fetching { left, running: 0 })), sides, gated);
}

// Starts the next thumbnail fetches and chains more as each lands, stopping when a gated warm-up pauses.
fn fetch_thumbs(cx: &mut Cx<'_>, fetching: Rc<RefCell<Fetching>>, sides: &'static [(f32, f32)], gated: bool) {
    if gated && !open(cx) {
        return;
    }
    let next = fetching.borrow_mut().take();
    for (url, gray) in next {
        let fetching = fetching.clone();
        assets::fetch(cx, &url, move |cx, _, source| {
            if let Some(source) = source {
                for side in sides {
                    warm_look(cx, &ImageLook { gray, thumb: true, ..ImageLook::of(source.clone()) }, *side);
                }
            }
            fetching.borrow_mut().landed();
            fetch_thumbs(cx, fetching, sides, gated);
        });
    }
}

// ------------ Steps ------------
// What the launcher-wide pages read and show, and what one game's pages read and show.
// A fresh pass reads the remembered reads again over their kept answers.

type Read = fn(&mut Cx<'_>, &Remembered);

// Picks the read to run for a remembered call, a refresh on a fresh pass or a warm one otherwise.
fn remember(fresh: bool) -> Read {
    if fresh {
        refresh_remembered
    } else {
        warm_remembered
    }
}

// Builds the launcher-wide steps: overlay reads, captures, shaders, gallery, banners and installs.
fn launcher_steps(cx: &mut Cx<'_>, fresh: bool) -> Vec<Step> {
    let read = remember(fresh);
    let mut steps: Vec<Step> = vec![
        Box::new(move |cx| read(cx, &reads::overlay_config())),
        Box::new(move |cx| read(cx, &reads::overlay_loader_settings())),
        Box::new(move |cx| read(cx, &reads::overlay_status())),
        Box::new(|cx| {
            if !cx.stores.media.hydrated {
                store::load(cx);
            }
        }),
        Box::new(|cx| {
            if cx.stores.shaders.overview.is_some() {
                return;
            }
            let asked = now_ms();
            get_shader_overview(cx, false, move |cx, _, overview| {
                if let Some(overview) = overview.filter(|_| cx.stores.shaders.overview.is_none()) {
                    if cx.stores.shaders.set_overview(overview, asked) {
                        cx.stores.changed.insert(Changed::SHADERS);
                    }
                }
            });
        }),
        Box::new(gallery_pictures),
        Box::new(warm_banners),
    ];
    let games = &cx.stores.games;
    let waiting = install_candidates(&cx.stores.library.visible, |id| {
        games.installed.contains(&id) || games.pending_installs.contains_key(&id)
    });
    steps.extend(waiting.into_iter().map(|id| Box::new(move |cx: &mut Cx<'_>| warm_install(cx, id)) as Step));
    steps
}

// Lists the visible games not yet installed or being installed, whose install dialogs get warmed.
fn install_candidates(visible: &[GameId], taken: impl Fn(GameId) -> bool) -> Vec<GameId> {
    visible.iter().copied().filter(|id| !taken(*id)).collect()
}

// Builds one game's steps: its mods, settings reads and pictures, and its game-specific reads.
fn game_steps(cx: &mut Cx<'_>, id: GameId, fresh: bool) -> Vec<Step> {
    let shown = game(id);
    let installed = cx.stores.games.installed.contains(&id);
    let read = remember(fresh);
    let mut steps: Vec<Step> = vec![
        Box::new(move |cx| {
            if cx.stores.mods.loaded_game.as_deref() == Some(id.as_str()) {
                return;
            }
            refresh(cx, id.as_str());
            refresh_profiles(cx, id.as_str());
        }),
        Box::new(move |cx| read(cx, &reads::mods_status(id))),
        Box::new(move |cx| read(cx, &reads::game_config(id))),
        Box::new(move |cx| read(cx, &reads::steam_install(id))),
        Box::new(move |cx| read(cx, &reads::content_packs(id))),
        Box::new(settings_pictures),
    ];
    if shown.fps_unlock {
        steps.push(Box::new(move |cx| read(cx, &reads::fps_unlock(id))));
    }
    if shown.resource_quality_choice {
        steps.push(Box::new(move |cx| read(cx, &reads::resource_quality(id, true))));
    }
    if installed {
        steps.push(Box::new(move |cx| read(cx, &reads::install_path_health(id))));
        if is_managed(id) && shown.voice_pack_choice {
            steps.push(Box::new(move |cx| read(cx, &reads::applied_voice_packs(id))));
        }
    }
    steps.push(Box::new(move |cx| hub_pictures(cx, id, &[HUB_THUMB], true)));
    steps
}

// ------------ Running ------------
// Steps start a short while after the first show, a short gap apart, and never while saving power or a game runs.
// Only the newest game picked keeps its steps, and a later show warms again at most every two minutes.

// Tells whether warm-up steps may run: it has begun, power saving is off and no game is running.
fn open_for(stores: &Stores, began: bool) -> bool {
    began && !stores.ui.power_save && stores.games.running.is_empty()
}

// Tells whether warm-up steps may run right now for this window.
fn open(cx: &mut Cx<'_>) -> bool {
    let began = cx.ui.slot::<Preload>().began;
    open_for(cx.stores, began)
}

// Tells whether a show should warm again, which is true when never warmed or two minutes have passed.
fn rewarm_due(warmed_at: Option<f64>, now: f64) -> bool {
    warmed_at.is_none_or(|at| now - at >= REWARM_AFTER_MS)
}

// Starts the warm-up a short while after the first show, and rewarms later shows when it is due.
pub fn shown(cx: &mut Cx<'_>) {
    let preload = cx.ui.slot::<Preload>();
    if !std::mem::replace(&mut preload.shown, true) {
        cx.after(SETTLE, |cx, _| {
            cx.ui.slot::<Preload>().began = true;
            queue_all(cx, false);
        });
        return;
    }
    if preload.began && rewarm_due(preload.warmed_at, now_ms()) {
        queue_all(cx, true);
    }
}

// Queues the launcher-wide steps over earlier ones, then the active game's steps.
fn queue_all(cx: &mut Cx<'_>, fresh: bool) {
    cx.ui.slot::<Preload>().warmed_at = Some(now_ms());
    let steps = launcher_steps(cx, fresh);
    let preload = cx.ui.slot::<Preload>();
    preload.queue.retain(|(run, _)| run.is_some());
    preload.queue.extend(steps.into_iter().map(|step| (None, step)));
    let active = cx.stores.ui.active_game;
    queue_game(cx, active, fresh);
}

// Queues a game's steps as the newest run, dropping steps of any earlier game, and starts pumping.
fn queue_game(cx: &mut Cx<'_>, id: GameId, fresh: bool) {
    let steps = game_steps(cx, id, fresh);
    let preload = cx.ui.slot::<Preload>();
    preload.run += 1;
    let mine = preload.run;
    preload.queue.retain(|(run, _)| run.is_none_or(|run| run == mine));
    preload.queue.extend(steps.into_iter().map(|step| (Some(mine), step)));
    pump(cx);
}

// Queues the warm-up steps for a newly picked game.
pub fn game_changed(cx: &mut Cx<'_>, id: GameId) {
    queue_game(cx, id, false);
}

// Resumes the step queue when the window's power state or running games change.
pub fn resume(cx: &mut Cx<'_>, changed: Changed) {
    if changed.meets(Changed::UI | Changed::GAMES) {
        pump(cx);
    }
}

// Runs the next queued step after a short gap and keeps going while warm-up is allowed and steps remain.
fn pump(cx: &mut Cx<'_>) {
    let preload = cx.ui.slot::<Preload>();
    let idle = !preload.ticking && !preload.queue.is_empty();
    if !idle || !open(cx) {
        return;
    }
    cx.ui.slot::<Preload>().ticking = true;
    cx.after(GAP, |cx, _| {
        cx.ui.slot::<Preload>().ticking = false;
        if !open(cx) {
            return;
        }
        let preload = cx.ui.slot::<Preload>();
        let run = preload.run;
        if let Some((mine, step)) = preload.queue.pop_front() {
            if mine.is_none_or(|mine| mine == run) {
                step(cx);
            }
        }
        pump(cx);
    });
}

// ------------ Coming Back ------------
// After the graphics devices were let go, the wallpaper is decoded first and the show waits for it up to 400 ms.

// Shows the returning window, holding it until the wallpaper is decoded when its devices were let go.
pub fn returning(cx: &mut Cx<'_>, screens: &mut Screens, held: bool, show: Shown) {
    if held && waits(cx, screens) {
        if let Some(then) = show.take() {
            let until = cx.now + RETURN_CAP;
            hold(cx, screens, then, until);
        }
        return;
    }
    if let Some(then) = show.take() {
        then();
    }
    shown(cx);
}

// Tells whether the wallpaper's picture is not yet ready to draw at the window's scale.
fn waits(cx: &mut Cx<'_>, screens: &mut Screens) -> bool {
    let scale = window::scale(cx.ui, cx.window);
    screens.wallpaper_still().is_some_and(|still| !image::ready_now(&still, scale))
}

// Keeps decoding the wallpaper and sidebar icons until they are ready or the deadline passes, then shows.
fn hold(cx: &mut Cx<'_>, screens: &mut Screens, show: Box<dyn FnOnce()>, until: Instant) {
    if !waits(cx, screens) || peebify_ui::clock::now() >= until {
        show();
        shown(cx);
        return;
    }
    peebify_ui::devices::wanted(cx.ui);
    let client = window::client(cx.ui, cx.window);
    if let Some(still) = screens.wallpaper_still() {
        warm_look(cx, &still, (client.w, client.h));
    }
    for id in cx.stores.library.visible.clone() {
        if let Some(source) = icon_src_for(id, &cx.stores.customization.game_icons).or_else(|| icon_fallback(id)) {
            warm_picture(cx, source, (layout::ICON, layout::ICON));
        }
    }
    cx.after(RETURN_POLL, move |cx, screens| hold(cx, screens, show, until));
}

// Warms the drawer's capture tiles and loaded mods' thumbnails a short while after it opens.
pub fn start_drawer(cx: &mut Cx<'_>) {
    cx.after(SETTLE, |cx, _| {
        if !cx.stores.media.hydrated {
            store::load(cx);
        }
        let steps: Vec<Step> = vec![
            Box::new(|cx| capture_tiles(cx, DRAWER_TILE)),
            Box::new(|cx| {
                let loaded = cx.stores.mods.loaded_game.as_deref().and_then(|game| game.parse::<GameId>().ok());
                if let Some(id) = loaded {
                    hub_pictures(cx, id, &DRAWER_THUMBS, false);
                }
            }),
        ];
        chain(cx, steps);
    });
}

// Runs the given steps one by one, each a short gap after the last, without any pause rules.
fn chain(cx: &mut Cx<'_>, mut steps: Vec<Step>) {
    if steps.is_empty() {
        return;
    }
    cx.after(GAP, move |cx, _| {
        let step = steps.remove(0);
        step(cx);
        chain(cx, steps);
    });
}

// ------------ Install Preload ------------
// Loads and keeps everything the install dialog shows, and decodes its pictures at the size it paints them,
// so the dialog opens at once, whole and at its final size instead of filling in and resizing.

const FRESH_MS: f64 = 60_000.0;
const USABLE_MS: f64 = 10.0 * 60_000.0;
const FAILED_MS: f64 = 5_000.0;
const OPEN_WAIT: Duration = Duration::from_millis(1000);
const POLL: Duration = Duration::from_millis(16);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstallSnapshot {
    pub path: String,
    pub max_root_length: f64,
    pub folder_name: String,
    pub free: f64,
    pub total: f64,
    pub preview: Option<InstallPreview>,
    pub preview_failed: bool,
    pub preview_error: Option<String>,
    pub packs: Option<Vec<ContentPack>>,
    pub packs_failed: bool,
    pub quality: Option<ResourceQualityInfo>,
}

impl InstallSnapshot {
    // Tells whether the size preview or the content packs failed to load.
    fn failed(&self) -> bool {
        self.preview_failed || self.packs_failed
    }
}

// ------------ The Cache ------------
// One entry per game: when its build began and how long that build stays fresh, the last snapshot and when it came
// in, and who waits while a build runs. A failed snapshot is kept only a few seconds.

type Waiter = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, InstallSnapshot)>;

struct Entry {
    at: f64,
    ttl: f64,
    value: Option<InstallSnapshot>,
    value_at: f64,
    waiting: Option<Vec<Waiter>>,
}

#[derive(Default)]
struct Preloads {
    entries: HashMap<GameId, Entry>,
}

impl Preloads {
    // Tells whether the game's last build began recently enough to share instead of starting another.
    fn reusable(&self, id: GameId, now: f64) -> bool {
        self.entries.get(&id).is_some_and(|entry| now - entry.at < entry.ttl)
    }

    // Returns the game's last snapshot while it is still usable, only a few seconds for a failed one.
    fn peek(&self, id: GameId, now: f64) -> Option<&InstallSnapshot> {
        let entry = self.entries.get(&id)?;
        let value = entry.value.as_ref()?;
        let keep = if value.failed() { FAILED_MS } else { USABLE_MS };
        (now - entry.value_at < keep).then_some(value)
    }

    // Starts a new build entry for the game, carrying over its last snapshot and anyone waiting.
    fn begin(&mut self, id: GameId, now: f64) {
        let old = self.entries.remove(&id);
        let (value, value_at, waiting) = match old {
            Some(old) => (old.value, old.value_at, old.waiting.unwrap_or_default()),
            None => (None, 0.0, Vec::new()),
        };
        self.entries.insert(id, Entry { at: now, ttl: FRESH_MS, value, value_at, waiting: Some(waiting) });
    }

    // Queues a caller for the running build, or hands the caller back when no build is running.
    fn wait(&mut self, id: GameId, waiter: Waiter) -> Option<Waiter> {
        match self.entries.get_mut(&id).and_then(|entry| entry.waiting.as_mut()) {
            Some(waiting) => {
                waiting.push(waiter);
                None
            }
            None => Some(waiter),
        }
    }

    // Stores the finished snapshot, shortens a failed one's life, and returns the waiting callers.
    fn finish(&mut self, id: GameId, snapshot: &InstallSnapshot, now: f64) -> Vec<Waiter> {
        let Some(entry) = self.entries.get_mut(&id) else {
            return Vec::new();
        };
        entry.value = Some(snapshot.clone());
        entry.value_at = now;
        if snapshot.failed() {
            entry.ttl = FAILED_MS;
        }
        entry.waiting.take().unwrap_or_default()
    }
}

// ------------ Building ------------
// The four parts load side by side: the default folder then its disk, the quality sizes, the size preview then its
// content packs, and the customization the dialog reads. The snapshot is made once all four are in.

#[derive(Default)]
struct Gather {
    left: u8,
    def: Option<DefaultInstallPath>,
    disk: Option<DiskSpace>,
    quality: Option<ResourceQualityInfo>,
    preview: Option<InstallPreview>,
    preview_error: Option<String>,
    packs: Option<Vec<ContentPack>>,
    packs_failed: bool,
}

impl Gather {
    // Makes the dialog's snapshot from the gathered parts, with empty defaults for missing ones.
    fn snapshot(self) -> InstallSnapshot {
        let def =
            self.def.unwrap_or(DefaultInstallPath { path: String::new(), max_root_length: 0.0, folder_name: None });
        let disk = self.disk.unwrap_or_default();
        InstallSnapshot {
            path: def.path,
            max_root_length: def.max_root_length,
            folder_name: def.folder_name.unwrap_or_default(),
            free: disk.free,
            total: disk.total,
            preview_failed: self.preview.is_none(),
            preview_error: if self.preview.is_some() { None } else { self.preview_error },
            preview: self.preview,
            packs: self.packs,
            packs_failed: self.packs_failed,
            quality: self.quality,
        }
    }
}

type Shared = Rc<RefCell<Gather>>;

// Counts one part as loaded and, after the last one, stores the snapshot and answers every waiter.
fn part_done(cx: &mut Cx<'_>, id: GameId, gather: &Shared) {
    let finished = {
        let mut parts = gather.borrow_mut();
        parts.left = parts.left.saturating_sub(1);
        parts.left == 0
    };
    if !finished {
        return;
    }
    let snapshot = std::mem::take(&mut *gather.borrow_mut()).snapshot();
    let waiters = cx.ui.slot::<Preloads>().finish(id, &snapshot, now_ms());
    for waiter in waiters {
        let snapshot = snapshot.clone();
        cx.after(Duration::ZERO, move |cx, screens| waiter(cx, screens, snapshot));
    }
}

// Starts loading the four parts of the game's install snapshot side by side.
fn build(cx: &mut Cx<'_>, id: GameId) {
    let gather: Shared = Rc::new(RefCell::new(Gather { left: 4, ..Gather::default() }));
    let local = gather.clone();
    get_default_install_path(cx, id, move |cx, _, def| {
        let path = def.as_ref().map(|def| def.path.clone());
        local.borrow_mut().def = def;
        get_disk_space(cx, path.as_deref(), move |cx, _, disk| {
            local.borrow_mut().disk = disk;
            part_done(cx, id, &local);
        });
    });
    let sizes = gather.clone();
    if game(id).resource_quality_choice {
        get_resource_quality(cx, id, true, move |cx, _, info| {
            sizes.borrow_mut().quality = Some(info);
            part_done(cx, id, &sizes);
        });
    } else {
        part_done(cx, id, &sizes);
    }
    let remote = gather.clone();
    get_install_preview(cx, id, move |cx, _, result| {
        let usable = result.preview.filter(|preview| !preview.not_supported);
        {
            let mut parts = remote.borrow_mut();
            parts.preview = usable;
            parts.preview_error = result.error;
        }
        if !game(id).content_pack_choice {
            part_done(cx, id, &remote);
            return;
        }
        get_content_packs(cx, id, move |cx, _, list| {
            if list.supported {
                let mut parts = remote.borrow_mut();
                if list.error {
                    parts.packs_failed = true;
                } else {
                    parts.packs = Some(list.packs);
                }
            }
            part_done(cx, id, &remote);
        });
    });
    if cx.stores.customization.hydrated {
        part_done(cx, id, &gather);
    } else {
        store::hydrate_customization(cx, move |cx, _| part_done(cx, id, &gather));
    }
}

// ------------ Asking ------------
// A fresh build is shared, while a forced or stale one starts again and keeps the last snapshot until it lands.
// A game installed through Steam has no snapshot, so its dialog is ready once its pictures are decoded.

// Hands the game's install snapshot to the caller, sharing a fresh build and skipping unmanaged games.
pub fn preload_install(
    cx: &mut Cx<'_>,
    id: GameId,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, InstallSnapshot) + 'static,
) {
    if !is_managed(id) {
        return;
    }
    let now = now_ms();
    let preloads = cx.ui.slot::<Preloads>();
    if !force && preloads.reusable(id, now) {
        if let Some(then) = preloads.wait(id, Box::new(then)) {
            let ready = preloads.entries.get(&id).and_then(|entry| entry.value.clone()).unwrap_or_default();
            cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, ready));
        }
        return;
    }
    preloads.begin(id, now);
    let _ = preloads.wait(id, Box::new(then));
    build(cx, id);
}

// Decodes the dialog's pictures and starts loading its snapshot, without waiting for either.
pub fn warm_install(cx: &mut Cx<'_>, id: GameId) {
    for (look, area) in pictures(id) {
        image::warm(cx.ui, cx.window, &look, area);
    }
    preload_install(cx, id, false, |_, _, _| {});
}

// Tells whether the install dialog can open whole, with its snapshot in and its pictures decoded.
pub fn install_ready(cx: &mut Cx<'_>, id: GameId) -> bool {
    let scale = window::scale(cx.ui, cx.window);
    let read = !is_managed(id) || peek_install(cx.ui, id).is_some();
    read && pictures(id).iter().all(|(look, _)| image::ready(look, scale))
}

// Returns the game's kept install snapshot while it is still usable, without loading anything.
pub fn peek_install(ui: &mut Ui, id: GameId) -> Option<InstallSnapshot> {
    ui.slot::<Preloads>().peek(id, now_ms()).cloned()
}

// Drops the game's kept snapshot and loads it again along with the dialog's pictures.
pub fn refresh_install(cx: &mut Cx<'_>, id: GameId) {
    cx.ui.slot::<Preloads>().entries.remove(&id);
    warm_install(cx, id);
}

type Opener = Rc<Cell<Option<Box<dyn FnOnce(&mut Cx<'_>, &mut Screens)>>>>;

// Runs the caller once the install dialog is ready to open, or after a second at most.
pub fn when_install_ready(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    warm_install(cx, id);
    if install_ready(cx, id) {
        cx.after(Duration::ZERO, then);
        return;
    }
    let once: Opener = Rc::new(Cell::new(Some(Box::new(then))));
    poll_ready(cx, id, once.clone());
    cx.after(OPEN_WAIT, move |cx, screens| {
        if let Some(then) = once.take() {
            then(cx, screens);
        }
    });
}

// Checks every frame whether the install dialog is ready and runs the caller once it is.
fn poll_ready(cx: &mut Cx<'_>, id: GameId, once: Opener) {
    cx.after(POLL, move |cx, screens| {
        let Some(then) = once.take() else {
            return;
        };
        if install_ready(cx, id) {
            then(cx, screens);
        } else {
            once.set(Some(then));
            poll_ready(cx, id, once);
        }
    });
}

// ------------ Playtime Stats ------------
// Math and formatting behind the playtime page: totals per range, streaks, percent change, daily bars, and grouping
// sessions by day, all in local calendar days. Also the small shapes the playtime charts pass around.

#[derive(Clone, Debug, PartialEq)]
pub struct ShareSlice {
    pub id: GameId,
    pub name: String,
    pub minutes: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameTotal {
    pub id: GameId,
    pub name: String,
    pub minutes: f64,
    pub sessions: f64,
    pub longest_session_minutes: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GameFilter {
    #[default]
    All,
    Game(GameId),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PlaytimeRange {
    #[default]
    Week,
    Month,
    All,
}

impl PlaytimeRange {
    // Returns how many days the range covers, with zero meaning all time.
    pub fn days(self) -> u32 {
        match self {
            PlaytimeRange::Week => 7,
            PlaytimeRange::Month => 30,
            PlaytimeRange::All => 0,
        }
    }

    // Returns the range's name as the playtime page shows it.
    pub fn label(self) -> String {
        match self {
            PlaytimeRange::Week => t("games.playtime.range.week"),
            PlaytimeRange::Month => t("games.playtime.range.month"),
            PlaytimeRange::All => t("common.allTime"),
        }
    }
}

pub const MINI_DAYS: u32 = 14;

// ------------ Days ------------
// Days are local calendar days keyed YYYY-MM-DD, counted back from the day the caller passes as today.

// Returns today's local date, or the held clock's day during a snapshot run.
pub fn today() -> NaiveDate {
    if pinned() {
        return local_day(now_ms()).unwrap_or_default();
    }
    Local::now().date_naive()
}

// Formats a day as its YYYY-MM-DD key in the daily playtime map.
fn date_key(day: NaiveDate) -> String {
    format!("{:04}-{:02}-{:02}", day.year(), day.month(), day.day())
}

// Returns the day the given number of days before today, or today if that cannot be counted.
fn days_ago(today: NaiveDate, n: u32) -> NaiveDate {
    today.checked_sub_days(Days::new(u64::from(n))).unwrap_or(today)
}

// Returns the moment a local day and time fall at in milliseconds, or NaN when the time does not exist.
fn local_ms(day: NaiveDate, time: NaiveTime) -> f64 {
    if pinned() {
        return Utc.from_utc_datetime(&day.and_time(time)).timestamp_millis() as f64;
    }
    Local.from_local_datetime(&day.and_time(time)).earliest().map_or(f64::NAN, |at| at.timestamp_millis() as f64)
}

// Returns the moment of noon on a local day in milliseconds.
fn noon(day: NaiveDate) -> f64 {
    local_ms(day, NaiveTime::from_hms_opt(12, 0, 0).unwrap_or_default())
}

// Returns the local day a moment in milliseconds falls on, or none for a non-finite moment.
fn local_day(ms: f64) -> Option<NaiveDate> {
    if !ms.is_finite() {
        return None;
    }
    if pinned() {
        return Utc.timestamp_millis_opt(ms as i64).single().map(|at| at.date_naive());
    }
    Local.timestamp_millis_opt(ms as i64).single().map(|at| at.date_naive())
}

// Tells whether a game id passes the filter, which every game does when all are shown.
fn takes(filter: GameFilter, id: &str) -> bool {
    match filter {
        GameFilter::All => true,
        GameFilter::Game(only) => only.as_str() == id,
    }
}

// Adds up one day's minutes for the games the filter takes, zero when the day has nothing.
fn day_minutes(daily: &DailyMap, key: &str, filter: GameFilter) -> f64 {
    let Some(day) = daily.get(key) else {
        return 0.0;
    };
    day.iter().filter(|(id, _)| takes(filter, id)).map(|(_, minutes)| minutes).sum()
}

// ------------ Totals And Streaks ------------
// Minutes over a range of days, per game, against the previous range, per day for the mini chart, and the current
// and longest runs of days played over the last year.

// Adds up the filtered minutes over a run of days that starts the given number of days back.
pub fn range_total(today: NaiveDate, daily: &DailyMap, days: u32, filter: GameFilter, offset_days: u32) -> f64 {
    (offset_days..offset_days + days).map(|i| day_minutes(daily, &date_key(days_ago(today, i)), filter)).sum()
}

// Adds up each game's minutes over the last given number of days, today included.
pub fn totals_by_game(today: NaiveDate, daily: &DailyMap, days: u32) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    for i in 0..days {
        for (id, minutes) in daily.get(&date_key(days_ago(today, i))).into_iter().flatten() {
            *out.entry(id.clone()).or_insert(0.0) += minutes;
        }
    }
    out
}

// Returns the rounded percent change from the previous total, or none when there was none or no change.
pub fn pct_change(current: f64, previous: f64) -> Option<f64> {
    if previous <= 0.0 {
        return None;
    }
    let pct = ((current - previous) / previous * 100.0 + 0.5).floor();
    (pct != 0.0).then_some(pct)
}

#[derive(Clone, Debug, PartialEq)]
pub struct MiniDay {
    pub key: String,
    pub date: NaiveDate,
    pub minutes: f64,
    pub by_game: HashMap<String, f64>,
}

// Builds the mini chart's days, oldest first, each with its filtered minutes per game and in total.
pub fn build_mini_days(today: NaiveDate, daily: &DailyMap, days: u32, filter: GameFilter) -> Vec<MiniDay> {
    (0..days)
        .map(|i| {
            let date = days_ago(today, days - 1 - i);
            let key = date_key(date);
            let entries = daily.get(&key).into_iter().flatten();
            let by_game: HashMap<String, f64> =
                entries.filter(|(id, _)| takes(filter, id)).map(|(id, minutes)| (id.clone(), *minutes)).collect();
            let minutes = by_game.values().sum();
            MiniDay { key, date, minutes, by_game }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Streaks {
    pub current: u32,
    pub longest: u32,
}

// Counts the current run of played days and the longest run over the last year.
pub fn compute_streaks(today: NaiveDate, daily: &DailyMap, filter: GameFilter) -> Streaks {
    let active_at = |i: u32| day_minutes(daily, &date_key(days_ago(today, i)), filter) > 0.0;
    let (mut longest, mut run) = (0, 0);
    for i in (0..365).rev() {
        run = if active_at(i) { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let from = if active_at(0) { 0 } else { 1 };
    let current = (from..365).take_while(|i| active_at(*i)).count() as u32;
    Streaks { current, longest }
}

// Returns the moment a range starts at, the start of its first day, or no limit for all time.
pub fn range_cutoff(today: NaiveDate, range: PlaytimeRange) -> f64 {
    match range.days() {
        0 => f64::NEG_INFINITY,
        days => local_ms(days_ago(today, days - 1), NaiveTime::MIN),
    }
}

// ------------ Grouping By Day ------------
// Items grouped under their local day in first-seen order, each group dated by its day, and sessions newest first
// with each day's minutes added up.

#[derive(Clone, Debug, PartialEq)]
pub struct DayGroup<T> {
    pub key: String,
    pub date: NaiveDate,
    pub items: Vec<T>,
}

// Groups items under their local day in first-seen order, skipping items without a valid moment.
pub fn group_by_day<T>(items: impl IntoIterator<Item = T>, at: impl Fn(&T) -> f64) -> Vec<DayGroup<T>> {
    let mut groups: Vec<DayGroup<T>> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for item in items {
        let Some(date) = local_day(at(&item)) else {
            continue;
        };
        let key = date_key(date);
        let slot = *index.entry(key.clone()).or_insert_with(|| {
            groups.push(DayGroup { key, date, items: Vec::new() });
            groups.len() - 1
        });
        groups[slot].items.push(item);
    }
    groups
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionDay {
    pub key: String,
    pub date: NaiveDate,
    pub items: Vec<SessionEntry>,
    pub minutes: f64,
}

// Groups sessions by day, newest first, with each day's minutes added up.
pub fn group_sessions_by_day(sessions: &[SessionEntry]) -> Vec<SessionDay> {
    let mut sorted = sessions.to_vec();
    sorted.sort_by(|a, b| b.start.total_cmp(&a.start));
    group_by_day(sorted, |session| session.start)
        .into_iter()
        .map(|day| {
            let minutes = day.items.iter().map(|session| session.minutes).sum();
            SessionDay { key: day.key, date: day.date, items: day.items, minutes }
        })
        .collect()
}

// Returns when a session ended, worked out from its length when no valid end was saved.
pub fn session_end(session: &SessionEntry) -> f64 {
    match session.end {
        Some(end) if end >= session.start => end,
        _ => session.start + session.minutes * 60_000.0,
    }
}

// Counts how many days after its start day a session ended, never less than zero.
pub fn end_day_offset(start_ms: f64, end_ms: f64) -> i64 {
    match (local_day(start_ms), local_day(end_ms)) {
        (Some(start), Some(end)) => (end - start).num_days().max(0),
        _ => 0,
    }
}

// ------------ Wording ------------
// Hours in short, a day's tooltip and heading, and a session's time range in the chosen clock.

// Formats minutes as rounded hours in short, or as less than an hour for a short time.
pub fn fmt_hours_short(min: f64) -> String {
    if min <= 0.0 {
        return tv("games.playtime.hoursShort", &[("h", Arg::Number(0.0))]);
    }
    let h = (min / 60.0 + 0.5).floor();
    if h < 1.0 {
        t("games.playtime.lessThanHour")
    } else {
        tv("games.playtime.hoursShort", &[("h", Arg::Number(h))])
    }
}

// Formats a day for its chart tooltip with weekday, day and month.
pub fn fmt_day_tip(date: NaiveDate) -> String {
    fmt_date(noon(date), DateParts { weekday: true, day: true, month: true, year: false })
}

// Formats a day's heading, naming today and yesterday and adding the year for another year.
pub fn fmt_day_heading(today: NaiveDate, date: NaiveDate) -> String {
    let tip = || Arg::Text(fmt_day_tip(date));
    match (today - date).num_days() {
        0 => tv("games.playtime.todayHeading", &[("date", tip())]),
        1 => tv("games.playtime.yesterdayHeading", &[("date", tip())]),
        _ if date.year() != today.year() => {
            fmt_date(noon(date), DateParts { weekday: true, day: true, month: true, year: true })
        }
        _ => fmt_day_tip(date),
    }
}

// Formats a session's start and end times in the chosen clock.
pub fn fmt_time_range(start_ms: f64, end_ms: f64, fmt: TimeFormat) -> String {
    let (start, end) = (fmt_clock_time(start_ms, fmt), fmt_clock_time(end_ms, fmt));
    tv("games.playtime.timeRange", &[("start", Arg::Text(start)), ("end", Arg::Text(end))])
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::views::data::ResourceQuality::{Hd, Sd, Uhd};
    use crate::views::ipc::{game_config, GameConfig, PendingInstall, QualityFiles, QueueJob};

    use super::*;

    // ------------ Game Actions Tests ------------
    // What the quality check says about the selected quality, the one that launches and the files on disk; when a
    // quality switch is pending; what blocks or words an uninstall; and which entries the region choice lists.

    const WUWA: &str = "Wuthering Waves";

    fn check(change: impl FnOnce(&mut QualityCheck)) -> QualityCheck {
        let mut check = QualityCheck {
            selected: Uhd,
            launch_with: Uhd,
            on_disk: vec![Uhd],
            files: HashMap::from([(Uhd, QualityFiles { present: 100.0, total: 100.0 })]),
        };
        change(&mut check);
        check
    }

    fn files(list: &[(ResourceQuality, f64)]) -> HashMap<ResourceQuality, QualityFiles> {
        list.iter().map(|(q, present)| (*q, QualityFiles { present: *present, total: 100.0 })).collect()
    }

    #[test]
    fn is_happy_when_the_selected_quality_is_whole_and_is_what_launches() {
        let said = describe_quality_check(&check(|_| {}), WUWA);
        assert_eq!(said.kind, NotifType::Success);
        assert_eq!(said.title, "Wuthering Waves is set up for UHD");
    }

    #[test]
    fn says_when_the_files_are_all_there_but_a_different_quality_launches() {
        let said = describe_quality_check(
            &check(|c| {
                c.launch_with = Hd;
                c.on_disk = vec![Hd];
            }),
            WUWA,
        );
        assert_eq!(said.kind, NotifType::Warning);
        assert_eq!(said.title, "Wuthering Waves launches at HD, not UHD");
    }

    #[test]
    fn counts_the_files_of_an_unfinished_quality() {
        let said = describe_quality_check(
            &check(|c| {
                c.launch_with = Hd;
                c.on_disk = vec![Hd];
                c.files = files(&[(Hd, 100.0), (Uhd, 40.0)]);
            }),
            WUWA,
        );
        assert_eq!(said.title, "Wuthering Waves's UHD files are incomplete");
        assert!(said.text.contains("40 of 100 UHD files"), "{}", said.text);
    }

    #[test]
    fn names_the_quality_that_is_on_disk_when_the_selected_one_is_not() {
        let said = describe_quality_check(
            &check(|c| {
                c.launch_with = Hd;
                c.on_disk = vec![Hd];
                c.files = files(&[(Hd, 100.0), (Uhd, 0.0)]);
            }),
            WUWA,
        );
        assert_eq!(said.title, "Wuthering Waves isn't on UHD");
        assert!(said.text.contains("HD is what is on disk"), "{}", said.text);
        assert!(said.text.contains("Apply downloads"), "{}", said.text);
    }

    #[test]
    fn copes_with_nothing_on_disk_at_all() {
        let said = describe_quality_check(
            &check(|c| {
                c.on_disk = Vec::new();
                c.files = HashMap::new();
            }),
            WUWA,
        );
        assert_eq!(said.text, "UHD is selected, but none of its files are on disk. Apply downloads them.");
    }

    #[test]
    fn joins_the_qualities_on_disk_two_at_a_time() {
        assert_eq!(join_labels(&[]), "");
        assert_eq!(join_labels(&[Sd]), "SD");
        assert_eq!(join_labels(&[Sd, Hd]), "SD and HD");
        assert_eq!(join_labels(&[Sd, Hd, Uhd]), "SD and HD and UHD");
    }

    #[test]
    fn a_switch_is_pending_only_for_an_installed_managed_game_whose_files_are_another_quality() {
        let info = |installed: Vec<ResourceQuality>, steam| ResourceQualityInfo {
            installed,
            sizes: None,
            steam_quality: steam,
        };
        let hd_only = info(vec![Hd], None);
        let state = quality_of(GameId::Wuwa, Uhd, Some(&hd_only), true, false);
        assert!(state.pending && state.loaded && !state.steam_locked);
        assert_eq!((state.quality, state.installed_label.as_str()), (Uhd, "HD"));
        assert!(!quality_of(GameId::Wuwa, Uhd, Some(&hd_only), false, false).pending);
        assert!(!quality_of(GameId::Wuwa, Hd, Some(&hd_only), true, false).pending);
        assert!(!quality_of(GameId::Wuwa, Uhd, Some(&info(Vec::new(), None)), true, false).pending);
        let unloaded = quality_of(GameId::Wuwa, Uhd, None, true, true);
        assert!(!unloaded.loaded && !unloaded.pending && unloaded.checking);
        let locked = quality_of(GameId::Wuwa, Uhd, Some(&info(vec![Hd, Uhd], Some(Hd))), true, false);
        assert_eq!((locked.quality, locked.steam_locked, locked.pending), (Hd, true, false));
        assert_eq!(locked.installed_label, "HD + UHD");
    }

    #[test]
    fn a_running_game_or_one_with_a_job_cannot_be_uninstalled() {
        let mut stores = Stores::default();
        stores.games.installed.push(GameId::Wuwa);
        let free = GameActions::read(&stores, GameId::Wuwa, None);
        assert!(free.installed && !free.partial && free.uninstall_blocker.is_none());
        stores.queue.jobs.push(QueueJob { game_id: "wuwa".into(), phase: "downloading".into(), ..QueueJob::default() });
        let busy = GameActions::read(&stores, GameId::Wuwa, None);
        assert!(busy.job_active);
        assert_eq!(busy.uninstall_blocker, Some(job_active_blocker()));
        stores.games.running.push(GameId::Wuwa);
        let running = GameActions::read(&stores, GameId::Wuwa, None);
        assert_eq!(running.uninstall_blocker.as_deref(), Some("Close Wuthering Waves first."));
        stores.queue.jobs[0].phase = "done".into();
        assert!(!GameActions::read(&stores, GameId::Wuwa, None).job_active);
    }

    #[test]
    fn only_an_unfinished_install_is_partial_and_only_an_installed_steam_game_is_a_steam_copy() {
        let mut stores = Stores::default();
        let pending = PendingInstall { path: "D:/Games".into(), version_type: "default".into() };
        stores.games.pending_installs.insert(GameId::Zzz, pending);
        let steam = SteamInstall { is_steam_install: true, steam_found: true, launch_via_steam: true };
        let partial = GameActions::read(&stores, GameId::Zzz, Some(steam.clone()));
        assert!(partial.partial && !partial.steam_copy);
        stores.games.installed.push(GameId::Zzz);
        let installed = GameActions::read(&stores, GameId::Zzz, Some(steam));
        assert!(!installed.partial && installed.steam_copy);
        assert!(!GameActions::read(&stores, GameId::Zzz, None).steam_copy);
    }

    #[test]
    fn the_uninstall_message_tells_a_steam_copy_and_the_mods_that_go_with_it() {
        assert_eq!(uninstall_message(WUWA, false, 0), t("actions.game.uninstall.files"));
        assert!(uninstall_message(WUWA, false, 1).contains("along with the mod you installed"));
        assert!(uninstall_message(WUWA, false, 3).contains("the 3 mods"));
        assert!(uninstall_message(WUWA, true, 0).starts_with("Steam will ask you"));
        assert!(uninstall_message(WUWA, true, 0).contains(WUWA));
        assert!(uninstall_message(WUWA, true, 2).contains("The 2 mods"));
    }

    #[test]
    fn the_region_choice_lists_global_first_then_only_the_ready_regions() {
        let values = |options: Option<Vec<(String, String)>>| -> Vec<String> {
            options.unwrap_or_default().into_iter().map(|(value, _)| value).collect()
        };
        let ready = [GameId::Hi3Kr, GameId::Hi3Jp, GameId::GenshinCn];
        assert_eq!(values(region_options(GameId::Hi3, &ready, &[])), ["hi3", "hi3-jp", "hi3-kr"]);
        assert_eq!(values(region_options(GameId::Hi3Jp, &ready, &[])), ["hi3", "hi3-jp", "hi3-kr"]);
        assert_eq!(values(region_options(GameId::Hi3Tw, &[], &[])), ["hi3", "hi3-tw"]);
        assert_eq!(region_options(GameId::Hsr, &ready, &[]), None);
        assert_eq!(region_options(GameId::Bd2, &ready, &[]), None);
        let marked = region_options(GameId::Genshin, &ready, &[GameId::GenshinCn]).unwrap_or_default();
        assert_eq!(marked[0].1, t("games.regions.global"));
        assert_eq!(marked[1].1, tv("games.regions.installed", &[("region", text(&t("games.regions.cn")))]));
        let mut stores = Stores::default();
        stores.library.ready_regions = ready.to_vec();
        let select = region_select(&stores, GameId::GenshinCn, true);
        assert!(select.is_some_and(|select| select.value == "genshin-cn" && select.disabled));
    }

    #[test]
    fn a_quality_is_called_by_its_label() {
        assert_eq!([quality_label(Sd), quality_label(Hd), quality_label(Uhd)], ["SD", "HD", "UHD"]);
        assert!(SKIP_LINKED_CHECK.contains(&GameId::Bd2) && !SKIP_LINKED_CHECK.contains(&GameId::Wuwa));
    }

    // ------------ Download Jobs Tests ------------
    // A job's stages, phase labels and overall percent.

    fn stage_job(kind: &str, phase: &str, percent: f64, total: f64) -> QueueJob {
        QueueJob {
            id: "j".to_string(),
            game_id: "g".to_string(),
            kind: kind.to_string(),
            phase: phase.to_string(),
            total,
            percent,
            ..QueueJob::default()
        }
    }

    fn job(change: impl FnOnce(&mut QueueJob)) -> QueueJob {
        let mut job = stage_job("install", "downloading", 40.0, 1000.0);
        job.downloaded = 400.0;
        change(&mut job);
        job
    }

    fn index_of(kind: &str, phase: &str) -> isize {
        stage_index_for(&stage_job(kind, phase, 0.0, 0.0), stages_for(kind))
    }

    #[test]
    fn a_cleanup_is_one_cancellable_stage_that_can_be_retried() {
        let cleaning = stage_job("cleanup", "finalizing", 0.0, 0.0);
        assert_eq!(phase_label(&cleaning), t("stages.phase.cleaningUp"));
        assert_eq!(stages_for("cleanup").iter().map(|stage| stage.id).collect::<Vec<_>>(), ["cleanup"]);
        assert_eq!((index_of("cleanup", "downloading"), index_of("cleanup", "finalizing")), (0, 0));
        assert_eq!(overall_percent(&stage_job("cleanup", "done", 100.0, 0.0), "cleanup"), 100.0);
        assert!(can_cancel_job(&cleaning) && !can_pause_job(&cleaning) && can_retry_kind("cleanup"));
        assert_eq!(phase_label(&stage_job("verify", "verifying", 0.0, 0.0)), t("stages.phase.verifying"));
    }

    #[test]
    fn says_a_job_held_for_a_running_game_is_paused_while_you_play() {
        assert_eq!(phase_label(&job(|j| j.held_for_game = true)), "Paused while you play");
        assert_eq!(
            phase_label(&job(|j| {
                j.held_for_game = true;
                j.paused = true;
            })),
            "Paused"
        );
    }

    #[test]
    fn keeps_a_repair_that_is_still_fetching_on_the_scan_stage() {
        assert_eq!(index_of("repair", "downloading"), 0);
        assert_eq!(index_of("repair", "validating"), 1);
        assert_eq!(index_of("repair", "verifying"), 1);
        assert_eq!(index_of("repair", "repairing"), 2);
    }

    #[test]
    fn maps_install_and_move_phases_to_their_own_stages() {
        assert_eq!(index_of("install", "scanning"), 0);
        assert_eq!(stage_index_for(&stage_job("install", "downloading", 0.0, 1024.0), stages_for("install")), 1);
        assert_eq!(index_of("install", "validating"), 2);
        assert_eq!(index_of("install", "extracting"), 2);
        assert_eq!(index_of("update", "finalizing"), 2);
        assert_eq!(phase_label(&stage_job("update", "finalizing", 0.0, 0.0)), "Finalizing");
        assert!(!can_pause_job(&stage_job("update", "finalizing", 0.0, 0.0)));
        assert_eq!(index_of("move", "downloading"), 0);
        assert_eq!(index_of("move", "moving"), 0);
    }

    #[test]
    fn handles_queued_and_done() {
        assert_eq!(index_of("repair", "queued"), -1);
        assert_eq!(index_of("repair", "done"), 3);
    }

    #[test]
    fn shows_a_downloads_check_as_its_own_stage_before_download() {
        let stages = stages_for("update");
        assert_eq!(stages.iter().map(|stage| stage.id).collect::<Vec<_>>(), ["check", "download", "finalize"]);
        assert_eq!(index_of("update", "scanning"), 0);
        assert_eq!(index_of("update", "downloading"), 0);
        assert_eq!(stage_index_for(&stage_job("update", "downloading", 0.0, 1024.0), stages), 1);
        assert_eq!(index_of("repair", "scanning"), 1);
        assert_eq!(index_of("cleanup", "scanning"), 0);
    }

    #[test]
    fn never_moves_a_repair_backwards_from_fetching_to_validating() {
        let fetching = overall_percent(&stage_job("repair", "downloading", 100.0, 0.0), "repair");
        let validating = overall_percent(&stage_job("repair", "validating", 0.0, 0.0), "repair");
        assert!(fetching <= validating);
    }

    #[test]
    fn starts_a_repairs_replace_stage_where_its_file_check_ended() {
        let checked = overall_percent(&stage_job("repair", "verifying", 100.0, 0.0), "repair");
        let replacing = overall_percent(&stage_job("repair", "repairing", 0.0, 0.0), "repair");
        assert!((replacing - checked).abs() < 1e-9);
        assert!(replacing < 100.0);
    }

    #[test]
    fn shows_patching_on_the_download_stage_and_lets_it_pause() {
        let patching = stage_job("update", "patching", 50.0, 2048.0);
        assert_eq!(phase_label(&patching), "Patching");
        assert_eq!(index_of("update", "patching"), 1);
        assert!(can_pause_job(&patching) && can_cancel_job(&patching));
        assert!(is_patching(&patching) && !is_job_downloading(&patching));
    }

    #[test]
    fn names_the_download_stage_patch_while_it_patches_and_says_when_it_checks() {
        let stages = stages_for("update");
        let label = |phase: &str, index: usize| stage_label(&stage_job("update", phase, 25.0, 2048.0), &stages[index]);
        assert_eq!((label("patching", 1), label("downloading", 1)), ("Patch".to_string(), t("common.download")));
        assert_eq!((label("patching", 0), label("patching", 2)), (t("stages.check"), t("stages.finalize")));
        let checking = QueueJob { checking: true, ..stage_job("update", "downloading", 20.0, 2048.0) };
        assert_eq!(phase_label(&checking), "Checking");
        assert_eq!(stage_index_for(&checking, stages), 1, "the check of a fetched round stays on the download stage");
        assert_eq!(phase_label(&QueueJob { paused: true, ..checking }), "Paused");
    }

    #[test]
    fn maps_the_engines_one_download_stage_percent_across_the_patch_rounds() {
        let rounds = [
            ("scanning", 100.0, 4096.0),
            ("downloading", 0.0, 1024.0),
            ("downloading", 25.0, 1024.0),
            ("downloading", 25.0, 1024.0),
            ("patching", 25.0, 2048.0),
            ("patching", 60.0, 2048.0),
            ("downloading", 60.0, 0.0),
            ("downloading", 80.0, 512.0),
            ("downloading", 100.0, 512.0),
            ("verifying", 30.0, 512.0),
            ("finalizing", 60.0, 0.0),
        ];
        let mut last = 0.0;
        for (phase, percent, total) in rounds {
            let job = stage_job("update", phase, percent, total);
            let now = overall_percent(&job, "update");
            assert!(now >= last, "{phase} {percent}: {now} after {last}");
            assert!(now < 100.0);
            last = now;
        }
        let patching = stage_job("update", "patching", 45.0, 2048.0);
        assert_eq!(stage_percent(&patching), 45.0);
        let downloading = stage_job("update", "downloading", 45.0, 2048.0);
        assert!((overall_percent(&patching, "update") - overall_percent(&downloading, "update")).abs() < 1e-9);
        assert_eq!(overall_percent(&stage_job("update", "done", 100.0, 0.0), "update"), 100.0);
    }

    #[test]
    fn restarts_a_refetch_after_a_failed_verify_on_the_download_stage() {
        let verified = overall_percent(&stage_job("update", "verifying", 30.0, 4096.0), "update");
        let refetch = overall_percent(&stage_job("update", "downloading", 0.0, 4096.0), "update");
        assert!(refetch < verified);
        assert_eq!(index_of("update", "downloading"), 0);
        assert_eq!(stage_index_for(&stage_job("update", "downloading", 0.0, 4096.0), stages_for("update")), 1);
    }

    #[test]
    fn counts_a_downloads_check_and_carries_on_from_it_into_the_download() {
        let checking = overall_percent(&stage_job("update", "scanning", 50.0, 1024.0), "update");
        let checked = overall_percent(&stage_job("update", "scanning", 100.0, 1024.0), "update");
        let started = overall_percent(&stage_job("update", "downloading", 0.0, 1024.0), "update");
        assert!(checking > 0.0);
        assert!((checked - started).abs() < 1e-9);
        assert!(started < 100.0);
        assert_eq!(stage_percent(&stage_job("update", "scanning", 90.0, 1024.0)), 90.0);
    }

    // ------------ Loaders Tests ------------
    // The loader keeps only the newest answer, and a remembered read keeps its last good answer through a failed one
    // and through an older fetch that answers late.

    #[test]
    fn the_loader_shows_only_the_answer_to_its_newest_ask() {
        let mut load = Load::default();
        let first = load.ask();
        assert_eq!(load.get(), None);
        let second = load.ask();
        assert!(!load.answer(first, "old"));
        assert_eq!(load.get(), None);
        assert!(load.answer(second, "new"));
        assert_eq!(load.get(), Some(&"new"));
        load.ask();
        assert_eq!(load.get(), None);
    }

    #[test]
    fn keeps_the_last_good_game_settings_when_a_later_read_fails() {
        let read = reads::game_config(GameId::Wuwa);
        let mut answers = Answers::default();
        let good = json!({ "success": true, "values": { "games.wuwa.launchArgs": "-dx11" } });
        let first = answers.begin(&read.key);
        answers.settle(&read.key, first, Some(&good));
        let second = answers.begin(&read.key);
        answers.settle(&read.key, second, None);
        let kept = answers.answers.get(&read.key).and_then(|reply| reply["values"].as_object()).unwrap();
        let config: GameConfig = game_config(GameId::Wuwa, kept);
        assert_eq!(config.launch_args, "-dx11");
    }

    #[test]
    fn an_older_fetch_that_answers_late_does_not_replace_a_newer_one() {
        let mut answers = Answers::default();
        let old = answers.begin("k");
        let new = answers.begin("k");
        answers.settle("k", new, Some(&json!(2)));
        answers.settle("k", old, Some(&json!(1)));
        assert_eq!(answers.answers["k"], json!(2));
    }

    #[test]
    fn a_warm_up_runs_once_and_never_over_a_kept_answer() {
        let mut answers = Answers::default();
        assert!(answers.warms("a"));
        assert!(!answers.warms("a"));
        answers.answers.insert("b".to_string(), json!(true));
        assert!(!answers.warms("b"));
        assert!(answers.refreshes("b"), "a refresh reads over a kept answer");
        assert!(!answers.refreshes("b") && !answers.refreshes("a"), "but never over a read still running");
    }

    #[test]
    fn every_read_has_its_own_key_and_the_web_channel() {
        let all = [
            reads::steam_install(GameId::Zzz),
            reads::install_path_health(GameId::Zzz),
            reads::applied_voice_packs(GameId::Zzz),
            reads::resource_quality(GameId::Zzz, true),
            reads::resource_quality(GameId::Zzz, false),
            reads::game_config(GameId::Zzz),
            reads::content_packs(GameId::Zzz),
            reads::fps_unlock(GameId::Zzz),
            reads::mods_status(GameId::Zzz),
            reads::overlay_config(),
            reads::overlay_status(),
            reads::overlay_loader_settings(),
        ];
        let keys: HashSet<&str> = all.iter().map(|read| read.key.as_str()).collect();
        assert_eq!(keys.len(), all.len());
        assert_eq!(all[0].key, "steam-install:zzz");
        assert_eq!(
            all[3],
            Remembered {
                key: "resource-quality:zzz:true".to_string(),
                channel: "get-resource-quality",
                args: vec![json!("zzz"), json!(true)],
            }
        );
        assert!(all[11].args.is_empty());
    }

    // ------------ Page Preload Tests ------------
    // Checks install warm-up candidates, the pauses for power saving and games, rewarm timing and thumbnail fetches.

    #[test]
    fn every_sidebar_game_left_to_install_is_warmed_steam_ones_too() {
        let steam = GameId::ALL.into_iter().find(|id| !is_managed(*id));
        let mut visible = vec![GameId::Wuwa, GameId::Zzz];
        visible.extend(steam);
        let warmed = install_candidates(&visible, |id| id == GameId::Zzz);
        let mut wanted = vec![GameId::Wuwa];
        wanted.extend(steam);
        assert_eq!(warmed, wanted);
        assert!(install_candidates(&visible, |_| true).is_empty());
    }

    #[test]
    fn the_warm_up_waits_for_the_first_show_and_pauses_for_power_saving_and_games() {
        let mut stores = Stores::default();
        assert!(!open_for(&stores, false));
        assert!(open_for(&stores, true));
        stores.ui.power_save = true;
        assert!(!open_for(&stores, true));
        stores.ui.power_save = false;
        stores.games.running.push(GameId::Zzz);
        assert!(!open_for(&stores, true));
    }

    #[test]
    fn a_show_warms_again_only_two_minutes_after_the_last_warm_up() {
        assert!(rewarm_due(None, 0.0));
        assert!(!rewarm_due(Some(1_000.0), 1_000.0 + REWARM_AFTER_MS - 1.0));
        assert!(rewarm_due(Some(1_000.0), 1_000.0 + REWARM_AFTER_MS));
    }

    #[test]
    fn mod_thumbnails_are_fetched_a_few_at_a_time() {
        let left = (0..10).map(|n| (format!("https://a/{n}.png"), false)).collect();
        let mut fetching = Fetching { left, running: 0 };
        assert_eq!(fetching.take().len(), THUMB_FETCHES);
        assert!(fetching.take().is_empty(), "nothing more starts until one lands");
        fetching.landed();
        let next = fetching.take();
        assert_eq!(next, vec![(format!("https://a/{THUMB_FETCHES}.png"), false)]);
        for _ in 0..THUMB_FETCHES {
            fetching.landed();
        }
        assert_eq!(fetching.take().len(), THUMB_FETCHES);
        fetching.landed();
        assert_eq!(fetching.take().len(), 1);
        assert!(fetching.take().is_empty() && fetching.left.is_empty());
    }

    // ------------ Install Preload Tests ------------
    // How long a build stays fresh, how long its snapshot stays usable, and how much shorter a failed one lasts.

    const START: f64 = 1_773_565_200_000.0;

    fn good() -> InstallSnapshot {
        InstallSnapshot {
            path: "D:/Games".to_string(),
            preview: Some(InstallPreview::default()),
            ..InstallSnapshot::default()
        }
    }

    fn built(snapshot: &InstallSnapshot) -> Preloads {
        let mut preloads = Preloads::default();
        preloads.begin(GameId::Wuwa, START);
        assert!(preloads.finish(GameId::Wuwa, snapshot, START).is_empty());
        preloads
    }

    #[test]
    fn a_build_is_shared_for_a_minute_and_its_snapshot_used_for_ten() {
        let preloads = built(&good());
        assert!(preloads.reusable(GameId::Wuwa, START + 59_999.0));
        assert!(!preloads.reusable(GameId::Wuwa, START + 60_000.0));
        assert_eq!(preloads.peek(GameId::Wuwa, START + 599_999.0), Some(&good()));
        assert_eq!(preloads.peek(GameId::Wuwa, START + 600_000.0), None);
        assert!(!preloads.reusable(GameId::Zzz, START));
    }

    #[test]
    fn a_failed_snapshot_lasts_five_seconds() {
        let failed = InstallSnapshot { preview_failed: true, ..good() };
        let preloads = built(&failed);
        assert!(preloads.reusable(GameId::Wuwa, START + 4_999.0));
        assert!(!preloads.reusable(GameId::Wuwa, START + 5_000.0));
        assert!(preloads.peek(GameId::Wuwa, START + 4_999.0).is_some());
        assert_eq!(preloads.peek(GameId::Wuwa, START + 5_000.0), None);
    }

    #[test]
    fn a_new_build_keeps_the_last_snapshot_and_its_waiters_until_it_lands() {
        let mut preloads = built(&good());
        preloads.begin(GameId::Wuwa, START + 70_000.0);
        assert!(preloads.wait(GameId::Wuwa, Box::new(|_, _, _| {})).is_none());
        assert_eq!(preloads.peek(GameId::Wuwa, START + 70_000.0), Some(&good()));
        preloads.begin(GameId::Wuwa, START + 71_000.0);
        let newer = InstallSnapshot { free: 5.0, ..good() };
        assert_eq!(preloads.finish(GameId::Wuwa, &newer, START + 72_000.0).len(), 1);
        assert_eq!(preloads.peek(GameId::Wuwa, START + 72_000.0), Some(&newer));
        assert!(preloads.wait(GameId::Wuwa, Box::new(|_, _, _| {})).is_some());
    }

    #[test]
    fn a_snapshot_is_made_from_its_parts() {
        let gather = Gather {
            def: Some(DefaultInstallPath { path: "D:/Games".to_string(), max_root_length: 80.0, folder_name: None }),
            disk: Some(DiskSpace { free: 10.0, total: 20.0, path: None }),
            preview_error: Some("Offline.".to_string()),
            ..Gather::default()
        };
        let snapshot = gather.snapshot();
        assert_eq!((snapshot.path.as_str(), snapshot.max_root_length, snapshot.free), ("D:/Games", 80.0, 10.0));
        assert!(snapshot.preview_failed && snapshot.failed());
        assert_eq!(snapshot.preview_error.as_deref(), Some("Offline."));
        let usable = Gather {
            preview: Some(InstallPreview::default()),
            preview_error: Some("x".to_string()),
            ..Gather::default()
        };
        assert_eq!(usable.snapshot().preview_error, None);
    }

    // ------------ Playtime Stats Tests ------------
    // Range totals, streaks and grouping by day, against a fixed local "today".

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap()
    }

    fn key(days_back: u32) -> String {
        date_key(days_ago(today(), days_back))
    }

    fn daily(days: &[(u32, &[(&str, f64)])]) -> DailyMap {
        days.iter()
            .map(|(back, games)| (key(*back), games.iter().map(|(id, min)| (id.to_string(), *min)).collect()))
            .collect()
    }

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> f64 {
        Local.with_ymd_and_hms(y, m, d, h, min, 0).earliest().unwrap().timestamp_millis() as f64
    }

    fn wuwa() -> GameFilter {
        GameFilter::Game(GameId::Wuwa)
    }

    fn zzz() -> GameFilter {
        GameFilter::Game(GameId::Zzz)
    }

    fn sample() -> DailyMap {
        daily(&[
            (0, &[("wuwa", 30.0), ("zzz", 10.0)]),
            (6, &[("wuwa", 20.0)]),
            (7, &[("wuwa", 100.0)]),
            (13, &[("zzz", 5.0)]),
        ])
    }

    #[test]
    fn adds_every_games_minutes_over_the_last_n_days_today_included() {
        assert_eq!(key(0), "2026-03-15");
        assert_eq!(range_total(today(), &sample(), 7, GameFilter::All, 0), 60.0);
        assert_eq!(range_total(today(), &sample(), 1, GameFilter::All, 0), 40.0);
    }

    #[test]
    fn counts_only_the_filtered_game() {
        assert_eq!(range_total(today(), &sample(), 7, wuwa(), 0), 50.0);
        assert_eq!(range_total(today(), &sample(), 7, zzz(), 0), 10.0);
        assert_eq!(range_total(today(), &sample(), 7, GameFilter::Game(GameId::Genshin), 0), 0.0);
    }

    #[test]
    fn starts_the_range_the_given_number_of_days_back() {
        assert_eq!(range_total(today(), &sample(), 7, GameFilter::All, 7), 105.0);
        assert_eq!(range_total(today(), &sample(), 7, wuwa(), 7), 100.0);
    }

    #[test]
    fn gives_zero_with_no_days_or_no_data() {
        assert_eq!(range_total(today(), &sample(), 0, GameFilter::All, 0), 0.0);
        assert_eq!(range_total(today(), &DailyMap::new(), 30, GameFilter::All, 0), 0.0);
    }

    #[test]
    fn counts_the_current_run_through_today_and_the_longest_run() {
        let five: &[(&str, f64)] = &[("wuwa", 5.0)];
        let days = daily(&[(0, five), (1, &[("zzz", 5.0)]), (2, five), (10, five), (11, five), (12, five), (13, five)]);
        assert_eq!(compute_streaks(today(), &days, GameFilter::All), Streaks { current: 3, longest: 4 });
    }

    #[test]
    fn keeps_a_run_going_from_yesterday_when_today_has_nothing_yet() {
        let days = daily(&[(1, &[("wuwa", 5.0)]), (2, &[("wuwa", 5.0)])]);
        assert_eq!(compute_streaks(today(), &days, GameFilter::All), Streaks { current: 2, longest: 2 });
    }

    #[test]
    fn ends_the_current_run_after_a_missed_day() {
        let days = daily(&[(2, &[("wuwa", 5.0)]), (3, &[("wuwa", 5.0)])]);
        assert_eq!(compute_streaks(today(), &days, GameFilter::All), Streaks { current: 0, longest: 2 });
    }

    #[test]
    fn counts_only_the_filtered_games_days() {
        let days = daily(&[(0, &[("wuwa", 5.0)]), (1, &[("zzz", 5.0)]), (2, &[("wuwa", 5.0)])]);
        assert_eq!(compute_streaks(today(), &days, wuwa()), Streaks { current: 1, longest: 1 });
        assert_eq!(compute_streaks(today(), &days, zzz()), Streaks { current: 1, longest: 1 });
    }

    #[test]
    fn ignores_days_with_zero_minutes_and_days_past_a_year_back() {
        let days = daily(&[(0, &[("wuwa", 0.0)]), (400, &[("wuwa", 5.0)]), (401, &[("wuwa", 5.0)])]);
        assert_eq!(compute_streaks(today(), &days, GameFilter::All), Streaks { current: 0, longest: 0 });
    }

    #[test]
    fn groups_items_by_their_local_day_keeping_first_seen_order() {
        let items = [
            ("a", at(2026, 3, 15, 23, 50)),
            ("b", at(2026, 3, 15, 0, 5)),
            ("c", at(2026, 3, 14, 18, 0)),
            ("d", at(2026, 3, 15, 12, 0)),
        ];
        let groups = group_by_day(items, |(_, at)| *at);
        let keys: Vec<&str> = groups.iter().map(|group| group.key.as_str()).collect();
        assert_eq!(keys, ["2026-03-15", "2026-03-14"]);
        let ids: Vec<Vec<&str>> = groups.iter().map(|group| group.items.iter().map(|(id, _)| *id).collect()).collect();
        assert_eq!(ids, [vec!["a", "b", "d"], vec!["c"]]);
    }

    #[test]
    fn dates_each_group_on_its_day() {
        let groups = group_by_day([at(2026, 1, 1, 0, 1)], |ms| *ms);
        assert_eq!(groups[0].key, "2026-01-01");
        assert_eq!(groups[0].date, NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        assert_eq!(noon(groups[0].date), at(2026, 1, 1, 12, 0));
    }

    #[test]
    fn gives_no_groups_for_no_items() {
        assert!(group_by_day(Vec::<f64>::new(), |ms| *ms).is_empty());
    }
}
