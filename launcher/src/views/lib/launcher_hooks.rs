// ------------ Launcher Hooks ------------
// The latest-wins loader a screen keeps for a value it reads, and the remembered reads pages open with: each read's
// last answer kept under a key, so a page opens at its final size and quietly takes the fresh answer.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use peebify_ui::thread::Ui;

use super::ipc::game_config_keys;
use super::ipc_mods::loader_settings_args;
use super::rpc::{self, Reply};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::GameId;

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
    rpc::read(cx, read.channel, read.args.clone(), move |cx, screens, reply| {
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

// ------------ Tests ------------
// The loader keeps only the newest answer, and a remembered read keeps its last good answer through a failed one and
// through an older fetch that answers late.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc::{game_config, GameConfig};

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
}
