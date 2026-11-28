// ------------ Shader Status Tests ------------
// What each game's row says and what a game can do, the sections, the finished, failure and scan wording, the
// small helpers and the shader settings; the fixtures the other shader tests share are here too.

use super::ShaderTone::{Bad, Busy, Good, Idle, Info, Warn};
use super::*;
use crate::views::data::games::{self as game_list, GameId};
use crate::views::data::settings::{SettingsCategory, SETTINGS_SECTIONS};
use crate::views::data::settings_defaults::default_value;
use crate::views::lib::i18n::{has, t};
use crate::views::lib::ipc_shaders::{
    ShaderCacheVerdict as Verdict, ShaderCoverage as Coverage, ShaderEngine, ShaderJobKind as Kind,
    ShaderOutcome as Outcome, ShaderPhase as Phase, ShaderQueueItem, ShaderQueueSource as Source,
    ShaderReason as Reason, ShaderRecorder, ShaderRecorderPhase as Rec, ShaderStatusCode as Code,
    ShaderVendor as Vendor, ShaderWaitingFor as Wait, ShaderWhy as Why, ShaderWhyVars,
};
use crate::views::lib::shaders_charts::{library_bucket, LibraryBucket};
use crate::views::lib::shaders_queue::{queue_entry, ShaderQueueEntry};

// ------------ Fixtures ------------
// A compiled Unity DirectX 11 game, a compiling job, a queue item waiting for Start, and a queue of items.

pub(crate) fn game() -> ShaderGameStatus {
    ShaderGameStatus {
        game_id: "bd2".into(),
        engine: Some(ShaderEngine::Unity),
        supported: true,
        status: Code::Compiled,
        api: "dx11".into(),
        enabled: true,
        shaders: 100.0,
        items: 80.0,
        compiled: 80.0,
        coverage: Coverage::Files,
        recordable: true,
        ..ShaderGameStatus::default()
    }
}

pub(crate) fn job() -> ShaderJob {
    ShaderJob { game_id: "bd2".into(), phase: Phase::Compiling, ..ShaderJob::default() }
}

pub(crate) fn item(game_id: &str) -> ShaderQueueItem {
    ShaderQueueItem { game_id: game_id.into(), waiting_for: Some(Wait::Start), ..ShaderQueueItem::default() }
}

pub(crate) fn queue(items: Vec<ShaderQueueItem>) -> ShaderQueueState {
    ShaderQueueState { items, ..ShaderQueueState::default() }
}

fn with(change: impl FnOnce(&mut ShaderGameStatus)) -> ShaderGameStatus {
    let mut g = game();
    change(&mut g);
    g
}

fn jobbed(change: impl FnOnce(&mut ShaderJob)) -> ShaderJob {
    let mut j = job();
    change(&mut j);
    j
}

fn entry(source: Source, kind: Kind, waiting_for: Option<Wait>, running: bool) -> ShaderQueueEntry {
    ShaderQueueEntry { kind, source, running, waiting_for, position: 1 }
}

fn manual() -> ShaderQueueEntry {
    entry(Source::Manual, Kind::Compile, Some(Wait::Start), false)
}

fn row(g: &ShaderGameStatus) -> ShaderRowStatus {
    shader_row_status(g, None, true, None, "always", None, true)
}

fn live(g: &ShaderGameStatus, j: &ShaderJob) -> ShaderRowStatus {
    shader_row_status(g, Some(j), true, None, "always", None, true)
}

fn queued(g: &ShaderGameStatus, e: ShaderQueueEntry) -> ShaderRowStatus {
    shader_row_status(g, None, true, Some(&e), "always", None, true)
}

fn both(g: &ShaderGameStatus, j: &ShaderJob, e: ShaderQueueEntry) -> ShaderRowStatus {
    shader_row_status(g, Some(j), true, Some(&e), "always", None, true)
}

fn on(g: &ShaderGameStatus, vendor: Vendor) -> ShaderRowStatus {
    shader_row_status(g, None, true, None, "always", Some(vendor), true)
}

fn off(g: &ShaderGameStatus) -> ShaderRowStatus {
    shader_row_status(g, None, false, None, "always", None, true)
}

fn short(key: Option<&'static str>) -> &'static str {
    key.map_or("", |key| key.strip_prefix("shaders.status.").unwrap_or(key))
}

fn brief(s: &ShaderRowStatus) -> (ShaderTone, &'static str, &'static str, &'static str) {
    (s.tone, short(Some(s.label)), short(s.detail), short(s.long))
}

fn label(s: ShaderRowStatus) -> &'static str {
    short(Some(s.label))
}

fn names(list: &[&ShaderGameStatus]) -> Vec<String> {
    list.iter().map(|g| g.game_id.clone()).collect()
}

fn counted_vars(n: f64, text: &str) -> Vars {
    vec![("count", Arg::Number(n)), ("n", Arg::Text(text.into()))]
}

// ------------ Row Status: Jobs And The Recorder ------------

#[test]
fn shows_a_running_compile_with_its_percent_and_time_left() {
    let s = live(&game(), &jobbed(|j| (j.done, j.total, j.eta) = (25.0, 100.0, 12.0)));
    assert_eq!((brief(&s), s.percent, s.eta_secs), ((Busy, "compiling", "", ""), Some(25.0), Some(12.0)));
}

#[test]
fn tells_a_scan_of_the_games_files_from_the_check_before_a_compile() {
    let checking = jobbed(|j| j.phase = Phase::Scanning);
    assert_eq!(label(live(&game(), &checking)), "checking");
    let scan = jobbed(|j| (j.phase, j.kind, j.done, j.total) = (Phase::Scanning, Kind::Scan, 3.0, 4.0));
    let s = live(&game(), &scan);
    assert_eq!((label(s.clone()), s.percent), ("scanning", Some(75.0)));
    assert_eq!(live(&game(), &checking).percent, Some(0.0));
}

#[test]
fn takes_the_kind_from_the_progress_job_with_or_without_a_queue_item() {
    let scanning = jobbed(|j| (j.phase, j.kind, j.done, j.total) = (Phase::Scanning, Kind::Scan, 1.0, 4.0));
    let s = live(&game(), &scanning);
    assert_eq!((label(s.clone()), s.percent), ("scanning", Some(25.0)));
    let s = row(&with(|g| g.job = Some(scanning)));
    assert_eq!((label(s.clone()), s.percent), ("scanning", Some(25.0)));
    let scan_entry = entry(Source::Manual, Kind::Scan, None, true);
    assert_eq!(label(both(&game(), &jobbed(|j| j.phase = Phase::Scanning), scan_entry)), "checking");
}

