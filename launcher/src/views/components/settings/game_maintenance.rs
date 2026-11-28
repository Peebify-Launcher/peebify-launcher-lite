// ------------ Game Maintenance ------------
// The per-game part of Settings, Games: updates, repair, folders and removal, the voice packs. The launch options and
// the danger zone below them are in game_launch_options.rs.

use std::collections::HashMap;

use serde_json::{json, Value};

use peebify_ui::event::{Event, Hit, Input};
use peebify_ui::look::{Content, Dim, Direction, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::NodeId;
use peebify_ui::stage::Stage;

use super::game_launch_options::{CardRow, Control, LaunchOptions, Picked};
use super::setting_row::{ExpanderProps, SettingsExpander};
use crate::views::app::{Cx, Screens};
use crate::views::components::ui::controls::{ActionButton, ButtonProps, SegmentProps, Toggle, ToggleProps};
use crate::views::components::ui::panels::{CardProps, GroupProps, SettingsGroup};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{flow, label, plain_text, Icon};
use crate::views::data::games::{supports_quick_repair, GameId};
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::game_actions::{
    job_active_blocker, load_mods_force_dx11, load_quality, load_steam, mods_force_dx11, quality_state, GameActions,
    QualityState,
};
use crate::views::lib::hooks::now_ms;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{
    CALENDAR_CLOCK, FOLDER_INPUT, LANGUAGES, LIST_CHECKS, POWER, REFRESH_CW, VOLUME_2, WRENCH,
};
use crate::views::lib::ipc::{
    applied_voice_packs, game_config, set_config_value, GameConfig, GameUpdatePrefs, UpdateSchedule,
    DEFAULT_VOICE_PACK, VOICE_PACK_OPTIONS,
};
use crate::views::lib::ipc_games::{
    clean_game_files, content_packs, download_enqueue, install_path_health, set_content_packs, ContentPack,
    ContentPackList, InstallPathHealth,
};
use crate::views::lib::launcher_hooks::{fetch_remembered, reads, recall, remember_answer};
use crate::views::store::customization_store::set_voice_pack;
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::{Changed, Stores};
use crate::views::theme::{self, white};

// Returns a card icon of the given shape at the settings card size.
fn icon(shape: &'static [&'static str]) -> Option<Icon> {
    Some(Icon { shape, size: 18.0, spin: false })
}

// Returns plain button settings with the given label, enabled or not.
fn button(label: String, disabled: bool) -> ButtonProps {
    ButtonProps { label, disabled, ..ButtonProps::default() }
}

