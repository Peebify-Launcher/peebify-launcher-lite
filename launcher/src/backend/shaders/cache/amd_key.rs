// ------------ Which Key A Game Uses On AMD ------------
// AMD keys a D3D12 app by FNV-1a-32 of its launched exe name (or a profile or AGS app name); DxcCache listed around a
// launch proves which candidate key grew, and the warm is staged under the proven name, else the launched one.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use peebify_helpers::common::process::list_processes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::library::game_profiles::{self, Engine};
use crate::backend::system::host;
use super::super::ShaderService;
use super::super::api::api_for;
use super::super::gpu::Caps;
use super::super::recorder::RECORD_SETTLE;
use super::super::status::{game_dir, load_state, update_state, GameState};
use super::super::warm;
use super::{folder, list, locked, Folder, Listing};

const FNV_BASIS: u32 = 0x811C_9DC5;
const FNV_PRIME: u32 = 0x0100_0193;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(in crate::backend::shaders) struct GameKey {
    pub(in crate::backend::shaders) key: String,
    pub(in crate::backend::shaders) name: String,
    pub(in crate::backend::shaders) ags: bool,
    #[serde(default)]
    pub(in crate::backend::shaders) reachable: bool,
}

// Returns the AMD DxcCache key for an exe or app name, its FNV-1a-32 hash.
pub(in crate::backend::shaders) fn name_key(name: &str) -> String {
    let bytes = name.encode_utf16().flat_map(u16::to_le_bytes);
    let hash = bytes.fold(FNV_BASIS, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(FNV_PRIME));
    format!("dxc:{hash:08x}")
}

// Tells whether the driver's cache keys depend on the exe name's case.
pub(super) fn keys_by_case(caps: Caps) -> bool {
    caps.key_case_sensitive && caps.cache_files_named
}

// Returns an Unreal game's project name, the folder above its Binaries folder.
pub(super) fn project_name(exe: &Path) -> Option<String> {
    let binaries = |dir: &&Path| dir.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Binaries"));
    let binaries = exe.parent()?.ancestors().find(binaries)?;
    binaries.parent()?.file_name().map(|name| name.to_string_lossy().into_owned())
}

// Builds the distinct candidate keys for a game's exe names and its AGS app name.
pub(super) fn candidates(names: &[&str], ags: Option<&str>) -> Vec<GameKey> {
    let mut found: Vec<GameKey> = Vec::new();
    let named = names.iter().map(|name| (*name, false)).chain(ags.map(|app| (app, true)));
    for (name, ags) in named.filter(|(name, _)| !name.is_empty()) {
        let key = name_key(name);
        if !found.iter().any(|known| known.key == key) {
            found.push(GameKey { key, name: name.to_string(), ags, reachable: false });
        }
    }
    found
}

// Returns the candidate key whose files a launch made or grew the most, or nothing if none moved.
pub(super) fn evidence(before: &Listing, after: &Listing, candidates: &[GameKey]) -> Option<GameKey> {
    let mut best: Option<((bool, u64), &GameKey)> = None;
    for candidate in candidates {
        let (mut made, mut grown) = (false, 0);
        for (name, file) in after.files.iter().filter(|(name, _)| after.key(name).as_deref() == Some(&candidate.key)) {
            match before.files.get(name) {
                None => made = true,
                Some(was) => grown += file.len.saturating_sub(was.len),
            }
        }
        let score = (made, grown);
        if (made || grown > 0) && best.is_none_or(|(top, _)| score > top) {
            best = Some((score, candidate));
        }
    }
    best.map(|(_, candidate)| candidate.clone())
}

// Returns a proven exe-name key's name when it matches the exe on disk, ignoring case.
fn proven_name<'a>(key: Option<&'a GameKey>, on_disk: &str) -> Option<&'a str> {
    let proven = key.filter(|key| !key.ags).map(|key| key.name.as_str());
    proven.filter(|name| name.eq_ignore_ascii_case(on_disk))
}