#[test]
fn says_how_many_threads_a_compile_runs_only_while_its_memory_limit_holds_some_back() {
    let limited = jobbed(|j| (j.done, j.total, j.workers, j.threads) = (5.0, 50.0, Some(4.0), Some(32.0)));
    assert_eq!(memory_limit(Some(&limited), false), Some(MemoryLimit { workers: 4.0, threads: 32.0 }));
    let full = jobbed(|j| (j.workers, j.threads) = (Some(32.0), Some(32.0)));
    assert_eq!(memory_limit(Some(&full), false), None);
    assert_eq!(memory_limit(Some(&job()), false), None);
    assert_eq!(memory_limit(Some(&limited), true), None);
    let scanning = ShaderJob { phase: Phase::Scanning, ..limited.clone() };
    assert_eq!(memory_limit(Some(&scanning), false), None);
    assert_eq!(memory_limit(None, false), None);
    let s = live(&game(), &limited);
    assert_eq!((label(s.clone()), s.workers, s.threads), ("compiling", Some(4.0), Some(32.0)));
    let s = live(&game(), &full);
    assert_eq!((s.workers, s.threads), (None, None));
    let paused = entry(Source::Manual, Kind::Compile, Some(Wait::Paused), true);
    assert_eq!(both(&game(), &limited, paused).workers, None);
    let s = both(&game(), &limited, entry(Source::Background, Kind::Compile, None, true));
    assert_eq!((label(s.clone()), s.workers, s.threads), ("background", Some(4.0), Some(32.0)));
}

#[test]
fn shows_a_compile_that_has_not_moved_for_a_minute_as_stalled_instead_of_a_time_left() {
    let s = live(&game(), &jobbed(|j| (j.done, j.total, j.eta, j.stalled_secs) = (5.0, 50.0, 9.0, Some(61.0))));
    assert_eq!((s.detail, s.count, s.stalled, s.eta_secs), (Some("shaders.queue.stalled"), Some(1.0), true, None));
    assert_eq!(stalled_minutes(Some(&jobbed(|j| j.stalled_secs = Some(179.0)))), 2.0);
    assert_eq!(stalled_minutes(Some(&jobbed(|j| j.stalled_secs = Some(0.0)))), 0.0);
    assert_eq!(stalled_minutes(None), 0.0);
}

#[test]
fn finds_the_kind_of_a_job_and_whether_it_is_a_scan() {
    assert_eq!(job_kind(&jobbed(|j| j.kind = Kind::Scan)), Kind::Scan);
    assert_eq!(job_kind(&job()), Kind::Compile);
    assert_eq!(job_kind(&jobbed(|j| (j.kind, j.prelaunch) = (Kind::Scan, true))), Kind::Compile);
    assert!(is_scanning(Some(&jobbed(|j| (j.phase, j.kind) = (Phase::Scanning, Kind::Scan)))));
    assert!(!is_scanning(Some(&jobbed(|j| j.phase = Phase::Scanning))));
    assert!(!is_scanning(Some(&jobbed(|j| j.kind = Kind::Scan))));
    assert!(!is_scanning(None));
}

#[test]
fn shows_a_waiting_scan_as_a_scan_and_not_as_a_compile_in_the_queue() {
    let idle = entry(Source::Background, Kind::Scan, Some(Wait::Idle), false);
    assert_eq!(brief(&queued(&with(|g| g.pending = 5.0), idle)), (Busy, "scanWaiting", "scheduledIdle", ""));
    let next = entry(Source::Now, Kind::Scan, Some(Wait::Start), false);
    assert_eq!(brief(&queued(&game(), next)), (Busy, "scanWaiting", "startsNext", ""));
    assert_eq!(label(queued(&game(), entry(Source::Now, Kind::Scan, None, true))), "scanning");
}

#[test]
fn shows_a_running_background_compile_as_background_work_not_as_compiling() {
    let background = entry(Source::Background, Kind::Compile, None, true);
    let compiling = jobbed(|j| (j.done, j.total, j.eta) = (25.0, 100.0, 30.0));
    let s = both(&game(), &compiling, background);
    assert_eq!((brief(&s), s.percent, s.eta_secs), ((Busy, "background", "", ""), Some(25.0), Some(30.0)));
    assert_eq!(label(both(&game(), &jobbed(|j| j.phase = Phase::Scanning), background)), "background");
    assert_eq!(label(both(&game(), &ShaderJob { prelaunch: true, ..compiling.clone() }, background)), "compiling");
    assert_eq!(label(both(&game(), &compiling, entry(Source::Manual, Kind::Compile, None, true))), "compiling");
}

#[test]
fn keeps_a_launch_compile_that_is_finishing_busy_instead_of_waiting_for_its_turn() {
    let finishing = jobbed(|j| (j.phase, j.done, j.total, j.prelaunch) = (Phase::Finishing, 80.0, 80.0, true));
    let pending = with(|g| g.pending = 80.0);
    let s = both(&pending, &finishing, entry(Source::Manual, Kind::Compile, None, true));
    assert_eq!((brief(&s), s.percent), ((Busy, "compiling", "", ""), Some(100.0)));
    let s = live(&pending, &jobbed(|j| (j.phase, j.prelaunch) = (Phase::Finishing, true)));
    assert_eq!((label(s.clone()), s.percent), ("compiling", Some(100.0)));
}

#[test]
fn shows_a_live_recording_with_the_shaders_this_session_added_not_the_recordings_total() {
    let recorder = ShaderRecorder { phase: Rec::Recording, hooked: true, total: 1042.0, new_shaders: 42.0 };
    let s = row(&with(|g| (g.recorded, g.recorder) = (1042.0, Some(recorder))));
    assert_eq!((brief(&s), s.count), ((Busy, "recording", "", ""), Some(42.0)));
}

#[test]
fn shows_where_a_recorder_is_before_it_records_and_a_recording_paused_at_its_limit() {
    let at = |phase| with(|g| g.recorder = Some(ShaderRecorder { phase, total: 10.0, ..ShaderRecorder::default() }));
    assert_eq!(brief(&row(&at(Rec::Waiting))), (Busy, "recorderWaiting", "", ""));
    assert_eq!(label(row(&at(Rec::Attaching))), "recorderAttaching");
    assert_eq!(label(row(&at(Rec::Attached))), "recorderAttached");
    assert_eq!(brief(&row(&at(Rec::Full))), (Warn, "recordPaused", "recordPausedDetail", ""));
    assert_eq!(label(row(&at(Rec::Failed))), "compiled");
    let (attached, full) = (at(Rec::Attached), at(Rec::Full));
    assert_eq!([recorder_starting(&attached), recorder_busy(&attached)], [true, true]);
    assert_eq!([recorder_starting(&full), recorder_busy(&full), recorder_busy(&game())], [false, false, false]);
    assert_eq!(label(live(&at(Rec::Waiting), &jobbed(|j| (j.done, j.total) = (10.0, 80.0)))), "compiling");
}

