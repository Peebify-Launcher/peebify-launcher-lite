// ------------ Shader Speed ------------
// How many threads and how much memory a compile gets and how fast it runs on them: its own cold measured speed on the
// same driver and flush mode scaled to the threads, else other games' on the same vendor and API, else the vendor's.

use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::backend::library::game_profiles;
use crate::backend::system::host::App;
use super::ShaderService;
use super::d3dscache::on_d3dscache;
use super::gpu::{self, Gpu, Vendor};
use super::status::{behavior, game_dir, load_state, Counts, GameState};

// ------------ Threads ------------
// Auto gives a compile every logical processor but two, and a background compile a quarter of them. A setting chooses
// up to all of them.

// Returns how many logical processors the PC has, at least one.
pub(super) fn logical_cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

// Reads a thread count setting capped at the processor count, or zero when it is Auto or unreadable.
fn threads_value(app: &App, key: &str) -> usize {
    behavior(app, key)
        .as_str()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(0, |n| n.min(logical_cpus()))
}

// Returns the Auto thread count: all processors but two, or a quarter of them in the background.
pub(super) fn auto_threads(background: bool) -> usize {
    let logical = logical_cpus();
    if background {
        (logical / 4).max(1)
    } else {
        logical.saturating_sub(2).max(1)
    }
}

// Returns the threads a compile gets from its setting, falling back to Auto.
pub(super) fn threads_for(app: &App, background: bool) -> usize {
    let key = if background { "shaderBackgroundThreads" } else { "shaderThreads" };
    match threads_value(app, key) {
        0 => auto_threads(background),
        n => n,
    }
}

// ------------ Compile Memory ------------
// What a compile may gain after loading its pack: Auto gives 2, 4, 6 or 8 GB up to 20, 28, 40 or 56 GB of RAM, then a
// quarter (at least 16); the setting spans 2 GB to RAM less 2 GB (at least 16), and background compiles use Auto.
pub(in crate::backend) const MIN_COMPILE_MEMORY_GB: u64 = 2;

// Returns the PC's installed memory in GB, or zero when Windows cannot tell.
pub(in crate::backend) fn ram_gb() -> f64 {
    peebify_helpers::shaders::physical_memory().map_or(0.0, |(total, _)| total as f64 / (1u64 << 30) as f64)
}

// Returns the Auto compile memory for this much RAM, from 2 GB up to a quarter of large amounts.
pub(super) fn auto_memory_gb(ram_gb: f64) -> u64 {
    match ram_gb {
        gb if gb <= 20.0 => 2,
        gb if gb <= 28.0 => 4,
        gb if gb <= 40.0 => 6,
        gb if gb <= 56.0 => 8,
        gb => ((gb / 4.0).floor() as u64).max(16),
    }
}

// Returns the most compile memory the setting allows: RAM less 2 GB, at least 16.
pub(in crate::backend) fn max_memory_gb(ram_gb: f64) -> u64 {
    (ram_gb.floor() as u64).saturating_sub(2).max(16)
}

// Picks the compile memory in GB from the setting, using Auto for background compiles.
fn budget_gb(setting: u64, background: bool, ram_gb: f64) -> u64 {
    match (setting, background) {
        (0, _) | (_, true) => auto_memory_gb(ram_gb),
        (gb, false) => gb.clamp(MIN_COMPILE_MEMORY_GB, max_memory_gb(ram_gb)),
    }
}

// Returns the memory budget in MB a compile may use after loading its pack.
pub(super) fn memory_budget_mb(app: &App, background: bool) -> u64 {
    let setting = behavior(app, "shaderCompileMemory").as_str().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    budget_gb(setting, background, ram_gb()) * 1024
}

// ------------ Measuring ------------
// Only a cold compile measures, from clean legs in one flush mode with 1,000 pipelines in over a second.
// D3D12 on NVIDIA 621 and later skips D3DSCache's flushes, so the flush mode is kept with the speed.
const MEASURE_FROM: usize = 1_000;