// Returns the name to stage a warm under, the proven one first, then the launched, then the exe's.
pub(super) fn staging_name(state: &GameState, passed: Option<&str>, on_disk: &str) -> String {
    let same = |name: &&str| name.eq_ignore_ascii_case(on_disk);
    let launched = Some(state.launched_name.as_str()).filter(same);
    let proven = proven_name(state.game_key.as_ref(), on_disk);
    proven.or(launched).or(passed.filter(same)).unwrap_or(on_disk).to_string()
}

// Tells whether a compile run under this exe and AGS app name fills the given key.
pub(in crate::backend::shaders) fn fills(key: &GameKey, exe_name: &str, ags: &str) -> bool {
    match key.ags {
        true => ags == key.name,
        false => ags.is_empty() && exe_name == key.name,
    }
}

// Tells whether a compile can run under the name that fills the given key.
pub(super) fn reaches(key: &GameKey, on_disk: &str, ags: Option<&str>) -> bool {
    match key.ags {
        true => ags == Some(key.name.as_str()),
        false => proven_name(Some(key), on_disk).is_some(),
    }
}

// Returns the running game's exe name as written, preferring the process with the given id.
pub(super) fn launched_name(processes: &[(String, u32, u32)], pid: Option<u32>, client: &str) -> Option<String> {
    let named = |(name, ..): &&(String, u32, u32)| name.eq_ignore_ascii_case(client);
    let by_pid = processes.iter().filter(named).find(|(_, id, _)| Some(*id) == pid);
    by_pid.or_else(|| processes.iter().find(named)).map(|(name, ..)| name.clone())
}

// Returns the exe file name a game's profile launches.
fn launched_file(root: &Path, profile: &Value) -> Option<String> {
    let (exe, _) = game_profiles::resolve_launch(root, profile);
    exe.file_name().map(|name| name.to_string_lossy().into_owned())
}

// Returns the exe name a compile is staged under, matching case where the driver's keys need it.
pub(in crate::backend::shaders) fn warm_name(
    caps: Caps,
    state: &GameState,
    root: &Path,
    game_id: &str,
    on_disk: &str,
) -> String {
    match keys_by_case(caps) {
        true => staging_name(state, launched_file(root, game_profiles::profile(game_id)).as_deref(), on_disk),
        false => on_disk.to_string(),
    }
}

static PROFILE_KEYS: Mutex<Option<BTreeSet<String>>> = Mutex::new(None);

// Logs once per game when an AMD launch filled a key no exe or AGS name explains.
pub(in crate::backend::shaders) fn note_profile_key(
    game_id: &str,
    folder: Option<Folder>,
    names: [&str; 2],
    learned: &BTreeSet<String>,
) {
    let own: Vec<String> = names.iter().filter(|name| !name.is_empty()).map(|name| name_key(name)).collect();
    let other = learned.iter().find(|key| !own.contains(key));
    let expected = own.iter().any(|key| learned.contains(key));
    let Some(other) = other.filter(|_| folder == Some(Folder::AmdD3d12) && !expected) else {
        return;
    };
    if locked(&PROFILE_KEYS).get_or_insert_default().insert(game_id.to_string()) {
        let exe_name = names[0];
        log::info!(
            "shaders: {game_id}: the AMD driver filled key {other}, not the hash of {exe_name} or its AGS app, so a \
             driver app profile names it and the exe name's case doesn't matter"
        );
    }
}

impl ShaderService {
    // Saves the exe name a launched game runs as, in the background, where cache keys depend on case.
    pub(in crate::backend::shaders) fn note_launched(&self, game_id: &str, pid: Option<u32>) {
        if game_profiles::shader_profile(game_profiles::profile(game_id)).is_none() {
            return;
        }
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn_blocking(move || {
            if !super::super::service(&app).gpu().is_some_and(|gpu| keys_by_case(gpu.caps())) {
                return;
            }
            let client = game_profiles::client_process_name(game_profiles::profile(&id));
            let Some(name) = launched_name(&list_processes(), pid, client) else {
                return;
            };
            let _ = update_state(&game_dir(&app, &id), |state| {
                if state.launched_name != name {
                    log::info!("shaders: {id} runs as {name}, so its compiles are staged under that name");
                    state.launched_name = name;
                }
            });
        });
    }