// Returns the game name argument the translated strings take.
fn named(name: &str) -> [(&'static str, Arg); 1] {
    [("game", Arg::Text(name.to_string()))]
}

// Pushes a notification and marks the notification list as changed.
fn notify(stores: &mut Stores, notice: Notice) {
    stores.notifications.push(notice, now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// Marks the games as changed so the page redraws with a fresh answer.
fn heard(cx: &mut Cx<'_>) {
    cx.stores.changed.insert(Changed::GAMES);
}

const PATH_MEASURE: f32 = 56.0;

// Measures the width of one digit in the path font, never under one pixel.
fn measure_of(cx: &mut Cx<'_>) -> f32 {
    Stage::of(cx.ui).measure(&label("0", theme::tailwind_mono(11.5, 400), white(1.0)), 1.0).width.max(1.0)
}

// ------------ The Game's Config ------------
// Auto update, launch arguments and the custom launcher, remembered per game: the page opens with the last answer and
// takes the fresh one; a change is written into the remembered answer as well as saved.

// Returns the game's remembered config, or nothing until it has been read.
pub fn config_of(cx: &mut Cx<'_>, id: GameId) -> Option<GameConfig> {
    let values = recall(cx.ui, &reads::game_config(id))?.get("values")?.as_object()?.clone();
    Some(game_config(id, &values))
}

// Builds the game's config in the shape the config read answers with.
fn config_value(id: GameId, config: &GameConfig) -> Value {
    let key = |field: &str| format!("games.{}.{field}", id.as_str());
    let mut values = serde_json::Map::new();
    values.insert(key("autoUpdate"), json!(config.prefs.auto_update));
    values.insert(key("autoUpdateOnStartup"), json!(config.prefs.auto_update_on_startup));
    values.insert(key("autoUpdateSchedule"), json!(config.prefs.auto_update_schedule.as_str()));
    values.insert(key("launchArgs"), json!(config.launch_args));
    values.insert(key("customLauncher"), json!(config.custom_launcher));
    values.insert(key("launchViaSteam"), json!(config.launch_via_steam));
    json!({ "success": true, "values": values })
}

// Applies a change to the game's remembered config and redraws, doing nothing until it is known.
pub fn remember_config(cx: &mut Cx<'_>, id: GameId, change: impl FnOnce(&mut GameConfig)) {
    let Some(mut config) = config_of(cx, id) else {
        return;
    };
    change(&mut config);
    remember_answer(cx.ui, &reads::game_config(id), config_value(id, &config));
    heard(cx);
}

// ------------ What The Rows Know ------------
// One read of the game's state per update, shared with the launch options.

pub struct Facts {
    pub actions: GameActions,
    pub custom_launcher: String,
    pub mods_force_dx11: bool,
    pub quality: QualityState,
    prefs: Option<GameUpdatePrefs>,
    health: Option<InstallPathHealth>,
    voices: Option<Vec<String>>,
}

// Gathers what the rows need to know about the game in one read per update.
fn facts(cx: &mut Cx<'_>, id: GameId) -> Facts {
    let actions = GameActions::of(cx, id);
    let config = config_of(cx, id);
    let quality = quality_state(cx, id, actions.installed, true, None);
    let health = actions
        .installed
        .then(|| recall(cx.ui, &reads::install_path_health(id)).map(|raw| install_path_health(Some(raw))))
        .flatten();
    let voices = voices_wanted(&actions)
        .then(|| recall(cx.ui, &reads::applied_voice_packs(id)).and_then(|raw| applied_voice_packs(Some(raw))))
        .flatten();
    Facts {
        custom_launcher: config.as_ref().map(|config| config.custom_launcher.clone()).unwrap_or_default(),
        mods_force_dx11: mods_force_dx11(cx.ui, id),
        quality,
        prefs: config.map(|config| config.prefs),
        health,
        voices,
        actions,
    }
}

// Tells whether to read the applied voice packs: installed, managed, offering them and idle.
fn voices_wanted(actions: &GameActions) -> bool {
    actions.installed && actions.managed && actions.game.voice_pack_choice && !actions.job_active
}

const SCHEDULES: [(UpdateSchedule, &str, Option<&str>); 3] = [
    (UpdateSchedule::Off, "maintenance.schedule.never", None),
    (UpdateSchedule::Daily, "maintenance.schedule.daily", Some("maintenance.autoUpdateSummary.dailyCheck")),
    (UpdateSchedule::Weekly, "maintenance.schedule.weekly", Some("maintenance.autoUpdateSummary.weeklyCheck")),
];

// Returns the auto update row's summary of what it checks and when, or why it is unavailable.
fn auto_update_summary(installed: bool, managed: bool, prefs: Option<&GameUpdatePrefs>) -> String {
    let Some(prefs) = prefs.filter(|_| installed && managed) else {
        return match (installed, managed) {
            (false, _) => t("maintenance.autoUpdateSummary.installFirst"),
            (true, false) => t("maintenance.autoUpdateSummary.ownLauncher"),
            (true, true) => "\u{a0}".to_string(),
        };
    };
    if !prefs.auto_update {
        return t("maintenance.autoUpdateSummary.off");
    }
    let check =
        SCHEDULES.iter().find(|(value, ..)| *value == prefs.auto_update_schedule).and_then(|(.., check)| *check);
    let parts: Vec<String> = [
        prefs.auto_update_on_startup.then(|| t("maintenance.autoUpdateSummary.checksOnStartup")),
        check.filter(|_| prefs.auto_update_schedule != UpdateSchedule::Off).map(t),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        t("maintenance.autoUpdateSummary.on")
    } else {
        parts.join(" · ")
    }
}

// Returns why the game cannot be moved right now, or nothing when it can.
fn move_blocker(facts: &Facts) -> Option<String> {
    let actions = &facts.actions;
    if actions.job_active {
        Some(job_active_blocker())
    } else if actions.running && actions.installed && !actions.steam_copy {
        Some(tv("maintenance.closeGameFirst", &named(actions.game.name)))
    } else {
        None
    }
}

// Returns the repair row's quick, full and clean up buttons, quick only when the game supports it.
fn repair_controls(id: GameId, off: bool) -> Vec<Control> {
    let mut controls = Vec::new();
    if supports_quick_repair(id) {
        let tip = Some(t("maintenance.repair.quickTip"));
        controls.push(Control::Button { id: "quick", props: button(t("maintenance.repair.quick"), off), tip });
    }
    let tip = Some(t("maintenance.repair.fullTip"));
    controls.push(Control::Button { id: "full", props: button(t("maintenance.repair.full"), off), tip });
    let tip = Some(t("maintenance.repair.cleanUpTip"));
    controls.push(Control::Button { id: "cleanup", props: button(t("maintenance.repair.cleanUp"), off), tip });
    controls
}

// Returns the install folder's problem message when it is missing, too deep or not writable.
fn path_problem(health: Option<&InstallPathHealth>) -> Option<String> {
    health
        .filter(|health| health.missing || health.too_deep || health.not_writable)
        .map(|health| health.message.clone())
}

// ------------ Voice Packs ------------
// The spoken languages to install, for games that offer them; a new pick downloads now if installed.
// The answer is remembered per game, a game known to offer packs shows a loading row, and a failed read offers Retry.

#[derive(Default)]
struct Packs {
    game: Option<GameId>,
    seq: u64,
    packs: Option<Vec<ContentPack>>,
    loading: bool,
    failed: bool,
    busy: bool,
    support: HashMap<GameId, bool>,
}

// Returns the game's remembered content pack list unless that read failed.
fn known_packs(cx: &mut Cx<'_>, id: GameId) -> Option<ContentPackList> {
    let list = recall(cx.ui, &reads::content_packs(id)).map(|raw| content_packs(Some(raw)));
    list.filter(|list| !list.error)
}

// Shows the remembered packs at once and reads them again, ignoring answers to older reads.
fn load_packs(cx: &mut Cx<'_>, id: GameId) {
    let known = known_packs(cx, id);
    let packs = cx.ui.slot::<Packs>();
    packs.seq += 1;
    let seq = packs.seq;
    packs.game = Some(id);
    packs.packs = known.as_ref().filter(|known| known.supported).map(|known| known.packs.clone());
    packs.loading = known.is_none();
    packs.failed = false;
    heard(cx);
    fetch_remembered(cx, &reads::content_packs(id), move |cx, _, raw| {
        let read = content_packs(raw.as_ref());
        let packs = cx.ui.slot::<Packs>();
        if packs.seq != seq {
            return;
        }
        packs.support.insert(id, read.supported);
        packs.packs = (read.supported && !read.error).then_some(read.packs);
        (packs.failed, packs.loading) = (read.error, false);
        heard(cx);
    });
}

// Writes a pack in the shape the content pack read answers with.
fn pack_value(pack: &ContentPack) -> Value {
    let (tag, language, selected) = (&pack.tag, &pack.language, pack.selected);
    json!({ "tag": tag, "language": language, "bytes": pack.bytes, "files": pack.files, "selected": selected })
}

// Returns the chosen pack tags, or nothing when every pack is chosen.
fn chosen_tags(next: &[ContentPack]) -> Option<Vec<String>> {
    let chosen: Vec<String> = next.iter().filter(|pack| pack.selected).map(|pack| pack.tag.clone()).collect();
    (chosen.len() != next.len()).then_some(chosen)
}

// Saves a new pack choice right away, remembering it on success and restoring the old one on failure.
fn apply_packs(cx: &mut Cx<'_>, id: GameId, next: Vec<ContentPack>) {
    let packs = cx.ui.slot::<Packs>();
    let previous = packs.packs.replace(next.clone());
    packs.busy = true;
    heard(cx);
    set_content_packs(cx, id, chosen_tags(&next), move |cx, _, saved| {
        if saved {
            let packs: Vec<Value> = next.iter().map(pack_value).collect();
            let answer = json!({ "supported": true, "packs": packs });
            remember_answer(cx.ui, &reads::content_packs(id), answer);
        }
        let packs = cx.ui.slot::<Packs>();
        if !saved && packs.game == Some(id) {
            packs.packs = previous;
        }
        packs.busy = false;
        heard(cx);
    });
}

// Returns how many packs are chosen out of all and their total size, or that none are.
fn pack_summary(packs: &[ContentPack]) -> String {
    let selected: Vec<&ContentPack> = packs.iter().filter(|pack| pack.selected).collect();
    if selected.is_empty() {
        return t("settings.voicePacks.noneSelected");
    }
    let total: f64 = selected.iter().map(|pack| pack.bytes).sum();
    let vars = [
        ("selected", Arg::Number(selected.len() as f64)),
        ("total", Arg::Number(packs.len() as f64)),
        ("size", Arg::Text(fmt_bytes(total))),
    ];
    tv("settings.voicePacks.selectedSummary", &vars)
}

// Returns a pack's size and file count, with its tag when it has a language name.
fn pack_details(pack: &ContentPack) -> String {
    let (size, count) = (Arg::Text(fmt_bytes(pack.bytes)), Arg::Number(pack.files));
    match pack.language {
        Some(_) => tv(
            "settings.voicePacks.packDetailsTagged",
            &[("tag", Arg::Text(pack.tag.clone())), ("size", size), ("count", count)],
        ),
        None => tv("settings.voicePacks.packDetails", &[("size", size), ("count", count)]),
    }
}

struct PackList {
    expander: SettingsExpander,
    select_all: ActionButton,
    rows: Vec<(String, CardRow)>,
}

struct VoicePacks {
    slot: NodeId,
    card: CardRow,
    list: Option<PackList>,
}

impl VoicePacks {
    // Shows the loading or Retry card, or the pack list with Select all and one switch per pack.
    fn update(&mut self, cx: &mut Cx<'_>, id: GameId) {
        let state = cx.ui.slot::<Packs>();
        let (loading, failed, busy) = (state.loading, state.failed, state.busy);
        let known = state.support.get(&id).copied().unwrap_or(false);
        let packs = state.packs.clone().filter(|packs| !packs.is_empty() && !loading && !failed);
        let card = |description: &str| CardProps {
            title: t("common.voicePacks"),
            description: Some(t(description)),
            icon: icon(LANGUAGES),
            ..CardProps::default()
        };
        let shown = match (loading, failed) {
            (true, _) => known.then(|| (card("settings.voicePacks.loading"), Vec::new())),
            (false, true) => {
                let retry = ButtonProps {
                    icon: Some(Icon { shape: REFRESH_CW, size: 13.0, spin: false }),
                    ..button(t("common.retry"), false)
                };
                Some((
                    card("settings.voicePacks.loadFailed"),
                    vec![Control::Button { id: "retry", props: retry, tip: None }],
                ))
            }
            _ => None,
        };
        self.card.set(cx, shown);
        let Some(packs) = packs else {
            if let Some(list) = self.list.take() {
                list.expander.remove(cx);
            }
            return;
        };
        let props = ExpanderProps {
            icon: Icon { shape: LANGUAGES, size: 18.0, spin: false },
            title: t("common.voicePacks"),
            summary: Some(pack_summary(&packs)),
            description: Some(t("settings.voicePacks.description")),
            disabled: false,
            open: None,
        };
        let list = match self.list.as_mut() {
            Some(list) => {
                list.expander.set(cx, props);
                list
            }
            None => {
                let expander = SettingsExpander::plant(cx, self.slot, props);
                let select_all = ActionButton::plant(cx, expander.control, ButtonProps::default());
                self.list.insert(PackList { expander, select_all, rows: Vec::new() })
            }
        };
        let all = packs.iter().all(|pack| pack.selected);
        let select = ButtonProps {
            icon: Some(Icon { shape: LIST_CHECKS, size: 13.0, spin: false }),
            ..button(t("settings.voicePacks.selectAll"), busy || all)
        };
        list.select_all.set(cx, select);
        if packs.iter().map(|pack| &pack.tag).ne(list.rows.iter().map(|(tag, _)| tag)) {
            for (_, row) in list.rows.drain(..) {
                row.remove(cx);
            }
            for pack in &packs {
                list.rows.push((pack.tag.clone(), CardRow::plant(cx, list.expander.body)));
            }
        }
        for ((_, row), pack) in list.rows.iter_mut().zip(&packs) {
            let name = pack.language.clone().unwrap_or_else(|| pack.tag.clone());
            let toggle =
                ToggleProps { checked: pack.selected, disabled: busy, aria: Some(name.clone()), compact: false };
            let card = CardProps {
                title: name,
                description: Some(pack_details(pack)),
                icon: icon(VOLUME_2),
                ..CardProps::default()
            };
            row.set(cx, Some((card, vec![Control::Toggle { id: "pack", props: toggle }])));
        }
    }

    // Handles Retry, Select all and pack switches, saving the new choice.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        if self.card.event(cx, event) == Some(Picked::Pressed("retry")) {
            load_packs(cx, id);
            return true;
        }
        let Some(list) = self.list.as_mut() else {
            return false;
        };
        let packs = cx.ui.slot::<Packs>().packs.clone().unwrap_or_default();
        if list.select_all.event(cx, event).is_some() {
            let next = packs.into_iter().map(|pack| ContentPack { selected: true, ..pack }).collect();
            apply_packs(cx, id, next);
            return true;
        }
        let toggled = list.rows.iter_mut().find_map(|(tag, row)| match row.event(cx, event) {
            Some(Picked::Toggled(_, on)) => Some((tag.clone(), on)),
            _ => None,
        });
        if let Some((tag, on)) = toggled {
            let next =
                packs.into_iter().map(|pack| if pack.tag == tag { ContentPack { selected: on, ..pack } } else { pack });
            apply_packs(cx, id, next.collect());
            return true;
        }
        list.expander.event(cx, event).is_some()
    }
}

// ------------ The Maintenance Group ------------

struct Location {
    row: CardRow,
    path: Option<(Hint, NodeId)>,
}

pub struct GameMaintenance {
    pub node: NodeId,
    group: SettingsGroup,
    auto: SettingsExpander,
    auto_toggle: Toggle,
    startup: CardRow,
    schedule: CardRow,
    repair: CardRow,
    location: Location,
    voice: CardRow,
    packs: VoicePacks,
    launch: LaunchOptions,
    asked: Option<(GameId, bool, bool, bool)>,
}

impl GameMaintenance {
    // Tells the page which store changes the maintenance part follows.
    pub fn reads() -> Changed {
        Changed::SESSION
            | Changed::GAMES
            | Changed::QUEUE
            | Changed::MODS
            | Changed::CUSTOMIZATION
            | Changed::LANGUAGE
           
    }

    // Builds the Maintenance group, the voice packs and the launch options below them.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameMaintenance {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, 28.0), ..flow() });
                node
            }
            None => parent,
        };
        let group = SettingsGroup::plant(cx, node, GroupProps::default());
        let body = group.body.node;
        let empty = Icon { shape: REFRESH_CW, size: 18.0, spin: false };
        let props = ExpanderProps {
            icon: empty,
            title: String::new(),
            summary: None,
            description: None,
            disabled: false,
            open: None,
        };
        let auto = SettingsExpander::plant(cx, body, props);
        let auto_toggle = Toggle::plant(cx, auto.control, ToggleProps::default());
        let startup = CardRow::plant(cx, auto.body);
        let schedule = CardRow::plant(cx, auto.body);
        let repair = CardRow::plant(cx, body);
        let location = Location { row: CardRow::plant(cx, body), path: None };
        let voice = CardRow::plant(cx, body);
        let slot = CardRow::plant(cx, body).slot;
        let packs = VoicePacks { slot, card: CardRow::plant(cx, slot), list: None };
        let launch = LaunchOptions::plant(cx, node);
        let mut part = GameMaintenance {
            node,
            group,
            auto,
            auto_toggle,
            startup,
            schedule,
            repair,
            location,
            voice,
            packs,
            launch,
            asked: None,
        };
        part.update(cx, Changed::NONE);
        part
    }

    // Reads again only what changed for the game since the last update, or everything for a new game.
    fn ask(&mut self, cx: &mut Cx<'_>, actions: &GameActions) {
        let id = actions.id;
        let asked = (id, actions.installed, actions.job_active, voices_wanted(actions));
        let Some(was) = self.asked.replace(asked) else {
            return self.ask_all(cx, actions);
        };
        if was.0 != id {
            return self.ask_all(cx, actions);
        }
        if (was.1, was.2) != (asked.1, asked.2) {
            if actions.installed {
                fetch_remembered(cx, &reads::install_path_health(id), |cx, _, _| heard(cx));
            }
            load_quality(cx, id, true);
        }
        if was.1 != asked.1 {
            load_steam(cx, id);
        }
        if was.3 != asked.3 && asked.3 {
            fetch_remembered(cx, &reads::applied_voice_packs(id), |cx, _, _| heard(cx));
        }
    }

    // Reads everything the rows need for the game: config, path health, packs, quality and Steam.
    fn ask_all(&mut self, cx: &mut Cx<'_>, actions: &GameActions) {
        let id = actions.id;
        fetch_remembered(cx, &reads::game_config(id), |cx, _, _| heard(cx));
        if actions.installed {
            fetch_remembered(cx, &reads::install_path_health(id), |cx, _, _| heard(cx));
        }
        if voices_wanted(actions) {
            fetch_remembered(cx, &reads::applied_voice_packs(id), |cx, _, _| heard(cx));
        }
        load_quality(cx, id, true);
        load_steam(cx, id);
        load_mods_force_dx11(cx, id);
        load_packs(cx, id);
    }

    // Reads what the game needs, then refreshes the maintenance rows, voice packs and launch options.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = cx.stores.session.settings_game;
        let actions = GameActions::of(cx, id);
        self.ask(cx, &actions);
        let facts = facts(cx, id);
        self.update_maintenance(cx, &facts);
        self.packs.update(cx, id);
        self.launch.update(cx, &facts);
    }

    // Refreshes the auto update switch and its startup and schedule rows, then the other maintenance rows.
    fn update_maintenance(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let (game, installed) = (actions.game, actions.installed);
        let maintainable = installed && actions.managed;
        let ready = facts.prefs.is_some();
        let prefs = facts.prefs.clone().unwrap_or(GameUpdatePrefs {
            auto_update: false,
            auto_update_on_startup: false,
            auto_update_schedule: UpdateSchedule::Off,
        });
        self.group.set(cx, GroupProps { label: Some(t("maintenance.groups.maintenance")), ..GroupProps::default() });
        let props = ExpanderProps {
            icon: Icon { shape: REFRESH_CW, size: 18.0, spin: false },
            title: tv("maintenance.autoUpdate.title", &named(game.name)),
            summary: Some(auto_update_summary(installed, actions.managed, facts.prefs.as_ref())),
            description: Some(t("maintenance.autoUpdate.description")),
            disabled: !maintainable,
            open: None,
        };
        self.auto.set(cx, props);
        let auto = ToggleProps {
            checked: prefs.auto_update && maintainable,
            disabled: !maintainable || !ready,
            aria: Some(t("maintenance.autoUpdate.ariaLabel")),
            compact: false,
        };
        self.auto_toggle.set(cx, auto);
        let off = !prefs.auto_update || !ready;
        let startup = ToggleProps {
            checked: prefs.auto_update_on_startup,
            disabled: off,
            aria: Some(t("maintenance.checkOnStartup.title")),
            compact: false,
        };
        let card = |title: &str, description: &str, shape| CardProps {
            title: t(title),
            description: Some(t(description)),
            icon: icon(shape),
            disabled: off,
            ..CardProps::default()
        };
        let startup_card = card("maintenance.checkOnStartup.title", "maintenance.checkOnStartup.description", POWER);
        self.startup.set(cx, Some((startup_card, vec![Control::Toggle { id: "startup", props: startup }])));
        let options = SCHEDULES.iter().map(|(value, key, _)| (value.as_str().to_string(), t(key))).collect();
        let segments = SegmentProps {
            options,
            value: prefs.auto_update_schedule.as_str().to_string(),
            aria: Some(t("maintenance.scheduledCheck.title")),
            ..SegmentProps::default()
        };
        let schedule_card =
            card("maintenance.scheduledCheck.title", "maintenance.scheduledCheck.description", CALENDAR_CLOCK);
        self.schedule.set(cx, Some((schedule_card, vec![Control::Segments { id: "schedule", props: segments }])));
        self.update_repair(cx, facts, maintainable);
        self.update_location(cx, facts);
        self.update_voice(cx, facts);
    }

    // Refreshes the repair row, with its buttons off while a job runs or the game is not managed.
    fn update_repair(&mut self, cx: &mut Cx<'_>, facts: &Facts, maintainable: bool) {
        let job = facts.actions.job_active;
        let off = !maintainable || job;
        let description = if maintainable && job { job_active_blocker() } else { t("maintenance.repair.description") };
        let controls = repair_controls(facts.actions.id, off);
        let card = CardProps {
            title: t("maintenance.repair.title"),
            description: Some(description),
            icon: icon(WRENCH),
            disabled: !maintainable,
            ..CardProps::default()
        };
        self.repair.set(cx, Some((card, controls)));
    }

    // Refreshes the location row with any blocker or path problem and the install path under it.
    fn update_location(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let blocker = move_blocker(facts);
        let problem = path_problem(facts.health.as_ref());
        let fallback = if actions.installed && actions.steam_copy {
            t("maintenance.location.steamCopy")
        } else {
            t("maintenance.location.description")
        };
        let description = blocker.clone().or(problem.clone()).unwrap_or(fallback);
        let missing = facts.health.as_ref().is_some_and(|health| health.missing);
        let off = !actions.installed || actions.steam_copy || blocker.is_some() || missing;
        let controls = vec![
            Control::Button { id: "move", props: button(t("maintenance.location.move"), off), tip: None },
            Control::Button {
                id: "locate",
                props: button(t("maintenance.location.locate"), actions.job_active),
                tip: None,
            },
        ];
        let card = CardProps {
            title: t("maintenance.location.title"),
            description: Some(description),
            icon: icon(FOLDER_INPUT),
            danger: problem.is_some() && blocker.is_none(),
            ..CardProps::default()
        };
        self.location.row.set(cx, Some((card, controls)));
        let path = facts.health.as_ref().map(|health| health.path.clone());
        let path = path.filter(|path| actions.installed && !path.is_empty());
        let detail = self.location.row.card.as_ref().map(|card| card.detail);
        let (Some(path), Some(detail)) = (path, detail) else {
            if let Some((hint, _)) = self.location.path.take() {
                hint.remove(cx);
            }
            return;
        };
        let room = PATH_MEASURE * measure_of(cx);
        let tip = HintProps { tip: Some(path.clone()), placement: Placement::Bottom, wrap: None };
        let text = match self.location.path.as_mut() {
            Some((hint, text)) => {
                hint.set(cx, tip);
                *text
            }
            None => {
                let hint = Hint::plant(cx, detail, tip);
                let Some(scene) = cx.scene() else {
                    return;
                };
                let text = scene.add(hint.node, plain_text());
                scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
                let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(hint.node, Style { margin, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
                self.location.path = Some((hint, text));
                text
            }
        };
        if let Some(scene) = cx.scene() {
            let mut look = label(&path, theme::tailwind_mono(11.5, 400), white(0.55));
            look.trim = Trim::Ellipsis;
            scene.set_content(text, Content::Text(look));
            let (max, min) = ((Dim::Px(room), Dim::Auto), (Dim::Px(0.0), Dim::Auto));
            scene.set_style(text, Style { max, min, ..flow() });
        }
    }

    // Refreshes the voice language row, offering Apply now when the installed voice differs.
    fn update_voice(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let id = actions.id;
        let shown = actions.game.voice_pack_choice.then(|| {
            let voice = cx.stores.customization.voice_pack.get(&id).copied().unwrap_or(DEFAULT_VOICE_PACK);
            let pending = facts
                .voices
                .as_ref()
                .is_some_and(|voices| !voices.is_empty() && !voices.iter().any(|v| v == voice.as_str()));
            let mut controls = Vec::new();
            if pending {
                let busy = actions.job_active || actions.running;
                controls.push(Control::Button {
                    id: "voiceApply",
                    props: button(t("maintenance.voiceLanguage.applyNow"), busy),
                    tip: None,
                });
            }
            let options =
                VOICE_PACK_OPTIONS.iter().map(|option| (option.value.as_str().to_string(), option.label())).collect();
            let segments = SegmentProps {
                options,
                value: voice.as_str().to_string(),
                aria: Some(t("maintenance.voiceLanguage.title")),
                ..SegmentProps::default()
            };
            controls.push(Control::Segments { id: "voice", props: segments });
            let key =
                if pending { "maintenance.voiceLanguage.pending" } else { "maintenance.voiceLanguage.description" };
            let card = CardProps {
                title: t("maintenance.voiceLanguage.title"),
                description: Some(t(key)),
                icon: icon(LANGUAGES),
                disabled: !actions.installed,
                ..CardProps::default()
            };
            (card, controls)
        });
        self.voice.set(cx, shown);
    }

    // Carries out a used maintenance control, then passes the event to the voice packs and launch options.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let id = cx.stores.session.settings_game;
        if let Some(on) = self.auto_toggle.event(cx, event) {
            self.update_pref(cx, id, "autoUpdate", json!(on), |prefs| prefs.auto_update = on);
            return true;
        }
        if let Some(Picked::Toggled(_, on)) = self.startup.event(cx, event) {
            self.update_pref(cx, id, "autoUpdateOnStartup", json!(on), |prefs| prefs.auto_update_on_startup = on);
            return true;
        }
        if let Some(Picked::Segment(_, value)) = self.schedule.event(cx, event) {
            if let Ok(schedule) = value.parse::<UpdateSchedule>() {
                let wire = json!(schedule.as_str());
                self.update_pref(cx, id, "autoUpdateSchedule", wire, |prefs| prefs.auto_update_schedule = schedule);
            }
            return true;
        }
        if self.auto.event(cx, event).is_some() {
            return true;
        }
        let actions = GameActions::of(cx, id);
        let picked = [&mut self.repair, &mut self.location.row, &mut self.voice]
            .into_iter()
            .find_map(|row| row.event(cx, event));
        if let Some(picked) = picked {
            match picked {
                Picked::Pressed("quick") => actions.quick_repair(cx),
                Picked::Pressed("full") => actions.confirm_full_repair(cx),
                Picked::Pressed("cleanup") => clean_game_files(cx, id),
                Picked::Pressed("move") => actions.confirm_move(cx),
                Picked::Pressed("locate") => actions.locate(cx),
                Picked::Pressed("voiceApply") => apply_voice(cx, id),
                Picked::Segment("voice", value) => {
                    if let Ok(language) = value.parse() {
                        set_voice_pack(cx, id, language);
                    }
                }
                _ => return false,
            }
            return true;
        }
        if let Some((hint, _)) = self.location.path.as_mut() {
            hint.event(cx, event);
        }
        if self.packs.event(cx, event, id) {
            return true;
        }
        let facts = facts(cx, id);
        self.launch.event(cx, event, &facts)
    }

    // Saves one auto update setting for the game and writes it into the remembered config.
    fn update_pref(
        &mut self,
        cx: &mut Cx<'_>,
        id: GameId,
        key: &str,
        value: Value,
        change: impl FnOnce(&mut GameUpdatePrefs),
    ) {
        if config_of(cx, id).is_none() {
            return;
        }
        remember_config(cx, id, |config| change(&mut config.prefs));
        set_config_value(cx, &format!("games.{}.{key}", id.as_str()), value, |_, _, _| {});
    }

    // Removes every row, hint, expander and the launch options with the part itself.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for row in [self.startup, self.schedule, self.repair, self.location.row, self.voice, self.packs.card] {
            row.remove(cx);
        }
        if let Some((hint, _)) = self.location.path {
            hint.remove(cx);
        }
        self.auto.remove(cx);
        if let Some(list) = self.packs.list {
            for (_, row) in list.rows {
                row.remove(cx);
            }
            list.expander.remove(cx);
        }
        self.launch.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Queues a download of the chosen voice pack and tells the user it is being applied.