// ------------ Row Status: Shared Recordings ------------

fn needs() -> ShaderGameStatus {
    with(|g| (g.supported, g.reason, g.coverage) = (false, Some(Reason::NeedsRecording), Coverage::None))
}

#[test]
fn says_a_game_that_compiles_from_shared_recordings_waits_for_them_or_has_sharing_off() {
    assert_eq!(brief(&row(&needs())), (Info, "waitingShared", "waitingSharedDetail", "whyLong.waitingShared"));
    let sharing_off = shader_row_status(&needs(), None, true, None, "always", None, false);
    assert_eq!(brief(&sharing_off), (Info, "sharingOff", "sharingOffDetail", "whyLong.sharingOff"));
    let master_off = shader_row_status(&needs(), None, false, None, "always", None, false);
    assert_eq!(master_off, ShaderRowStatus::new(Idle, "shaders.status.off"));
    let gpu = ShaderGameStatus { recordable: false, record_block: Some(ShaderRecordBlock::Gpu), ..needs() };
    assert_eq!(row(&gpu).long, None);
    assert_eq!(row(&ShaderGameStatus { record_enabled: true, ..needs() }).long, None);
    for key in ["shaders.status.whyLong.waitingShared", "shaders.status.whyLong.sharingOff"] {
        assert!(t(key).contains("peebify.net") && t(key).contains("optional"), "{key}");
    }
    for key in ["shaders.status.waitingSharedDetail", "shaders.status.sharingOffDetail"] {
        assert!(!t(key).split(|c: char| !c.is_alphanumeric()).any(|word| word == "Record"), "{key}");
    }
    let unsupported = tv("app.shaderUnsupported.needsRecording", &[("game", Arg::Text("BD2".into()))]);
    assert!(unsupported.contains("shared on peebify.net"));
}

#[test]
fn keeps_the_recording_card_for_a_recording_on_disk_or_a_reason_it_cant_record() {
    assert!(shows_recording_card(&game()));
    let cut = |block, bytes| with(|g| (g.recordable, g.record_block, g.recording_bytes) = (false, Some(block), bytes));
    assert!(shows_recording_card(&cut(ShaderRecordBlock::Gpu, 0.0)));
    assert!(shows_recording_card(&cut(ShaderRecordBlock::Blocked, 0.0)));
    assert!(!shows_recording_card(&cut(ShaderRecordBlock::NotDirectX, 0.0)));
    assert!(shows_recording_card(&cut(ShaderRecordBlock::NotDirectX, 4096.0)));
}

#[test]
fn tells_an_amd_card_what_an_nvidia_card_is_told_about_a_game_without_a_recording() {
    let blocked = ShaderGameStatus { recordable: false, record_block: Some(ShaderRecordBlock::Blocked), ..needs() };
    let amd = on(&blocked, Vendor::Amd);
    assert_eq!(brief(&amd), (Info, "waitingShared", "waitingSharedDetail", ""));
    assert_eq!(on(&blocked, Vendor::Nvidia), amd);
    let recordable = ShaderGameStatus { recordable: true, record_block: None, ..blocked };
    assert_eq!(on(&recordable, Vendor::Amd).long, Some("shaders.status.whyLong.waitingShared"));
    assert!(shows_recording_card(&with(|g| (g.recordable, g.record_block) = (true, None))));
}

// ------------ Row Status: The Queue ------------

fn detail_for(source: Source, kind: Kind, waiting: Wait) -> &'static str {
    short(queued(&game(), entry(source, kind, Some(waiting), false)).detail)
}

#[test]
fn never_calls_a_queued_game_waiting_to_compile() {
    assert_eq!(brief(&queued(&game(), manual())), (Busy, "inQueue", "pressStart", ""));
    let background = entry(Source::Background, Kind::Compile, Some(Wait::Idle), false);
    assert_eq!(brief(&queued(&game(), background)), (Busy, "scheduled", "scheduledIdle", ""));
    assert_eq!(detail_for(Source::Background, Kind::Compile, Wait::Game), "waitsForGame");
    assert_eq!(detail_for(Source::Now, Kind::Compile, Wait::Start), "startsNext");
}

#[test]
fn says_a_queued_game_waits_for_the_compile_before_it_or_for_its_download() {
    for source in [Source::Manual, Source::Background] {
        for kind in [Kind::Compile, Kind::Scan] {
            assert_eq!(detail_for(source, kind, Wait::Turn), "waitsTurn");
            assert_eq!(detail_for(source, kind, Wait::Busy), "waitsBusy");
        }
    }
    assert_eq!(detail_for(Source::Now, Kind::Compile, Wait::Turn), "startsNext");
    assert_eq!(detail_for(Source::Now, Kind::Compile, Wait::Busy), "waitsBusy");
    assert_eq!(detail_for(Source::Now, Kind::Compile, Wait::Game), "waitsForGame");
    assert_eq!(detail_for(Source::Manual, Kind::Compile, Wait::Game), "waitsForGame");
}

#[test]
fn says_whether_a_held_back_game_waits_for_pre_compilation_its_download_or_a_graphics_card() {
    for source in [Source::Manual, Source::Background, Source::Now] {
        assert_eq!(detail_for(source, Kind::Compile, Wait::Disabled), "waitsDisabled");
        assert_eq!(detail_for(source, Kind::Compile, Wait::Busy), "waitsBusy");
        assert_eq!(detail_for(source, Kind::Compile, Wait::NoCard), "waitsNoCard");
        assert_eq!(detail_for(source, Kind::Scan, Wait::Disabled), "waitsDisabled");
    }
    for key in ["shaders.status.waitsDisabled", "shaders.status.waitsBusy", "shaders.status.waitsNoCard"] {
        assert_ne!(t(key), key);
    }
}

#[test]
fn says_a_queued_game_waits_for_the_charger() {
    assert_eq!(detail_for(Source::Background, Kind::Compile, Wait::Battery), "shaders.queue.waitBattery");
    assert_eq!(detail_for(Source::Background, Kind::Scan, Wait::Battery), "shaders.queue.waitBattery");
}

// ------------ Row Status: Why A Game Needs Compiling ------------

#[test]
fn says_when_a_compile_didnt_reach_the_games_cache() {
    let missed = with(|g| g.why = Some(Why::Unreached));
    assert_eq!(brief(&row(&missed)), (Warn, "unreached", "unreachedDetail", "whyLong.unreached"));
    assert_eq!(library_bucket(&missed, true), LibraryBucket::Attention);
}

#[test]
fn says_when_compiled_pipelines_havent_gone_into_the_games_cache_yet() {
    let waiting = with(|g| g.why = Some(Why::NotReached));
    assert_eq!(brief(&row(&waiting)), (Warn, "notReached", "notReachedDetail", "whyLong.notReached"));
    assert_eq!(library_bucket(&waiting, true), LibraryBucket::Attention);
    assert_eq!(label(row(&ShaderGameStatus { plan_stale: true, ..waiting })), "notReached");
}