    // Returns the AMD DxcCache folder for a game when key learning applies to it, else nothing.
    fn key_folder(&self, game_id: &str) -> Option<Folder> {
        let gpu = self.gpu().filter(|gpu| keys_by_case(gpu.caps()))?;
        let state = load_state(&game_dir(&self.app, game_id));
        let api = api_for(&self.app, game_id, game_profiles::profile(game_id), &state);
        folder(gpu.vendor, &api).filter(|folder| *folder == Folder::AmdD3d12)
    }

    // Lists a game's AMD cache folder before launch so its key can be learned after the session.
    pub(in crate::backend::shaders) async fn list_before_launch(self: &Arc<Self>, game_id: &str) {
        let id = game_id.to_string();
        let listed = self
            .blocking(move |service| {
                let saving = service.inner.lock().exiting.contains_key(&id);
                service.key_folder(&id).filter(|_| !saving).and_then(|folder| list(&folder.path()?, folder))
            })
            .await
            .flatten();
        let mut inner = self.inner.lock();
        match listed {
            Some(listing) => inner.launch_listing.insert(game_id.to_string(), Arc::new(listing)),
            None => inner.launch_listing.remove(game_id),
        };
    }

    // Learns which AMD key a game used, a short while after its session ended.
    pub(in crate::backend::shaders) fn learn_game_key(&self, game_id: &str) {
        let Some(before) = self.inner.lock().launch_listing.remove(game_id) else {
            return;
        };
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn(async move {
            tokio::time::sleep(RECORD_SETTLE).await;
            let service = super::super::service(&app);
            let Ok((root, exe, on_disk)) = service.locate(&id).await else {
                return;
            };
            service.blocking(move |service| service.settle_game_key(&id, &before, &root, &exe, &on_disk)).await;
        });
    }

    // Compares the cache before and after a session and saves the key the game proved it uses.
    fn settle_game_key(&self, game_id: &str, before: &Listing, root: &Path, exe: &Path, on_disk: &str) {
        let Some(after) = before.folder.and_then(|folder| list(&folder.path()?, folder)) else {
            return;
        };
        let profile = game_profiles::profile(game_id);
        let unreal = game_profiles::shader_profile(profile).is_some_and(|shaders| shaders.engine == Engine::Unreal);
        let project = unreal.then(|| project_name(exe)).flatten();
        let passed = launched_file(root, profile).unwrap_or_default();
        let dir = game_dir(&self.app, game_id);
        let state = load_state(&dir);
        let client = game_profiles::client_process_name(profile);
        let names = [state.launched_name.as_str(), on_disk, client, passed.as_str()];
        let Some(mut found) = evidence(before, &after, &candidates(&names, project.as_deref())) else {
            log::debug!("shaders: {game_id}'s session added nothing to a key Peebify knows, so its key stays");
            return;
        };
        let api = api_for(&self.app, game_id, profile, &state);
        let shipped = warm::shipped_ags;
        let ags = self.gpu().and_then(|gpu| warm::ags_for(gpu.caps(), &api, Some(&found), exe, unreal, shipped));
        found.reachable = reaches(&found, on_disk, ags.as_ref().map(|ags| ags.app.as_str()));
        if state.game_key.as_ref() == Some(&found) {
            return;
        }
        if state.game_key.as_ref().is_none_or(|was| was.key != found.key) {
            let from = if found.ags { "its AGS app name" } else { "its exe name" };
            log::info!("shaders: {game_id} keeps its AMD shader cache under {} ({from} {})", found.key, found.name);
        }
        if !found.reachable {
            log::info!("shaders: {game_id}: a compile can't run under {}, so it fills another key", found.name);
        }
        let _ = update_state(&dir, |state| state.game_key = Some(found));
    }
}