fn apply_voice(cx: &mut Cx<'_>, id: GameId) {
    let voice = cx.stores.customization.voice_pack.get(&id).copied().unwrap_or(DEFAULT_VOICE_PACK);
    let language = VOICE_PACK_OPTIONS
        .iter()
        .find(|option| option.value == voice)
        .map_or_else(|| voice.as_str().to_string(), |o| o.label());
    let queued = Box::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        let title = tv("maintenance.voicePack.applyingTitle", &[("language", Arg::Text(language))]);
        notify(cx.stores, Notice::new(NotifType::Progress, title, t("maintenance.voicePack.applyingText")));
    });
    download_enqueue(cx, id, Some(queued));
}

// ------------ Tests ------------
// The auto-update summary, the config written back into the remembered answer, what blocks a move, which tags a pack
// change saves, and the repair row's buttons.

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs(auto: bool, startup: bool, schedule: UpdateSchedule) -> GameUpdatePrefs {
        GameUpdatePrefs { auto_update: auto, auto_update_on_startup: startup, auto_update_schedule: schedule }
    }

    #[test]
    fn the_summary_says_what_auto_update_does() {
        assert_eq!(auto_update_summary(false, true, None), t("maintenance.autoUpdateSummary.installFirst"));
        assert_eq!(auto_update_summary(true, false, None), t("maintenance.autoUpdateSummary.ownLauncher"));
        assert_eq!(auto_update_summary(true, true, None), "\u{a0}");
        let off = prefs(false, true, UpdateSchedule::Daily);
        assert_eq!(auto_update_summary(true, true, Some(&off)), t("maintenance.autoUpdateSummary.off"));
        let both = prefs(true, true, UpdateSchedule::Weekly);
        let said = auto_update_summary(true, true, Some(&both));
        assert_eq!(
            said,
            format!(
                "{} · {}",
                t("maintenance.autoUpdateSummary.checksOnStartup"),
                t("maintenance.autoUpdateSummary.weeklyCheck")
            )
        );
        let bare = prefs(true, false, UpdateSchedule::Off);
        assert_eq!(auto_update_summary(true, true, Some(&bare)), t("maintenance.autoUpdateSummary.on"));
    }

    #[test]
    fn a_changed_config_reads_back_the_same() {
        let config = GameConfig {
            prefs: prefs(true, false, UpdateSchedule::Weekly),
            launch_args: "-dx11".into(),
            custom_launcher: "C:/Tools/start.exe".into(),
            launch_via_steam: false,
        };
        let raw = config_value(GameId::Wuwa, &config);
        let values = raw["values"].as_object().cloned().unwrap_or_default();
        assert_eq!(game_config(GameId::Wuwa, &values), config);
    }

    #[test]
    fn a_pack_change_saves_every_tag_as_none_and_otherwise_the_chosen_ones() {
        let pack = |tag: &str, selected: bool| ContentPack { tag: tag.into(), selected, ..ContentPack::default() };
        assert_eq!(chosen_tags(&[pack("en", true), pack("ja", true)]), None);
        assert_eq!(chosen_tags(&[pack("en", true), pack("ja", false)]), Some(vec!["en".to_string()]));
        assert_eq!(pack_summary(&[pack("en", false)]), t("settings.voicePacks.noneSelected"));
        assert_eq!(pack_value(&pack("ko", true))["selected"], json!(true));
        assert!(path_problem(Some(&InstallPathHealth {
            missing: true,
            message: "Gone".into(),
            ..InstallPathHealth::default()
        }))
        .is_some());
        assert!(path_problem(Some(&InstallPathHealth::default())).is_none());
    }

    #[test]
    fn the_repair_row_offers_quick_full_and_clean_up_all_off_together() {
        let ids = |controls: &[Control]| -> Vec<(&'static str, bool)> {
            controls
                .iter()
                .filter_map(|control| match control {
                    Control::Button { id, props, .. } => Some((*id, props.disabled)),
                    _ => None,
                })
                .collect()
        };
        let quick = GameId::Wuwa;
        assert!(supports_quick_repair(quick));
        assert_eq!(ids(&repair_controls(quick, false)), [("quick", false), ("full", false), ("cleanup", false)]);
        assert_eq!(ids(&repair_controls(quick, true)), [("quick", true), ("full", true), ("cleanup", true)]);
        let tip = match repair_controls(quick, false).pop() {
            Some(Control::Button { tip, props, .. }) => (tip, props.label),
            _ => (None, String::new()),
        };
        let said = "Removes files left behind by older versions of the game.".to_string();
        assert_eq!(tip, (Some(said), t("maintenance.repair.cleanUp")));
    }
}
