// ------------ Choosing The Direct3D 12 Runtime And The Graphics Card ------------
// A game's own Agility runtime is tried first and, if no device can be made on it, the compile runs again on the system
// runtime; a card not found (a driver update gives it a new LUID) fails as changed, and the service finds it again.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use peebify_helpers::shaders::warm_states::{self, ADAPTER_MISSING_EXIT, AGILITY_FAILED_EXIT, COMMIT_UNSEEN_EXIT};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::backend::system::process_utils;
use super::super::compile::SHOW_AFTER_SECS;
use super::super::guard::WarmPid;
use super::super::holders::{self, Sampler};
use super::super::outcome::{Code, Failure};
use super::super::speed;
use super::super::stage;
use super::super::status::Counts;
use super::super::{Phase, ShaderService};
use super::{
    ags_args, classify, done_note, durable, exit_action, exit_code, exit_limit, exit_wait, hand_off, line_of, log_exit,
    parse_done, priority, priority_class, progress_of, read_states, read_tail, save_log, set_event, start_note,
    tail_lines, wait_exit, Checkpoint, Done, Ended, Exit, Warm, WarmEnd, WarmLog, ADAPTER_CHANGED, CHECKPOINT_EVERY,
    EXIT_LIMIT, HELD, HELD_OUTPUT, LINE_WAIT, RUNTIME_FAILED, STALLED, STALL_END_SECS, UNREAD, YIELD_CHECK,
};

enum Attempt {
    Done(WarmEnd),
    AgilityFailed,
    AdapterMissing,
}

// Tells whether the game's own Direct3D 12 runtime failed to make a device, so the run goes again.
pub(super) fn agility_failed(sdk_version: u32, done_missing: bool, exit: Option<u32>) -> bool {
    sdk_version > 0 && done_missing && exit == Some(AGILITY_FAILED_EXIT)
}

// Tells whether the compiler exited because it couldn't find the chosen graphics card.
pub(super) fn adapter_missing(done_missing: bool, exit: Option<u32>) -> bool {
    done_missing && exit == Some(ADAPTER_MISSING_EXIT)
}

// Runs the compile on the game's own runtime first, then on the system one when no device can be made.
pub(super) async fn run_warm(
    service: &ShaderService,
    run: &Warm<'_>,
    stop_event: &str,
    checkpoint: Checkpoint<'_>,
) -> Result<WarmEnd, Failure> {
    match attempt(service, run, stop_event, &mut *checkpoint, run.sdk_version).await? {
        Attempt::Done(end) => return Ok(end),
        Attempt::AdapterMissing => return Err(adapter_lost(run.game_id)),
        Attempt::AgilityFailed => {}
    }
    log::warn!(
        "shaders: {}: the game's own Direct3D 12 runtime couldn't create a device, so the compile runs again on the \
         system runtime",
        run.game_id
    );
    match attempt(service, run, stop_event, checkpoint, 0).await? {
        Attempt::Done(end) => Ok(end),
        Attempt::AdapterMissing => Err(adapter_lost(run.game_id)),
        Attempt::AgilityFailed => Err(Failure::new(Code::Device, RUNTIME_FAILED)),
    }
}

// Logs that the chosen graphics card was not found and returns the changed card failure.
fn adapter_lost(game_id: &str) -> Failure {
    log::warn!("shaders: {game_id}: the compiler didn't find the graphics card Peebify chose, so it compiled nothing");
    Failure::new(Code::Device, ADAPTER_CHANGED)
}