// Tells whether this card and API compile without D3DSCache flushes.
pub(super) fn no_flush(gpu: &Gpu, api: &str) -> bool {
    api != "dx11" && on_d3dscache(gpu)
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct Speed {
    pub(super) rate: f64,
    pub(super) workers: usize,
    pub(super) api: String,
    pub(super) vendor: String,
    pub(super) items: usize,
    #[serde(default)]
    pub(super) driver: String,
    #[serde(default)]
    pub(super) noflush: bool,
}

#[derive(Serialize, Deserialize, Default, Clone, Copy, PartialEq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ColdRun {
    pub(super) items: usize,
    pub(super) created: usize,
    pub(super) secs: f64,
    pub(super) worker_secs: f64,
    pub(super) noflush: Option<bool>,
}

// Adds a clean leg to the cold run, dropping the run when the leg's flush mode differs.
pub(super) fn add_leg(cold: &mut Option<ColdRun>, leg: &Counts, secs: f64, workers: usize, clean: bool, noflush: bool) {
    let Some(run) = cold.as_mut().filter(|_| clean && secs > 0.0) else {
        return;
    };
    if run.noflush.is_some_and(|mode| mode != noflush) {
        *cold = None;
        return;
    }
    run.noflush = Some(noflush);
    run.items += leg.items;
    run.created += leg.created;
    run.secs += secs;
    run.worker_secs += secs * workers as f64;
}

// Turns a cold run into a saved speed, or nothing when it made too few pipelines or ran too briefly.
pub(super) fn measured(cold: Option<ColdRun>, api: &str, gpu: &Gpu, items: usize) -> Option<Speed> {
    let run = cold.filter(|run| run.created >= MEASURE_FROM && run.secs > 1.0)?;
    let workers = ((run.worker_secs / run.secs).round() as usize).max(1);
    let (api, vendor, driver) = (api.to_string(), gpu.vendor.as_str().to_string(), gpu.driver_id.clone());
    let noflush = run.noflush.unwrap_or_default();
    Some(Speed { rate: run.items as f64 / run.secs, workers, api, vendor, items, driver, noflush })
}

// ------------ Estimating ------------
// A game takes its own speed on this driver, then its older rate, then its peers', then the vendor's.
// A speed saved before drivers were kept still counts while flushes stay on.
const D3D11_DEVICES: usize = 4;
const D3D11_CURVE: [(usize, f64); 4] = [(0, 0.0), (2, 714.0), (4, 1_030.0), (8, 1_130.0)];

// Returns how many workers a compile runs on this API, at most four devices on D3D11.
pub(super) fn workers(api: &str, threads: usize) -> usize {
    match api {
        "dx11" => threads.clamp(1, D3D11_DEVICES),
        _ => threads.max(1),
    }
}

// Returns the D3D11 rate for a device count along the measured curve.
fn devices_rate(devices: usize) -> f64 {
    let (mut low, mut rate) = (0, 0.0);
    for (at, value) in D3D11_CURVE {
        if devices <= at {
            return rate + (value - rate) * (devices - low) as f64 / (at - low).max(1) as f64;
        }
        (low, rate) = (at, value);
    }
    rate
}

// Tells whether a speed holds a real positive rate.
fn usable(speed: &&Speed) -> bool {
    speed.rate.is_finite() && speed.rate > 0.0
}

// Scales a speed to another thread count, in proportion on D3D12 and along the curve on D3D11.
pub(super) fn scaled(speed: &Speed, threads: usize) -> f64 {
    let to = workers(&speed.api, threads);
    match speed.api.as_str() {
        "dx11" => speed.rate * devices_rate(to) / devices_rate(workers("dx11", speed.workers)),
        _ => speed.rate / speed.workers.max(1) as f64 * to as f64,
    }
}

// Returns the vendor's default speed for an API, for when nothing has been measured.
fn vendor_speed(api: &str, vendor: Vendor) -> Speed {
    let (rate, workers) = match api {
        "dx11" => (devices_rate(D3D11_DEVICES), D3D11_DEVICES),
        _ => {
            let (rate, workers) = gpu::caps(vendor).d3d12_rate;
            (f64::from(rate), workers)
        }
    };
    let (vendor, driver) = (vendor.as_str().to_string(), String::new());
    Speed { rate, workers, api: api.to_string(), vendor, items: 0, driver, noflush: false }
}