#[test]
fn a_compile_waiting_for_the_game_to_close_or_run_once_reads_up_to_date_with_what_to_do() {
    let closing = with(|g| g.why = Some(Why::CloseFirst));
    assert_eq!(brief(&row(&closing)), (Good, "compiled", "closeFirst", "whyLong.closeFirst"));
    assert_eq!(library_bucket(&closing, true), LibraryBucket::Current);
    let run = with(|g| g.why = Some(Why::RunOnce));
    assert_eq!(brief(&row(&run)), (Good, "compiled", "runOnce", "whyLong.runOnce"));
    assert_eq!(label(row(&ShaderGameStatus { plan_stale: true, ..run })), "compiled");
}

#[test]
fn asks_for_a_compile_again_when_the_windows_shader_cache_was_damaged() {
    let damaged = with(|g| (g.status, g.why, g.items, g.pending) = (Code::Stale, Some(Why::Damaged), 40.0, 40.0));
    assert_eq!(brief(&row(&damaged)), (Warn, "needsCompiling", "why.damaged", "whyLong.damaged"));
}

#[test]
fn shows_a_game_whose_last_compile_the_driver_refused_as_failed_until_it_is_queued_again() {
    let refused = with(|g| (g.status, g.why, g.pending) = (Code::Ready, Some(Why::LastFailed), 80.0));
    let refused = ShaderGameStatus { last_compile_ms: Some(5.0), ..refused };
    assert_eq!(brief(&row(&refused)), (Bad, "lastFailed", "lastFailedDetail", "whyLong.lastFailed"));
    assert_eq!(label(queued(&refused, manual())), "inQueue");
    assert_eq!(label(off(&refused)), "off");
}

#[test]
fn keeps_a_game_amds_full_cache_trimmed_compiled_and_says_why() {
    let trimmed = with(|g| (g.why, g.items, g.compiled) = (Some(Why::CacheFull), 40.0, 40.0));
    let trimmed = ShaderGameStatus { cache_verdict: Some(Verdict::Full), ..trimmed };
    assert_eq!(brief(&row(&trimmed)), (Warn, "cacheFull", "cacheFullDetail", "whyLong.cacheFull"));
    let missed = with(|g| {
        (g.status, g.why, g.items, g.pending) = (Code::Stale, Some(Why::CacheMissed), 40.0, 40.0);
        g.cache_verdict = Some(Verdict::Missed);
    });
    assert_eq!(brief(&row(&missed)), (Warn, "needsCompiling", "why.cacheMissed", "whyLong.cacheMissed"));
}

#[test]
fn keeps_a_game_whose_own_intel_cache_share_is_full_compiled_and_says_why() {
    let full = with(|g| (g.why, g.items, g.compiled) = (Some(Why::GameCacheFull), 40.0, 40.0));
    let full = ShaderGameStatus { cache_verdict: Some(Verdict::GameFull), ..full };
    let s = on(&full, Vendor::Intel);
    assert_eq!(brief(&s), (Warn, "gameCacheFull", "gameCacheFullDetail", "whyLong.gameCacheFull"));
    assert_eq!(s.note, None);
    assert_eq!(library_bucket(&full, true), LibraryBucket::Attention);
    let dx12 =
        with(|g| (g.api, g.status, g.ready, g.why) = ("dx12".into(), Code::Ready, true, Some(Why::NeverCompiled)));
    let dx12 = ShaderGameStatus { pending: 9.0, compiled: 0.0, ..dx12 };
    assert_eq!(label(on(&dx12, Vendor::Intel)), "notCompiled");
    assert_eq!(on(&game(), Vendor::Intel).note, None);
}

#[test]
fn explains_why_a_game_cant_compile_most_specific_reason_first() {
    let cannot = |reason| with(|g| (g.supported, g.reason) = (false, Some(reason)));
    assert_eq!(row(&cannot(Reason::NeedsRecording)).tone, Info);
    assert_eq!(row(&cannot(Reason::Gpu)), ShaderRowStatus::new(Bad, "shaders.status.gpu"));
    let s = row(&ShaderGameStatus { api: "vulkan".into(), ..cannot(Reason::NotDirectX) });
    assert_eq!(brief(&s), (Idle, "notDirectX", "notDirectXDetail", ""));
    assert_eq!(s.vars, [("api", Arg::Text("Vulkan".into()))]);
}

#[test]
fn calls_a_ready_game_that_never_compiled_not_compiled_yet_with_or_without_a_plan() {
    let base = |why| with(|g| (g.ready, g.status, g.compiled, g.why) = (true, Code::Ready, 0.0, Some(why)));
    let ready = |why, items, pending| ShaderGameStatus { items, pending, ..base(why) };
    let unplanned = ready(Why::NotPlanned, 0.0, 0.0);
    assert_eq!(brief(&row(&unplanned)), (Warn, "notCompiled", "notPlannedDetail", "whyLong.notPlanned"));
    let planned = ShaderGameStatus { estimate_secs: Some(6.0), ..ready(Why::NeverCompiled, 40.0, 40.0) };
    let s = row(&planned);
    assert_eq!(brief(&s), (Warn, "notCompiled", "pendingDetail", "whyLong.neverCompiled"));
    assert_eq!((s.count, s.eta_secs), (Some(40.0), Some(6.0)));
    let why_vars = ShaderWhyVars { done: Some(2500.0), total: Some(4000.0), ..ShaderWhyVars::default() };
    let s = row(&ShaderGameStatus { why_vars, ..ready(Why::Unfinished, 4000.0, 1500.0) });
    assert_eq!((brief(&s), s.total), ((Warn, "unfinished", "unfinishedDetail", "whyLong.unfinished"), Some(4000.0)));
    assert_eq!(s.vars, [("done", Arg::Text(fmt_number(2500.0, 0, 3)))]);
    assert_eq!(label(off(&unplanned)), "off");
    assert_eq!(label(row(&with(|g| g.items = 0.0))), "empty");
}