// Starts the compiler once, follows its output until it ends or is closed, and returns how it ended.
async fn attempt(
    service: &ShaderService,
    run: &Warm<'_>,
    stop_event: &str,
    checkpoint: Checkpoint<'_>,
    sdk_version: u32,
) -> Result<Attempt, Failure> {
    let (vendor, device, subsystem) = run.target.gpu.ids;
    let priority = priority(run.prelaunch, run.background);
    let mut cmd = tokio::process::Command::new(run.staged);
    cmd.arg("--pack")
        .arg(run.pack)
        .arg("--states")
        .arg(run.states)
        .args(["--stop-event", stop_event])
        .args(["--adapter", &format!("{:x}", run.target.gpu.luid)])
        .args(["--adapter-id", &format!("{vendor:x}:{device:x}:{subsystem:x}")])
        .args(["--parent", &std::process::id().to_string()])
        .args(["--priority", priority])
        .args(["--threads", &run.threads.to_string()])
        .args(["--memory-mb", &run.memory_mb.to_string()])
        .args(["--sdk-version", &sdk_version.to_string()])
        .args(["--hung-ms", &run.hung_ms.to_string()])
        .args(ags_args(run.target.ags.as_ref()))
        .current_dir(run.staged.parent().unwrap_or(Path::new(".")))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .creation_flags(process_utils::CREATE_NO_WINDOW | priority_class(priority));
    if run.isolate > 0 {
        cmd.args(["--isolate", &run.isolate.to_string()]);
    }
    if let Some(order) = run.order {
        cmd.arg("--order").arg(order);
    }
    if run.eased < run.threads {
        cmd.args(["--eased", &run.eased.to_string()]);
    }
    if speed::no_flush(&run.target.gpu, &run.target.api) {
        cmd.arg("--no-flush");
    }
    let since_ms = crate::backend::now_ms();
    let mut child = cmd
        .spawn()
        .map_err(|e| Failure::new(Code::CompilerStart, format!("could not start the shader compiler: {e}")))?;
    if let Some(handle) = child.raw_handle() {
        process_utils::bind_to_launcher(handle);
    }
    let pid = child.id();
    let _warm = WarmPid::new(service, pid);
    let mut sampler: Option<Sampler> = None;
    let silent = || Failure::new(Code::CompilerSilent, "no output from the shader compiler");
    let stdout = child.stdout.take().ok_or_else(silent)?;
    service.bind_process(child.raw_handle().map(|handle| handle as usize));
    let log = Arc::new(Mutex::new(WarmLog::default()));
    let tail = child.stderr.take().map(|stderr| read_tail(stderr, Arc::clone(&log)));
    let (mut stdout, mut raw) = (BufReader::new(stdout), Vec::new());
    let mut finished: Option<Done> = None;
    let mut error: Option<String> = None;
    let mut started = None::<Instant>;
    let (mut stop_at, mut done_at) = (None::<Instant>, None::<Instant>);
    let (mut stuck, mut shown, mut settling, mut stalled, mut heard) = (false, false, false, false, false);
    let (mut yield_checked, mut saved_at) = (Instant::now(), Instant::now());
    let (mut exited_at, mut limit, mut unread, mut killed) = (None::<Instant>, EXIT_LIMIT, false, false);
    let (mut marking, mut written, mut hurried) = (false, 0, false);
    loop {
        if yield_checked.elapsed() >= YIELD_CHECK {
            yield_checked = Instant::now();
            service.tick();
        }
        if saved_at.elapsed() >= CHECKPOINT_EVERY {
            saved_at = Instant::now();
            tokio::task::block_in_place(|| {
                if let Some(states) = pid.and_then(|pid| warm_states::read(run.states, pid, run.items)) {
                    checkpoint(&states, durable(marking, written));
                }
            });
        }
        let now = Instant::now();
        if service.cancel_requested() {
            stop_at.get_or_insert(now);
        }
        if let Exit::Kill(why) = exit_action(stop_at, done_at, now, limit) {
            log::warn!("shaders: {}: {why}", run.game_id);
            let _ = child.start_kill();
            (stuck, killed) = (done_at.is_none(), true);
            break;
        }
        if exited_at.is_none() && matches!(child.try_wait(), Ok(Some(_))) {
            exited_at = Some(now);
        }
        if exited_at.is_some_and(|at| now.saturating_duration_since(at) > HELD_OUTPUT) {
            log::warn!("shaders: {}: {HELD}", run.game_id);
            break;
        }
        if done_at.is_none() && stop_at.is_none() && service.stalled_secs().is_some_and(|s| s >= STALL_END_SECS) {
            log::warn!("shaders: {}: {STALLED}", run.game_id);
            let _ = child.start_kill();
            (stuck, stalled, killed) = (true, true, true);
            break;
        }
        if let (Some(at), Some(_), None) = (done_at, stop_at, exited_at) {
            if let Some(done) = finished.take() {
                let states = read_states(run.states, pid, run.items);
                let keys = holders::sampled(sampler.take()).await;
                hand_off(service, run, child, (at, limit), (tail, log), &keys);
                return Ok(Attempt::Done(done.end(None, states, true, keys, durable(marking, written))));
            }
        }
        if marking && done_at.is_some() && stop_at.is_none() && !hurried {
            hurried = service.hurry_for_launch(run.game_id);
        }
        if !shown && settling && done_at.is_some_and(|at| at.elapsed().as_secs_f64() >= SHOW_AFTER_SECS) {
            shown = service.show_finishing(run.game_id);
        }
        let line = match tokio::time::timeout(LINE_WAIT, stdout.read_until(b'\n', &mut raw)).await {
            Ok(Ok(0)) if raw.is_empty() => break,
            Ok(Ok(_)) => line_of(&std::mem::take(&mut raw)),
            Ok(Err(e)) => {
                if !std::mem::replace(&mut unread, true) {
                    log::warn!("shaders: {}: {UNREAD} ({e})", run.game_id);
                }
                tokio::time::sleep(LINE_WAIT).await;
                continue;
            }
            Err(_) => continue,
        };
        heard = true;
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let num = |k: &str| event.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let done_so_far = |event: &Value| run.before + event.get("done").and_then(Value::as_u64).unwrap_or(0) as usize;
        match event.get("event").and_then(Value::as_str) {
            Some("start") => {
                log::info!("shaders: {}: {}", run.game_id, start_note(&event, run.isolate));
                started = Some(Instant::now());
                marking = run.target.saves_behind() && event.get("marking") == Some(&Value::Bool(true));
                service.progress(Phase::Compiling, run.before, run.total, 0.0);
            }
            Some("written") => {
                let at = event.get("at").and_then(Value::as_u64).unwrap_or(0) as usize;
                written = written.max(at.min(run.items));
            }
            Some("progress") => {
                if sampler.is_none() {
                    let vendor = run.target.gpu.vendor;
                    let api = run.target.api.as_str();
                    sampler = pid.and_then(|pid| Sampler::start(vendor, api, pid, &run.known_keys, since_ms));
                }
                service.report(progress_of(&event, run.before, run.total))
            }
            Some("note") => {
                log::warn!("shaders: {}: {}", run.game_id, event["message"].as_str().unwrap_or_default());
            }
            Some("memory") => {
                log::info!("shaders: {}: {}", run.game_id, event["message"].as_str().unwrap_or_default());
            }
            Some("done") => {
                let done = parse_done(&event);
                let note = done_note(&done, num("total") as usize);
                log::info!("shaders: {}: {note}", run.game_id);
                log.lock().push(&note);
                done_at = Some(Instant::now());
                limit = exit_limit(done.reported.hung);
                service.bind_process(None);
                settling = matches!(done.ended, Ended::Complete | Ended::Stopped);
                if settling && !service.cancel_requested() {
                    service.progress(Phase::Finishing, done_so_far(&event), run.total, 0.0);
                }
                finished = Some(done);
            }
            Some("error") => {
                error = event["message"].as_str().map(str::to_string);
                log.lock().push(&format!("error: {}", error.as_deref().unwrap_or_default()));
            }
            _ => {}
        }
    }
    service.bind_process(None);
    let keys = holders::sampled(sampler.take()).await;
    let (left, why) = exit_wait(stop_at, done_at, Instant::now(), limit);
    let (status, late) = match killed {
        true => (child.wait().await.ok(), false),
        false => wait_exit(&mut child, left).await,
    };
    if late {
        log::warn!("shaders: {}: {why}", run.game_id);
        stuck |= done_at.is_none() && stop_at.is_some();
    }
    let exit = exit_code(status);
    let failed = !exit_fine(exit) || finished.is_none();
    let rerun = agility_failed(sdk_version, finished.is_none(), exit);
    let lines = tail_lines(tail).await;
    save_log(&run.target.dir, run.game_id, &log, exit, failed && !rerun);
    if rerun {
        return Ok(Attempt::AgilityFailed);
    }
    if adapter_missing(finished.is_none(), exit) {
        return Ok(Attempt::AdapterMissing);
    }
    let states = read_states(run.states, pid, run.items);
    let (ended, message) = match stalled {
        true => (Ended::Failed, Some(Failure::new(Code::DriverHung, STALLED))),
        false if !heard && !stuck => (Ended::Failed, Some(stage::start_failure(&run.target.exe_name))),
        false => classify(finished.as_ref().map(|d| d.ended), error, stuck, exit),
    };
    if failed {
        log_exit(run.game_id, exit, &lines);
    }
    let ran_for = |at: Instant| stop_at.unwrap_or_else(Instant::now).saturating_duration_since(at).as_secs_f64();
    let durable = durable(marking, written);
    Ok(Attempt::Done(match finished {
        Some(done) => done.end(message, states, false, keys, durable),
        None => WarmEnd {
            reported: Counts::default(),
            seconds: started.map_or(0.0, ran_for),
            ended,
            error: message,
            flushing: false,
            noflush: false,
            states,
            top: Vec::new(),
            first: Vec::new(),
            keys,
            durable,
        },
    }))
}

impl ShaderService {
    // Signals the compiler to stop waiting for the driver's save when its game is launching.
    fn hurry_for_launch(&self, game_id: &str) -> bool {
        let inner = self.inner.lock();
        let active = inner.active.as_ref().filter(|active| active.game_id == game_id);
        let waits = inner.launching.contains_key(game_id);
        let Some(event) = active.and_then(|active| active.stop_event).filter(|_| waits) else {
            return false;
        };
        log::info!("shaders: {game_id} is launching, so its compiler stops waiting for the driver to save its cache");
        set_event(event);
        true
    }
}

// Tells whether the compiler exit code counts as a clean exit.
pub(super) fn exit_fine(exit: Option<u32>) -> bool {
    matches!(exit, Some(0)) || exit == Some(COMMIT_UNSEEN_EXIT)
}