// Estimates a game's compile rate for these threads on the current card and flush mode.
pub(super) fn rate_for(state: &GameState, api: &str, gpu: &Gpu, others: &[Speed], threads: usize) -> Option<f64> {
    rate_with(state, api, gpu, no_flush(gpu, api), others, threads)
}

// Estimates a compile rate from the game's own speed, its older rate, its peers' or the vendor's.
fn rate_with(state: &GameState, api: &str, gpu: &Gpu, noflush: bool, others: &[Speed], threads: usize) -> Option<f64> {
    let vendor = gpu.vendor;
    let fits = |speed: &&Speed| usable(speed) && speed.api == api && speed.vendor == vendor.as_str();
    let same_run = |speed: &&Speed| {
        fits(speed)
            && match speed.driver.is_empty() {
                true => !speed.noflush && !noflush,
                false => speed.driver == gpu.driver_id,
            }
    };
    if let Some(own) = state.speed.as_ref().filter(same_run) {
        return Some(scaled(own, threads));
    }
    if let Some(rate) = state.rate.filter(|rate| state.speed.is_none() && rate.is_finite() && *rate > 0.0) {
        return Some(rate);
    }
    let same: Vec<&Speed> = others.iter().filter(same_run).collect();
    let pool = match same.is_empty() {
        true => others.iter().filter(fits).collect(),
        false => same,
    };
    if !pool.is_empty() {
        let weight = |speed: &Speed| speed.items.max(1) as f64;
        let time: f64 = pool.iter().map(|speed| weight(speed) / scaled(speed, threads)).sum();
        return Some(pool.iter().map(|speed| weight(speed)).sum::<f64>() / time);
    }
    Some(vendor_speed(api, vendor)).filter(|speed| usable(&speed)).map(|speed| scaled(&speed, threads))
}

// Returns the seconds left for the pending items, or nothing without a rate or work.
pub(super) fn secs_for(pending: usize, rate: Option<f64>) -> Option<f64> {
    rate.filter(|rate| *rate > 0.0 && pending > 0).map(|rate| pending as f64 / rate)
}

impl ShaderService {
    // Collects the saved speeds of every shader game.
    pub(super) fn speeds(&self) -> Vec<Speed> {
        game_profiles::shader_game_ids().filter_map(|id| load_state(&game_dir(&self.app, id)).speed).collect()
    }
}

// ------------ Time Left ------------
// A running compile's time left follows its speed since the job began, with paused and yielded time left out; until
// it has run 30 seconds and 1,000 items, the helper's recent speed stands in. The recent speed stays the one shown.
const OVERALL_ITEMS: usize = 1_000;
const OVERALL_SECS: f64 = 30.0;

#[derive(Clone, Copy, Default, Debug)]
pub(in crate::backend) struct Overall {
    first: Option<usize>,
    secs: f64,
    since: Option<Instant>,
    pub(super) recent: Option<f64>,
}

impl Overall {
    // Records progress and returns the rate for time left, the recent one until enough has run.
    pub(super) fn note(&mut self, done: usize, recent: f64, now: Instant) -> f64 {
        if let Some(since) = self.since {
            self.secs += now.saturating_duration_since(since).as_secs_f64();
        }
        let first = *self.first.get_or_insert(done);
        (self.since, self.recent) = (Some(now), Some(recent));
        let items = done.saturating_sub(first);
        match items >= OVERALL_ITEMS && self.secs >= OVERALL_SECS {
            true => items as f64 / self.secs,
            false => recent,
        }
    }