#[test]
fn says_why_a_compiled_game_needs_compiling_again() {
    let stale = |why, from: &str, to: &str| {
        with(|g| {
            (g.ready, g.status, g.items, g.pending, g.compiled) = (true, Code::Stale, 4000.0, 4000.0, 0.0);
            (g.last_compile_ms, g.why) = (Some(5.0), Some(why));
            (g.why_vars.from, g.why_vars.to) = (Some(from.into()), Some(to.into()));
        })
    };
    let fresh = ShaderGameStatus { pending: 600.0, compiled: 3400.0, ..stale(Why::New, "", "") };
    let fresh =
        ShaderGameStatus { why_vars: ShaderWhyVars { count: Some(600.0), ..ShaderWhyVars::default() }, ..fresh };
    let s = row(&fresh);
    assert_eq!((brief(&s), s.count), ((Warn, "needsCompiling", "why.new", "whyLong.new"), Some(600.0)));
    let s = row(&stale(Why::Driver, "617.14", "618.02"));
    assert_eq!((brief(&s), s.count), ((Warn, "needsCompiling", "why.driver", "whyLong.driver"), Some(4000.0)));
    assert_eq!(s.vars, [("from", Arg::Text("617.14".into())), ("to", Arg::Text("618.02".into()))]);
    assert_eq!(row(&stale(Why::Driver, "", "618.02")).long, Some("shaders.status.whyLong.newDriver"));
    let api = row(&stale(Why::Api, "dx11", "dx12"));
    assert_eq!(short(api.detail), "why.api");
    assert_eq!(api.vars, [("from", Arg::Text("DirectX 11".into())), ("to", Arg::Text("DirectX 12".into()))]);
    let sentence = tv("shaders.status.whyLong.api", &api.vars);
    assert!(sentence.contains("DirectX 11") && sentence.contains("DirectX 12"));
}

#[test]
fn separates_turned_off_needs_compiling_up_to_date_and_nothing_yet() {
    assert_eq!(label(row(&with(|g| (g.enabled, g.pending) = (false, 5.0)))), "off");
    let new = with(|g| (g.status, g.why, g.pending, g.estimate_secs) = (Code::Stale, Some(Why::New), 600.0, Some(9.0)));
    let s = row(&new);
    assert_eq!((s.tone, s.count, s.eta_secs), (Warn, Some(600.0), Some(9.0)));
    let many = |n: f64| ShaderWhyVars { count: Some(n), ..ShaderWhyVars::default() };
    let below = with(|g| (g.why, g.why_vars, g.pending, g.compiled) = (Some(Why::NewBelow), many(5.0), 5.0, 75.0));
    let s = row(&below);
    assert_eq!((brief(&s), s.count), ((Good, "compiled", "fewNew", "whyLong.newBelow"), Some(5.0)));
    let launch = |mode| short(shader_row_status(&below, None, true, None, mode, None, true).detail);
    assert_eq!((launch("quick"), launch("never")), ("fewNew", "fewNewLater"));
    assert_eq!(tv("shaders.status.fewNew", &counted_vars(5.0, "5")), "5 new, compiled before it next starts");
    let more = |status, n| {
        with(|g| (g.status, g.why, g.why_vars, g.pending) = (status, Some(Why::CanCompileMore), many(n), n))
    };
    let s = row(&more(Code::Stale, 600.0));
    assert_eq!((brief(&s), s.count), ((Warn, "needsCompiling", "canCompileMore", ""), Some(600.0)));
    let s = row(&more(Code::Compiled, 5.0));
    assert_eq!((brief(&s), s.count), ((Good, "compiled", "canCompileMore", ""), Some(5.0)));
    assert_eq!(tv("shaders.status.canCompileMore", &counted_vars(1.0, "1")), "Peebify can now compile 1 more pipeline");
    let s = row(&game());
    assert_eq!((brief(&s), s.count), ((Good, "compiled", "compiledDetail", ""), Some(80.0)));
    assert_eq!(brief(&row(&with(|g| g.items = 0.0))), (Idle, "empty", "", ""));
    let recorded = with(|g| (g.items, g.recorded, g.record_enabled) = (0.0, 325.0, true));
    assert_eq!(short(row(&recorded).detail), "noPipelinesDetail");
    assert_eq!(row(&ShaderGameStatus { record_enabled: false, ..recorded }).detail, None, "it can't record them now");
}

#[test]
fn nothing_found_asks_for_a_recording_only_where_the_recorder_can_run() {
    let empty = with(|g| (g.status, g.why, g.items, g.compiled) = (Code::Ready, Some(Why::NothingFound), 0.0, 0.0));
    assert_eq!(row(&empty).long, Some("shaders.status.whyLong.nothingFound"));
    let blocked = ShaderGameStatus { recordable: false, ..empty };
    assert_eq!(row(&blocked).long, Some("shaders.status.whyLong.nothingFoundUpdate"));
}

#[test]
fn says_a_game_whose_plan_is_stale_is_not_checked_yet_until_its_plan_is_made_again() {
    let unchecked = (Idle, "unchecked", "uncheckedDetail", "");
    let stale = with(|g| (g.plan_stale, g.ready) = (true, true));
    let recorded = ShaderGameStatus { items: 0.0, recorded: 325.0, ..stale.clone() };
    assert_eq!(brief(&row(&recorded)), unchecked);
    assert!(is_ready(&recorded, true));
    assert_eq!(brief(&row(&stale)), unchecked);
    let not_planned = ShaderGameStatus { status: Code::Ready, why: Some(Why::NotPlanned), items: 0.0, ..stale.clone() };
    assert_eq!(brief(&row(&not_planned)), unchecked);
    let due = ShaderGameStatus { status: Code::Ready, why: Some(Why::NeverCompiled), pending: 80.0, ..stale.clone() };
    let s = row(&due);
    assert_eq!((label(s.clone()), s.count), ("notCompiled", Some(80.0)));
    let failed = with(|g| (g.plan_stale, g.status, g.why, g.items) = (true, Code::Ready, Some(Why::LastFailed), 0.0));
    assert_eq!(label(row(&failed)), "lastFailed");
    assert_eq!(label(row(&with(|g| (g.plan_stale, g.why) = (true, Some(Why::Unreached))))), "unreached");
    assert_eq!(label(row(&ShaderGameStatus { enabled: false, ..stale })), "off");
}

#[test]
fn calls_a_game_partly_compiled_when_the_driver_refused_or_crashed_on_too_much_of_its_plan() {
    let partly = with(|g| {
        (g.why, g.refused, g.crashed, g.compiled) = (Some(Why::Partly), Some(9.0), 3.0, 68.0);
        (g.why_vars.refused, g.why_vars.items) = (Some(12.0), Some(80.0));
    });
    let s = row(&partly);
    assert_eq!(brief(&s), (Warn, "partly", "partlyDetail", "whyLong.partly"));
    assert_eq!((s.count, s.total), (Some(12.0), Some(80.0)));
    assert_eq!(label(row(&with(|g| g.refused = Some(4.0)))), "compiled");
    let new = ShaderWhyVars { count: Some(600.0), ..ShaderWhyVars::default() };
    let stale = ShaderGameStatus { status: Code::Stale, why: Some(Why::New), why_vars: new, ..partly.clone() };
    assert_eq!(label(row(&stale)), "needsCompiling");
    let failed = ShaderGameStatus { status: Code::Ready, why: Some(Why::LastFailed), ..partly.clone() };
    assert_eq!(label(row(&failed)), "lastFailed");
    let unnamed = ShaderGameStatus { why_vars: ShaderWhyVars::default(), refused: None, ..partly };
    assert_eq!(row(&unnamed).count, Some(3.0));
}

