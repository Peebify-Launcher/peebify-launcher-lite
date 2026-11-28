// ------------ Shader Graphics API ------------
// Which graphics API a game's shaders are planned for, and the other DirectX ones it can run. It goes by Peebify's
// launch choice, the game's own last run and its build, as each launch, session and scan notes them.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::library::game_manager::split_launch_args;
use crate::backend::library::game_profiles::{self, Engine};
use crate::backend::mods;
use crate::backend::system::host::{self, App};
use super::ShaderService;
use super::status::{game_dir, load_state, update_state, GameState};
use super::unity;

// ------------ What The Game Was Seen Running ------------
// The last Peebify launch's choice and arguments, the API the game's last run logged (with the log's size, write time
// and launch), and the renderers the build lists in the order the player tries them.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Launch {
    pub(super) choice: Option<String>,
    pub(super) args: Vec<String>,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct LastRun {
    pub(super) api: String,
    pub(super) log: String,
    pub(super) launch: Option<Launch>,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ApiSeen {
    pub(super) launched: Option<Launch>,
    pub(super) last_run: Option<LastRun>,
    pub(super) build: Vec<String>,
}

// ------------ Choosing The API ------------
// Mods forcing DirectX 11 win, then the last API flag in the player's arguments, then a choice that passes arguments.
// Otherwise the last run launched the same way, the profile's API, the choice, the build's renderer, then DirectX 11.

// Tells whether an API name is DirectX 11 or 12.
pub(super) fn is_directx(api: &str) -> bool {
    matches!(api, "dx11" | "dx12")
}

// Returns the API choice and arguments a launch would use right now, mods and player flags first.
fn launch_now(app: &App, game_id: &str, profile: &Value) -> Launch {
    let forced = game_profiles::mod_force_dx11_args(profile);
    if !forced.is_empty() && mods::active_for(app, game_id, profile) {
        return Launch { choice: Some("dx11".into()), args: forced };
    }
    let custom = app.backend().config.get(&format!("games.{game_id}.launchArgs"));
    if let Some((api, flag)) = custom.as_str().and_then(|custom| forced_api(&split_launch_args(custom))) {
        return Launch { choice: Some(api.into()), args: vec![flag] };
    }
    let choice = app.backend().game.graphics_api(game_id, profile);
    let args = choice.as_deref().and_then(|choice| profile.get("graphicsApiArgs")?.get(choice)?.as_array());
    let args = args.map(|args| args.iter().filter_map(Value::as_str).map(str::to_string).collect());
    Launch { choice, args: args.unwrap_or_default() }
}

// Finds the last API flag in launch arguments and returns its API with the flag.
fn forced_api(args: &[String]) -> Option<(&'static str, String)> {
    args.iter().rev().find_map(|arg| {
        let api = match arg.to_ascii_lowercase().as_str() {
            "-force-d3d11" | "-dx11" | "-d3d11" => "dx11",
            "-force-d3d12" | "-dx12" | "-d3d12" => "dx12",
            "-force-vulkan" | "-vulkan" => "vulkan",
            _ => return None,
        };
        Some((api, arg.clone()))
    })
}

// Picks the API to plan shaders for from the launch, what was seen and the profile's API.
pub(super) fn planned_api(now: &Launch, seen: &ApiSeen, named: Option<&str>) -> String {
    if let Some(choice) = now.choice.as_deref().filter(|_| !now.args.is_empty()) {
        return choice.to_string();
    }
    let same_launch = |run: &&LastRun| run.launch.as_ref().map_or(now.choice.is_none(), |launch| launch == now);
    let ran = seen.last_run.as_ref().filter(same_launch).map(|run| run.api.as_str());
    let built = seen.build.iter().map(String::as_str).find(|api| matches!(*api, "dx11" | "dx12" | "vulkan"));
    ran.or(named).or(now.choice.as_deref()).or(built).unwrap_or("dx11").to_string()
}

// Returns the API to plan the game's shaders for, given its saved state.
pub(super) fn api_for(app: &App, game_id: &str, profile: &Value, state: &GameState) -> String {
    let named = game_profiles::shader_profile(profile).and_then(|shaders| shaders.api);
    planned_api(&launch_now(app, game_id, profile), &state.api_seen, named)
}

// Returns the API to plan the game's shaders for, loading its saved state.
pub(super) fn profile_api(app: &App, game_id: &str, profile: &Value) -> String {
    api_for(app, game_id, profile, &load_state(&game_dir(app, game_id)))
}

// Lists the current API first, then each other DirectX API the game can run.
pub(super) fn profile_apis(profile: &Value, current: &str) -> Vec<String> {
    let chosen = profile.get("graphicsApiArgs").and_then(Value::as_object).into_iter().flat_map(|by| by.keys().cloned());
    let forced = (!game_profiles::mod_force_dx11_args(profile).is_empty()).then(|| "dx11".to_string());
    let named = game_profiles::shader_profile(profile).and_then(|shaders| shaders.api).map(str::to_string);
    let mut apis = vec![current.to_string()];
    for api in chosen.chain(forced).chain(named) {
        if is_directx(&api) && !apis.contains(&api) {
            apis.push(api);
        }
    }
    apis
}

// ------------ Noting Runs ------------
// A launch notes its choice and arguments. After a session and before a Unity scan, a changed log is kept with its
// launch and the build's renderers are read again; a last run on another API than planned is logged.
impl ShaderService {
    // Saves the API choice and arguments of the launch being made.
    pub(super) fn note_launch(&self, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        let launch = launch_now(&self.app, game_id, profile);
        let _ = update_state(&game_dir(&self.app, game_id), |state| state.api_seen.launched = Some(launch));
    }

    // Reads a Unity game's last run log and build renderers into its state, logging a run on another API.
    pub(super) async fn note_last_run(&self, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        let read_files = game_profiles::shader_profile(profile).filter(|shaders| shaders.engine == Engine::Unity);
        let Some(shaders) = read_files else {
            return;
        };
        let Ok((_, exe, _)) = self.locate(game_id).await else {
            return;
        };
        let log = shaders.log.map(str::to_string);
        let read = host::spawn_blocking(move || {
            let data_dir = unity::data_dir(&exe)?;
            Some((unity::last_run(&data_dir, log.as_deref()), unity::build_apis(&data_dir)))
        });
        let Ok(Some((ran, build))) = read.await else {
            return;
        };
        let build: Vec<String> = build.into_iter().map(str::to_string).collect();
        let mut noted = false;
        let saved = update_state(&game_dir(&self.app, game_id), |state| {
            let fresh = ran.filter(|(_, log)| state.api_seen.last_run.as_ref().is_none_or(|run| run.log != *log));
            noted = fresh.is_some();
            state.api_seen.build = build;
            if let Some((api, log)) = fresh {
                let launch = state.api_seen.launched.clone();
                state.api_seen.last_run = Some(LastRun { api: api.to_string(), log, launch });
            }
        });
        let Ok(state) = saved else {
            return;
        };
        let planned = api_for(&self.app, game_id, profile, &state);
        if let Some(run) = state.api_seen.last_run.as_ref().filter(|run| noted && run.api != planned) {
            log::info!("shaders: {game_id}'s last run used {}, but its shaders are planned for {planned}", run.api);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn launch(choice: Option<&str>, args: &[&str]) -> Launch {
        Launch { choice: choice.map(str::to_string), args: args.iter().map(|arg| arg.to_string()).collect() }
    }

    #[test]
    fn an_api_flag_in_the_players_own_arguments_decides_and_the_last_one_wins() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(forced_api(&args(&["-popupwindow", "-force-d3d12"])), Some(("dx12", "-force-d3d12".into())));
        assert_eq!(forced_api(&args(&["-DX11"])), Some(("dx11", "-DX11".into())), "any case, Unreal's spelling too");
        assert_eq!(forced_api(&args(&["-force-vulkan", "-force-d3d11"])), Some(("dx11", "-force-d3d11".into())));
        assert_eq!(forced_api(&args(&["-screen-fullscreen", "0"])), None);
        let forced = launch(Some("dx11"), &["-force-d3d11"]);
        assert_eq!(planned_api(&forced, &seen(Some(("dx12", forced.clone())), &[]), Some("dx12")), "dx11");
    }

    fn seen(run: Option<(&str, Launch)>, build: &[&str]) -> ApiSeen {
        let last_run = run.map(|(api, launch)| LastRun { api: api.into(), log: "1:1".into(), launch: Some(launch) });
        ApiSeen { launched: None, last_run, build: build.iter().map(|api| api.to_string()).collect() }
    }

    #[test]
    fn the_planned_api_follows_mods_then_arguments_then_the_last_run_launched_the_same_way() {
        let forced = launch(Some("dx11"), &["-force-d3d11"]);
        let dx12 = launch(Some("dx12"), &["-use-d3d12"]);
        let plain = launch(Some("dx11"), &[]);
        let none = launch(None, &[]);
        let ran12 = |launch: &Launch| seen(Some(("dx12", launch.clone())), &[]);
        assert_eq!(planned_api(&forced, &ran12(&forced), Some("vulkan")), "dx11", "mods force DirectX 11");
        assert_eq!(planned_api(&dx12, &seen(Some(("dx11", dx12.clone())), &[]), None), "dx12", "an argument decides");
        assert_eq!(planned_api(&plain, &ran12(&plain), None), "dx12", "no argument: the game's own setting ran");
        assert_eq!(planned_api(&plain, &ran12(&dx12), None), "dx11", "a run launched another way says nothing");
        assert_eq!(planned_api(&plain, &ran12(&forced), None), "dx11", "nor does one with mods on");
        assert_eq!(planned_api(&plain, &seen(None, &["dx12"]), None), "dx11", "the choice before the build");
        let dna = launch(Some("dx12"), &[]);
        assert_eq!(planned_api(&dna, &ApiSeen::default(), None), "dx12", "a choice that passes nothing still counts");
        assert_eq!(planned_api(&none, &ran12(&none), Some("dx11")), "dx12", "a game without a choice");
        let elsewhere = LastRun { api: "dx12".into(), ..LastRun::default() };
        let unlaunched = ApiSeen { last_run: Some(elsewhere), ..ApiSeen::default() };
        assert_eq!(planned_api(&none, &unlaunched, Some("dx11")), "dx12", "launched elsewhere, with nothing to differ");
        assert_eq!(planned_api(&plain, &unlaunched, None), "dx11", "a choice needs the run to have come from it");
        assert_eq!(planned_api(&none, &seen(None, &["gl", "vulkan"]), Some("vulkan")), "vulkan", "the profile's own");
        assert_eq!(planned_api(&none, &seen(None, &["gl", "dx12", "dx11"]), None), "dx12", "the build's first");
        assert_eq!(planned_api(&none, &seen(None, &["gl"]), None), "dx11");
    }

    #[test]
    fn a_game_lists_its_current_api_first_then_each_other_directx_one_it_can_run() {
        let chosen = json!({ "graphicsApiArgs": { "dx11": [], "dx12": ["-dx12"] }, "shaders": { "engine": "unity" } });
        assert_eq!(profile_apis(&chosen, "dx12"), vec!["dx12", "dx11"]);
        let modded = json!({ "mods": { "forceDx11Args": ["-force-d3d11"] }, "shaders": { "engine": "unity", "api": "vulkan" } });
        assert_eq!(profile_apis(&modded, "vulkan"), vec!["vulkan", "dx11"]);
        assert_eq!(profile_apis(&modded, "dx11"), vec!["dx11"]);
        assert_eq!(profile_apis(&json!({ "shaders": { "engine": "unity", "api": "dx11" } }), "dx11"), vec!["dx11"]);
    }

    #[test]
    fn what_was_seen_round_trips_through_the_state_and_an_older_state_loads_without_it() {
        let api_seen = seen(Some(("vulkan", launch(None, &[]))), &["dx11", "vulkan"]);
        let state = GameState { api_seen, ..GameState::default() };
        let text = serde_json::to_string(&state).unwrap();
        assert!(text.contains(r#""apiSeen":{"launched":null,"lastRun":{"api":"vulkan","log":"1:1""#));
        let back: GameState = serde_json::from_str(&text).unwrap();
        assert_eq!(back.api_seen, state.api_seen);
        let older: GameState = serde_json::from_str(r#"{"driver":"d","api":"dx11"}"#).unwrap();
        assert_eq!(older.api_seen, ApiSeen::default());
    }
}