    // Stops or restarts the running clock as the compile is held or let go.
    pub(super) fn hold(&mut self, held: bool, now: Instant) {
        match (held, self.since) {
            (true, Some(since)) => {
                self.secs += now.saturating_duration_since(since).as_secs_f64();
                self.since = None;
            }
            (false, None) if self.first.is_some() => self.since = Some(now),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::backend::shaders::d3dscache::windows_keeps;
    use super::*;

    #[test]
    fn auto_gives_a_compile_a_memory_budget_by_the_pcs_ram_and_a_quarter_of_it_above_64_gb() {
        for (ram, gb) in [(15.8, 2), (23.9, 4), (31.7, 6), (47.65, 8), (63.6, 16), (128.0, 32), (188.0, 47)] {
            assert_eq!(auto_memory_gb(ram), gb, "{ram} GB of RAM");
        }
        assert_eq!((max_memory_gb(47.65), max_memory_gb(8.0)), (45, 16), "2 GB below the RAM, at least 16");
    }

    #[test]
    fn a_background_compile_always_uses_auto_and_a_foreground_one_the_setting_within_its_range() {
        assert_eq!(budget_gb(0, false, 31.7), 6);
        assert_eq!(budget_gb(12, false, 31.7), 12);
        assert_eq!(budget_gb(12, true, 31.7), 6, "background");
        assert_eq!(budget_gb(500, false, 31.7), 29, "never more than 2 GB below the RAM");
        assert_eq!(budget_gb(1, false, 31.7), MIN_COMPILE_MEMORY_GB);
    }

    fn leg(items: usize, created: usize) -> Counts {
        Counts { items, created, ..Counts::default() }
    }

    const DRIVER: &str = "10de:2b85:1431196e:0020000000100835";

    fn speed(rate: f64, workers: usize, api: &str, items: usize) -> Speed {
        Speed { rate, workers, api: api.into(), vendor: "nvidia".into(), items, driver: DRIVER.into(), noflush: false }
    }

    fn card(vendor: Vendor, driver: &str, version: &str) -> Gpu {
        Gpu {
            vendor,
            name: String::new(),
            luid: 1,
            ids: (0x10de, 0x2b85, 0x1431_196e),
            memory: 0,
            driver_id: driver.into(),
            driver_version: version.into(),
        }
    }

    fn nvidia() -> Gpu {
        card(Vendor::Nvidia, DRIVER, "581.57")
    }

    #[test]
    fn only_a_cold_run_with_a_thousand_pipelines_created_in_complete_or_stopped_legs_measures_a_speed() {
        let mut warm = None;
        add_leg(&mut warm, &leg(5_000, 5_000), 10.0, 30, true, false);
        assert_eq!(warm, None, "a compile that didn't start cold measures nothing");
        let mut cold = Some(ColdRun::default());
        add_leg(&mut cold, &leg(999, 999), 2.0, 30, true, false);
        assert_eq!(measured(cold, "dx12", &nvidia(), 8_000), None, "999 pipelines are too few");
        add_leg(&mut cold, &leg(4_000, 4_000), 8.0, 30, false, false);
        assert_eq!(measured(cold, "dx12", &nvidia(), 8_000), None, "a crashed leg adds nothing");
        add_leg(&mut cold, &leg(1_001, 1_001), 2.0, 30, true, false);
        let found = measured(cold, "dx12", &nvidia(), 8_000).unwrap();
        assert_eq!(found, speed(500.0, 30, "dx12", 8_000), "two stopped legs together");
        let mut one = Some(ColdRun::default());
        add_leg(&mut one, &leg(5_000, 5_000), 10.0, 8, true, false);
        assert_eq!(measured(one, "dx11", &nvidia(), 6_000).map(|s| (s.rate, s.workers)), Some((500.0, 8)));
        let mut quick = Some(ColdRun::default());
        add_leg(&mut quick, &leg(1_200, 1_200), 1.0, 8, true, false);
        assert_eq!(measured(quick, "dx12", &nvidia(), 1_200), None, "a second or less measures nothing");
    }

    #[test]
    fn legs_on_different_threads_measure_on_the_workers_they_averaged() {
        let mut cold = Some(ColdRun::default());
        add_leg(&mut cold, &leg(1_000, 1_000), 10.0, 8, true, false);
        add_leg(&mut cold, &leg(3_000, 3_000), 10.0, 30, true, false);
        assert_eq!(measured(cold, "dx12", &nvidia(), 4_000).map(|s| (s.rate, s.workers)), Some((200.0, 19)));
    }

    #[test]
    fn a_direct3d_12_speed_scales_with_its_workers_and_a_direct3d_11_one_along_the_device_curve() {
        let d3d12 = speed(450.0, 30, "dx12", 0);
        assert_eq!(scaled(&d3d12, 30), 450.0);
        assert_eq!(scaled(&d3d12, 8), 120.0, "a background compile on fewer threads");
        let d3d11 = speed(1_030.0, 4, "dx11", 0);
        assert_eq!(scaled(&d3d11, 30), 1_030.0, "never more than four devices");
        assert_eq!(scaled(&d3d11, 2), 714.0);
        assert_eq!(scaled(&d3d11, 1), 357.0);
        assert_eq!(scaled(&speed(714.0, 2, "dx11", 0), 4), 1_030.0, "not twice as fast on twice the devices");
        assert_eq!(devices_rate(3), 872.0);
        assert_eq!((devices_rate(8), devices_rate(16)), (1_130.0, 1_130.0));
        assert_eq!((workers("dx11", 32), workers("dx12", 32), workers("dx12", 0)), (4, 32, 1));
    }

    #[test]
    fn a_game_without_its_own_speed_takes_the_others_weighted_by_their_plans_then_the_vendors() {
        let none = GameState::default();
        let others = [speed(100.0, 30, "dx12", 1_000), speed(300.0, 30, "dx12", 3_000), speed(9.0, 4, "dx11", 50)];
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &others, 30), Some(200.0), "4,000 items in 20 seconds");
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &others, 15), Some(100.0));
        let amd = [Speed { vendor: "amd".into(), ..speed(999.0, 30, "dx12", 10) }];
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &amd, 30), Some(450.0), "not another vendor's speed");
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &[], 8), Some(120.0));
        assert_eq!(rate_for(&none, "dx12", &card(Vendor::Amd, DRIVER, "581.57"), &[], 8), Some(160.0));
        assert_eq!(rate_for(&none, "dx11", &nvidia(), &[], 16), Some(1_030.0));
        let (intel, other) = (card(Vendor::Intel, DRIVER, "581.57"), card(Vendor::Other, DRIVER, "581.57"));
        assert_eq!(rate_for(&none, "dx12", &intel, &[], 8), Some(96.0), "a first estimate until one is measured");
        assert_eq!(rate_for(&none, "dx12", &other, &[], 8), None, "no figure for a card Peebify doesn't know");
    }

    #[test]
    fn a_games_own_speed_comes_first_and_its_older_rate_counts_only_until_one_is_measured() {
        let own = GameState { speed: Some(speed(600.0, 30, "dx12", 9_000)), rate: Some(5.0), ..GameState::default() };
        let others = [speed(100.0, 30, "dx12", 1_000)];
        assert_eq!(rate_for(&own, "dx12", &nvidia(), &others, 15), Some(300.0));
        assert_eq!(rate_for(&own, "dx11", &nvidia(), &[], 4), Some(1_030.0), "measured on another API");
        let legacy = GameState { rate: Some(5.0), ..GameState::default() };
        assert_eq!(rate_for(&legacy, "dx12", &nvidia(), &others, 30), Some(5.0));
        assert_eq!(secs_for(1_000, Some(200.0)), Some(5.0));
        assert_eq!((secs_for(0, Some(200.0)), secs_for(10, None), secs_for(10, Some(0.0))), (None, None, None));
    }

    const DRIVER_621: &str = "10de:2b85:1431196e:0020000000102101";

    #[test]
    fn a_games_own_speed_counts_only_on_the_driver_it_was_measured_on() {
        let own = GameState { speed: Some(speed(600.0, 30, "dx12", 9_000)), ..GameState::default() };
        assert_eq!(rate_for(&own, "dx12", &nvidia(), &[], 30), Some(600.0));
        let updated = card(Vendor::Nvidia, "10de:2b85:1431196e:0020000000100900", "581.80");
        assert_eq!(rate_for(&own, "dx12", &updated, &[], 30), Some(450.0), "another driver takes the vendor's figure");
        let on_621 = card(Vendor::Nvidia, DRIVER_621, "621.01");
        assert_eq!(no_flush(&on_621, "dx12"), windows_keeps(), "only while Windows keeps D3DSCache");
        assert!(!no_flush(&on_621, "dx11") && !no_flush(&nvidia(), "dx12"));
        assert_eq!(rate_for(&own, "dx12", &on_621, &[], 30), Some(450.0), "measured with flushes, run without");
        let at_621 = |noflush| Speed { noflush, driver: DRIVER_621.into(), ..speed(800.0, 30, "dx12", 9_000) };
        let held = GameState { speed: Some(at_621(true)), ..own.clone() };
        assert_eq!(rate_for(&held, "dx12", &on_621, &[], 30), Some(800.0));
        let hook_failed = GameState { speed: Some(at_621(false)), ..own.clone() };
        assert_eq!(rate_for(&hook_failed, "dx12", &on_621, &[], 30), Some(800.0), "flushes stayed on, as they will again");
    }

    #[test]
    fn a_speed_saved_before_drivers_were_kept_counts_only_while_flushes_stay_on() {
        let legacy = Speed { driver: String::new(), ..speed(600.0, 30, "dx12", 9_000) };
        let old = GameState { speed: Some(legacy.clone()), rate: Some(5.0), ..GameState::default() };
        let amd = GameState { speed: Some(Speed { vendor: "amd".into(), ..legacy }), ..GameState::default() };
        assert_eq!(rate_for(&amd, "dx12", &card(Vendor::Amd, DRIVER, "25.9.1"), &[], 30), Some(600.0), "other vendors");
        assert_eq!(rate_for(&old, "dx12", &nvidia(), &[], 30), Some(600.0), "before 621");
        let on_621 = card(Vendor::Nvidia, DRIVER_621, "621.01");
        assert_eq!(rate_with(&old, "dx12", &on_621, true, &[], 30), Some(450.0), "run without flushes");
        assert_eq!(rate_with(&old, "dx12", &on_621, false, &[], 30), Some(600.0), "a Windows without D3DSCache flushes");
        assert_eq!(rate_for(&old, "dx11", &on_621, &[], 30), Some(1_030.0), "measured on another API");
    }

    #[test]
    fn peers_on_the_same_driver_come_before_the_rest() {
        let none = GameState::default();
        let held = Speed { noflush: true, driver: DRIVER_621.into(), ..speed(900.0, 30, "dx12", 1_000) };
        let others = [speed(100.0, 30, "dx12", 1_000), held];
        let on_621 = card(Vendor::Nvidia, DRIVER_621, "621.01");
        assert_eq!(rate_for(&none, "dx12", &on_621, &others, 30), Some(900.0));
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &others, 30), Some(100.0));
        let elsewhere = card(Vendor::Nvidia, "10de:2b85:1431196e:0020000000100900", "581.80");
        assert_eq!(rate_for(&none, "dx12", &elsewhere, &others, 30), Some(180.0), "all of them when none match");
    }

    #[test]
    fn a_cold_run_measures_one_flush_mode_and_keeps_its_driver() {
        let mut cold = Some(ColdRun::default());
        add_leg(&mut cold, &leg(2_000, 2_000), 2.0, 30, true, true);
        let found = measured(cold, "dx12", &nvidia(), 2_000).unwrap();
        assert_eq!((found.driver.as_str(), found.noflush, found.rate), (DRIVER, true, 1_000.0));
        add_leg(&mut cold, &leg(2_000, 2_000), 2.0, 30, true, false);
        assert_eq!(cold, None, "legs with and without flushes measure nothing together");
    }

    #[test]
    fn time_left_follows_the_whole_compiles_speed_once_it_has_run_a_while_and_leaves_out_pauses() {
        let start = Instant::now();
        let at = |secs: u64| start + std::time::Duration::from_secs(secs);
        let mut overall = Overall::default();
        assert_eq!(overall.note(200, 0.0, at(0)), 0.0, "the leg's start, nothing measured yet");
        assert_eq!(overall.note(700, 50.0, at(10)), 50.0, "early on, the recent speed");
        assert_eq!(overall.note(2_200, 1.0, at(40)), 50.0, "a slow stretch doesn't show days left");
        assert_eq!(overall.recent, Some(1.0), "the speed shown stays the recent one");
        overall.hold(true, at(40));
        overall.hold(true, at(500));
        overall.hold(false, at(1_000));
        assert_eq!(overall.note(2_700, 50.0, at(1_010)), 50.0, "paused time isn't counted");
        let mut fresh = Overall::default();
        fresh.hold(false, at(5));
        assert_eq!(fresh.note(0, 20.0, at(60)), 20.0, "a resume before any progress starts no clock");
        assert_eq!(fresh.note(1_000, 0.0, at(110)), 20.0);
    }
}