#[test]
fn holds_a_game_while_the_drivers_cache_is_off_or_its_folder_cant_be_reached() {
    let cannot = |reason| with(|g| (g.supported, g.reason) = (false, Some(reason)));
    let cache_off = ShaderRowStatus::told(Warn, "shaders.status.cacheOff", "shaders.status.cacheOffDetail");
    assert_eq!(row(&cannot(Reason::CacheOff)), cache_off);
    assert_eq!(brief(&row(&cannot(Reason::CacheMissing))), (Bad, "cacheMissing", "", ""));
}

#[test]
fn says_when_the_driver_lost_a_compiled_games_cache_and_asks_to_raise_a_limit_it_cant_fit_in() {
    let gone = with(|g| {
        (g.status, g.why, g.pending, g.compiled) = (Code::Stale, Some(Why::CacheGone), 80.0, 0.0);
        (g.last_compile_ms, g.cache_verdict) = (Some(5.0), Some(Verdict::Gone));
    });
    let s = row(&gone);
    assert_eq!(brief(&s), (Warn, "needsCompiling", "why.cacheGone", "whyLong.cacheGone"));
    assert_eq!((s.count, s.note), (Some(80.0), None));
    let part =
        ShaderGameStatus { why: Some(Why::CachePartlyGone), cache_verdict: Some(Verdict::PartGone), ..gone.clone() };
    assert_eq!(short(row(&part).detail), "why.cachePartlyGone");
    assert_eq!(row(&ShaderGameStatus { coverage: Coverage::Partial, ..gone }).note, Some("shaders.status.partial"));
    let too_big = with(|g| (g.why, g.last_compile_ms) = (Some(Why::TooBig), Some(5.0)));
    let too_big = ShaderGameStatus { cache_verdict: Some(Verdict::OverLimit), ..too_big };
    assert_eq!(brief(&row(&too_big)), (Warn, "overLimit", "overLimitDetail", "whyLong.tooBig"));
    assert_eq!(label(row(&ShaderGameStatus { pending: 3.0, ..too_big.clone() })), "overLimit");
    assert_eq!(label(row(&ShaderGameStatus { enabled: false, ..too_big })), "off");
}

#[test]
fn counts_what_the_driver_holds_in_a_row_or_the_running_compiles_progress() {
    let partly = with(|g| (g.items, g.compiled, g.pending, g.refused) = (80.0, 40.0, 30.0, Some(10.0)));
    assert_eq!(row_counts(&partly, None), RowCounts { done: 40.0, total: 80.0 });
    assert_eq!(percent_of(row_counts(&partly, None).done, 80.0).floor(), 50.0);
    let almost = with(|g| (g.items, g.compiled) = (1000.0, 999.0));
    assert_eq!(percent_of(row_counts(&almost, None).done, 1000.0).floor(), 99.0);
    let running = jobbed(|j| (j.done, j.total) = (5.0, 30.0));
    assert_eq!(row_counts(&partly, Some(&running)), RowCounts { done: 5.0, total: 30.0 });
    let scanning = ShaderJob { phase: Phase::Scanning, ..running };
    assert_eq!(row_counts(&partly, Some(&scanning)), RowCounts { done: 40.0, total: 80.0 });
    assert_eq!(row_counts(&with(|g| (g.items, g.compiled) = (0.0, 0.0)), None), RowCounts { done: 0.0, total: 0.0 });
}

#[test]
fn pipelines_this_gpu_cant_build_leave_the_total_so_a_complete_compile_reads_a_hundred_percent() {
    let complete = with(|g| (g.items, g.compiled, g.unsupported) = (10.0, 9.0, 1.0));
    assert_eq!(row_counts(&complete, None), RowCounts { done: 9.0, total: 9.0 });
    assert_eq!(percent_of(row_counts(&complete, None).done, 9.0), 100.0);
    let refused = with(|g| (g.items, g.compiled, g.unsupported, g.refused) = (10.0, 8.0, 1.0, Some(1.0)));
    assert_eq!(row_counts(&refused, None), RowCounts { done: 8.0, total: 9.0 }, "a refusal still shows");
    let none_left = with(|g| (g.items, g.compiled, g.unsupported) = (3.0, 0.0, 3.0));
    assert_eq!(row_counts(&none_left, None), RowCounts { done: 0.0, total: 0.0 });
}

#[test]
fn notes_partial_coverage_a_recorded_only_plan_and_amds_vertex_shaders() {
    let partial = |pending, items| with(|g| (g.coverage, g.pending, g.items) = (Coverage::Partial, pending, items));
    assert_eq!(row(&partial(3.0, 80.0)).note, Some("shaders.status.partial"));
    assert_eq!(row(&partial(0.0, 0.0)).note, Some("shaders.status.partial"));
    assert_eq!(row(&with(|g| g.pending = 3.0)).note, None);
    let recorded_only = with(|g| g.recorded_only = true);
    let recorded_note = Some("shaders.status.recordedOnly");
    assert_eq!(row(&ShaderGameStatus { coverage: Coverage::Partial, ..recorded_only.clone() }).note, recorded_note);
    assert_eq!(row(&ShaderGameStatus { pending: 3.0, ..recorded_only.clone() }).note, recorded_note);
    assert_ne!(t("shaders.status.recordedOnly"), "shaders.status.recordedOnly");
    let amd = Some("shaders.status.amdPartial");
    assert_eq!(on(&game(), Vendor::Amd).note, amd);
    assert_eq!(on(&with(|g| (g.pending, g.status) = (3.0, Code::Ready)), Vendor::Amd).note, amd);
    assert_eq!(on(&game(), Vendor::Nvidia).note, None);
    assert_eq!(on(&with(|g| g.api = "dx12".into()), Vendor::Amd).note, None);
    assert_eq!(on(&partial(0.0, 80.0), Vendor::Amd).note, Some("shaders.status.partial"));
    assert_eq!(on(&recorded_only, Vendor::Amd).note, recorded_note);
    assert_ne!(t("shaders.status.amdPartial"), "shaders.status.amdPartial");
}

// ------------ What A Game Can Do ------------

#[test]
fn compiles_only_when_supported_switched_on_and_the_master_switch_is_on() {
    assert!(can_compile(&game(), true));
    assert!(!can_compile(&with(|g| g.enabled = false), true));
    assert!(!can_compile(&with(|g| g.supported = false), true));
    let needs_recording = with(|g| (g.supported, g.reason, g.pending) = (false, Some(Reason::NeedsRecording), 4.0));
    assert!(!can_compile(&needs_recording, true) && !is_ready(&needs_recording, true));
    assert!(!can_compile(&game(), false));
    assert!(!is_ready(&with(|g| (g.ready, g.pending) = (true, 2.0)), false));
    assert_eq!(label(off(&with(|g| g.pending = 2.0))), "off");
}

#[test]
fn is_ready_exactly_when_the_backend_says_so() {
    assert!(is_ready(&with(|g| (g.ready, g.pending) = (true, 1.0)), true));
    assert!(is_ready(&with(|g| (g.ready, g.items, g.pending) = (true, 0.0, 0.0)), true));
    assert!(!is_ready(&with(|g| (g.ready, g.pending) = (false, 3.0)), true));
}

#[test]
fn words_a_partial_game_for_whether_recording_is_on_or_can_be_turned_on() {
    let note = |status, scan| PartialNote { status, scan };
    let recording = note("shaders.status.partialRecording", "shaders.scan.partialRecording");
    assert_eq!(partial_note(&with(|g| g.record_enabled = true)), recording);
    assert_eq!(partial_note(&game()), note("shaders.status.partial", "shaders.scan.partial"));
    assert_eq!(
        partial_note(&with(|g| g.recordable = false)),
        note("shaders.status.partial", "shaders.scan.partialOnly")
    );
    let on = with(|g| (g.coverage, g.pending, g.record_enabled) = (Coverage::Partial, 3.0, true));
    assert_eq!(row(&on).note, Some("shaders.status.partialRecording"));
}

#[test]
fn notes_mods_only_while_they_are_on() {
    assert_eq!(mods_note(&game()), None);
    assert_eq!(mods_note(&with(|g| g.mods_active = true)), Some("shaders.games.modsNote"));
}

#[test]
fn counts_a_ready_game_as_addable_unless_it_is_already_queued() {
    let ready = |id: &str| with(|g| (g.game_id, g.ready) = (id.into(), true));
    let games = [ready("a"), ready("c"), with(|g| g.game_id = "d".into())];
    assert_eq!(names(&addable_games(&games, &ShaderQueueState::default(), true)), ["a", "c"]);
    assert_eq!(names(&addable_games(&games, &queue(vec![item("c")]), true)), ["a"]);
    assert!(addable_games(&games, &ShaderQueueState::default(), false).is_empty());
    assert_eq!(queue_entry(&queue(vec![item("c")]), "c").map(|e| e.position), Some(1));
}

// ------------ Sections ------------

const NAMES: [(&str, &str); 4] = [("a", "Alpha"), ("b", "Bravo"), ("c", "Charlie"), ("d", "Delta")];

fn name_of(id: &str) -> String {
    NAMES.iter().find(|(at, _)| *at == id).map_or_else(String::new, |(_, name)| name.to_string())
}

#[test]
fn puts_games_that_are_ready_first_then_the_rest_with_switched_off_games_last() {
    let games = [
        with(|g| (g.game_id, g.enabled) = ("d".into(), false)),
        with(|g| g.game_id = "c".into()),
        with(|g| (g.game_id, g.ready, g.pending) = ("b".into(), true, 2.0)),
        with(|g| (g.game_id, g.ready, g.items) = ("a".into(), true, 0.0)),
    ];
    let sections = section_games(&games, name_of, true);
    assert_eq!(names(&sections.ready), ["a", "b"]);
    assert_eq!(names(&sections.other), ["c", "d"]);
    assert!(section_games(&games, name_of, false).ready.is_empty());
}

// ------------ Finished Notes And Notices ------------

fn finished(outcome: Outcome, code: Option<&str>) -> ShaderFinishedItem {
    ShaderFinishedItem {
        game_id: "a".into(),
        outcome,
        code: code.map(str::to_string),
        kind: Some(Kind::Compile),
        source: Some(Source::Manual),
        at_ms: 1.0,
        ..ShaderFinishedItem::default()
    }
}

#[test]
fn explains_each_outcome_from_its_code_never_from_english_the_backend_wrote() {
    assert_eq!(finished_note(&finished(Outcome::Done, None)).key, "shaders.finished.done");
    assert_eq!(finished_note(&finished(Outcome::Nothing, None)).key, "shaders.finished.nothing");
    let unsupported = |code| finished_note(&finished(Outcome::Unsupported, Some(code))).key;
    for code in ["needsRecording", "notDirectX", "gpu", "cacheOff", "cacheMissing"] {
        assert_eq!(unsupported(code), format!("shaders.finished.{code}"));
    }
    assert_eq!(unsupported("somethingNew"), "shaders.finished.unsupported");
    assert_eq!(unsupported("game"), "shaders.finished.unsupported");
}

#[test]
fn translates_every_failure_code_and_falls_back_for_an_unknown_or_old_one() {
    assert_eq!(ShaderFailureCode::ALL.len(), 20);
    for code in ShaderFailureCode::ALL.iter().map(|code| code.as_str()) {
        let key = format!("shaders.failure.{code}");
        assert_eq!(finished_note(&finished(Outcome::Failed, Some(code))), FinishedNote::plain(failure_key(Some(code))));
        assert_eq!(failure_key(Some(code)), key);
        assert_ne!(t(failure_key(Some(code))), key);
    }
    let english = finished(Outcome::Failed, Some("the shader compiler closed partway"));
    assert_eq!(finished_note(&english).key, "shaders.failure.other");
    assert_eq!(finished_note(&finished(Outcome::Failed, None)).key, "shaders.failure.other");
}

#[test]
fn counts_a_scan_the_way_the_details_do() {
    let scanned =
        |scan| ShaderFinishedItem { scan: Some(scan), kind: Some(Kind::Scan), ..finished(Outcome::Scanned, None) };
    let found = ShaderFinishedScan { files: 10.0, with_shaders: 2.0, blobs: 759.0, unreadable: 3.0 };
    let mut vars = counted_vars(759.0, "759");
    vars.extend([("withShaders", Arg::Text("2".into())), ("files", Arg::Text("10".into()))]);
    assert_eq!(finished_note(&scanned(found)), FinishedNote { key: "shaders.scan.found", vars });
    let unreadable = ShaderFinishedScan { files: 3400.0, with_shaders: 0.0, blobs: 0.0, unreadable: 3000.0 };
    assert_eq!(finished_note(&scanned(unreadable)).key, "shaders.scan.nothingUnreadable");
    let plain = ShaderFinishedScan { files: 40.0, ..ShaderFinishedScan::default() };
    assert_eq!(finished_note(&scanned(plain)).key, "shaders.scan.nothingFound");
    let worded = finished(Outcome::Scanned, Some("759 shaders in 2 of 10 files"));
    assert_eq!(finished_note(&worded).key, "shaders.finished.scanned");
}

#[test]
fn says_how_far_a_stopped_compile_got_and_what_a_done_one_left_out() {
    let stopped = ShaderFinishedItem { done: 300.0, total: 900.0, ..finished(Outcome::Stopped, None) };
    let vars = vec![("done", Arg::Text("300".into())), ("total", Arg::Text("900".into()))];
    assert_eq!(finished_note(&stopped), FinishedNote { key: "shaders.finished.stoppedAt", vars });
    assert_eq!(finished_note(&finished(Outcome::Stopped, None)).key, "shaders.finished.stopped");
    let skipped = ShaderFinishedItem { refused: 3.0, skipped: 2.0, ..finished(Outcome::Done, None) };
    let five = FinishedNote { key: "shaders.finished.doneSkipped", vars: counted_vars(5.0, "5") };
    assert_eq!(finished_note(&skipped), five);
    let refused = ShaderFinishedItem { refused: 4.0, done: 6.0, ..finished(Outcome::Nothing, None) };
    assert_eq!(finished_note(&refused).key, "shaders.finished.onlyRefused");
}

const NOW: f64 = 100_000.0;

fn fresh(outcome: Outcome, source: Source) -> ShaderFinishedItem {
    ShaderFinishedItem { source: Some(source), at_ms: NOW, ..finished(outcome, None) }
}

#[test]
fn notifies_only_fresh_failures_and_unsupported_games_the_person_asked_for() {
    let failed = ShaderFinishedItem { code: Some("device".into()), ..fresh(Outcome::Failed, Source::Manual) };
    assert_eq!(finished_notice(&failed, NOW), Some(FinishedNotice::Failed));
    assert_eq!(finished_notice(&fresh(Outcome::Failed, Source::Now), NOW), Some(FinishedNotice::Failed));
    assert_eq!(finished_notice(&fresh(Outcome::Unsupported, Source::Manual), NOW), Some(FinishedNotice::Unsupported));
    assert_eq!(finished_notice(&fresh(Outcome::Failed, Source::Background), NOW), None);
    assert_eq!(finished_notice(&fresh(Outcome::Unsupported, Source::Background), NOW), None);
    assert_eq!(finished_notice(&fresh(Outcome::Done, Source::Manual), NOW), None);
    assert_eq!(finished_notice(&fresh(Outcome::Stopped, Source::Manual), NOW), None);
    let old =
        ShaderFinishedItem { at_ms: NOW - SHADER_NOTICE_MAX_AGE_MS - 1.0, ..fresh(Outcome::Failed, Source::Manual) };
    assert_eq!(finished_notice(&old, NOW), None);
}

#[test]
fn warns_that_the_compile_before_a_launch_failed_also_one_the_launch_took_over_from_the_background() {
    let crashed = ShaderFinishedItem { code: Some("compilerCrashed".into()), ..fresh(Outcome::Failed, Source::Now) };
    let launch = ShaderFinishedItem { prelaunch: true, ..crashed };
    assert_eq!(finished_notice(&launch, NOW), Some(FinishedNotice::Prelaunch));
    let taken_over = ShaderFinishedItem { prelaunch: true, ..fresh(Outcome::Failed, Source::Background) };
    assert_eq!(finished_notice(&taken_over, NOW), Some(FinishedNotice::Prelaunch));
    let old = ShaderFinishedItem { at_ms: NOW - SHADER_NOTICE_MAX_AGE_MS - 1.0, ..taken_over };
    assert_eq!(finished_notice(&old, NOW), None);
    let empty = ShaderFinishedItem { code: Some("nothingToCompile".into()), ..old };
    assert_eq!(finished_notice(&ShaderFinishedItem { at_ms: NOW, ..empty }, NOW), None, "nothing went wrong");
}

// ------------ Small Helpers ------------

#[test]
fn formats_a_time_as_seconds_minutes_or_hours_and_minutes() {
    assert_eq!(fmt_secs(45.0), "45 s");
    assert_eq!(fmt_secs(59.6), "1 min");
    assert_eq!(fmt_secs(8.0 * 60.0), "8 min");
    assert_eq!(fmt_secs(2.0 * 3600.0 + 5.0 * 60.0), "2 h 5 min");
    assert_eq!(fmt_secs(3.0 * 3600.0), "3 h");
    assert_eq!(fmt_secs(f64::NAN), "");
    assert_eq!(fmt_secs(0.0), "");
}

#[test]
fn writes_a_big_percent_with_one_decimal_in_the_readers_format() {
    assert_eq!(fmt_percent(45.25), format!("{}%", fmt_number(45.3, 1, 1)));
    assert_eq!(fmt_percent(100.0), format!("{}%", fmt_number(100.0, 1, 1)));
    assert!(fmt_percent(100.0).ends_with("0%") && fmt_percent(100.0).starts_with("100"));
}

#[test]
fn names_a_game_the_way_the_game_list_does() {
    assert_eq!(shader_game_name("bd2"), game_list::game(GameId::Bd2).name);
    assert_eq!(shader_game_name("unknownGame"), "unknownGame");
    assert_eq!((api_label("vulkan"), api_label("metal")), (Some("Vulkan"), None));
}

#[test]
fn reads_the_three_background_modes_treats_anything_else_as_when_idle_and_keeps_an_old_off_off() {
    let (ask, idle, off) = (ShaderBackground::Ask, ShaderBackground::Idle, ShaderBackground::Off);
    for (value, mode) in
        [(Some("ask"), ask), (Some("off"), off), (Some("idle"), idle), (Some("true"), idle), (None, idle)]
    {
        assert_eq!(background_mode_of(value), mode, "{value:?}");
    }
    assert_eq!(background_mode_of(Some("false")), off);
}

#[test]
fn offers_each_mode_settings_default_among_its_choices() {
    let shaders = SETTINGS_SECTIONS.iter().find(|s| s.category == SettingsCategory::Shaders).map(|s| s.settings);
    assert!(shaders.unwrap_or_default().is_empty(), "every shader option is on the Shaders page");
    assert!(default_value("shaderBeforeLaunch").is_some_and(|mode| BEFORE_LAUNCH_MODES.contains(&mode)));
    let background = default_value("shaderBackground");
    assert!(BACKGROUND_MODES.iter().any(|mode| Some(mode.as_str()) == background));
}

#[test]
fn every_key_a_row_can_show_is_in_the_strings() {
    let mut keys = Vec::new();
    for why in ShaderWhy::ALL {
        keys.extend(stale_key(*why));
        keys.extend(long_key(*why));
    }
    for waiting in ShaderWaitingFor::ALL {
        keys.push(waiting_detail(*waiting, "shaders.status.pressStart", "shaders.status.scheduledIdle"));
    }
    for code in ShaderFailureCode::ALL {
        keys.push(failure_key(Some(code.as_str())));
    }
    for key in keys {
        assert!(has(key), "{key}");
    }
}
