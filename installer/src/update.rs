// ------------ Launcher Self-Update ------------
// /UPDATE swaps the new version in and reopens the launcher, and /STAGE unpacks one ahead of time. The launcher only
// runs a setup it downloaded and checked against the release signature, so setup downloads nothing itself.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::consts;
use crate::ilog::ilog;
use crate::install::{self, InstallManifest};
use crate::msg::{self, status, Cancel, EngineError, EventSink};
use crate::payload::Payload;
use crate::swap::{collision_message, foreign_collisions, replaceable_names, restore_backup, roll_back_swap, swap};
use crate::ui::splash;
use crate::{exit, flag, paths, value_of, win};

pub type EngineWork = Box<dyn FnOnce(&EventSink) -> Result<(), EngineError> + Send>;

// Runs the update once it holds the single setup instance, reopening the launcher if another setup runs.
pub fn main(args: &[String], silent: bool) -> i32 {
    let Some(_instance) = win::claim_single_instance() else {
        ilog!("another copy of setup is already running");
        reopen_after_other_setup(args);
        return exit::ALREADY_RUNNING;
    };
    update_main(args, silent)
}

// Waits up to the timeout for the single setup instance, giving nothing back if it stays taken.
fn wait_for_single_instance(timeout: Duration) -> Option<win::SingleInstance> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(instance) = win::claim_single_instance() {
            return Some(instance);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

// Reopens the unchanged launcher after a failed update unless asked not to or it already runs.
fn reopen_untouched_launcher(args: &[String]) {
    if flag(args, "no-relaunch") {
        return;
    }
    if let Some(pid) = value_of(args, "pid").and_then(|v| v.parse::<u32>().ok()) {
        win::wait_for_pid_exit(pid, Duration::from_secs(20));
    }
    if !win::pids_by_exe_name(consts::MAIN_BINARY).is_empty() {
        ilog!("update: the launcher is already running again");
        return;
    }
    let Some(dir) = value_of(args, "install-dir").map(PathBuf::from).or_else(win::registered_install_location) else {
        ilog!("update: no install folder to reopen the launcher from");
        return;
    };
    ilog!("update: reopening the launcher from {}", dir.display());
    if let Err(e) = install::launch_app(&dir, consts::MAIN_BINARY) {
        ilog!("update: relaunch failed: {e}");
    }
}

// Waits for the other setup to finish, then reopens the launcher if it is not running.
fn reopen_after_other_setup(args: &[String]) {
    if flag(args, "no-relaunch") {
        return;
    }
    let waited = wait_for_single_instance(Duration::from_secs(10 * 60));
    ilog!(
        "update: {}",
        if waited.is_some() {
            "the other setup finished"
        } else {
            "the other setup is still running, no longer waiting"
        }
    );
    drop(waited);
    reopen_untouched_launcher(args);
}

// Applies the bundled update with the splash or headless, then relaunches the launcher.
fn update_main(args: &[String], headless: bool) -> i32 {
    let payload = match crate::require_payload() {
        Ok(p) => p,
        Err(e) => {
            ilog!("update: {e}");
            if !headless {
                win::message_box_error("Peebify Launcher Update", &e);
            }
            reopen_untouched_launcher(args);
            return exit::PAYLOAD_CORRUPT;
        }
    };
    let relaunch_slot: RelaunchSlot = Default::default();
    let job = UpdateJob::new(args, relaunch_slot.clone());
    let Some(target_dir) = job.target_dir.clone() else {
        ilog!("update: no install folder was given and none is registered");
        if !headless {
            win::message_box_error(
                "Peebify Launcher Update",
                "Setup could not find the Peebify Launcher install to update.",
            );
        }
        return exit::BAD_USAGE;
    };
    let installed_version = InstallManifest::load(&target_dir).ok().map(|manifest| manifest.version);
    let relaunch = job.relaunch;
    let work: EngineWork = {
        let payload = payload.clone();
        Box::new(move |sink| perform_update(&payload, &job, &target_dir, &Cancel::default(), sink))
    };

    let spec = || splash::SplashSpec::update(&payload.manifest.version, installed_version.as_deref(), relaunch);
    let reopen: splash::Reopen = {
        let slot = relaunch_slot.clone();
        let binary = payload.manifest.main_binary.clone();
        Box::new(move || relaunch_from_slot(&slot, &binary))
    };
    let code = run_work(headless, "headless update", spec, work, reopen);

    relaunch_from_slot(&relaunch_slot, &payload.manifest.main_binary);
    code
}

// Runs the update work headless through the log or behind the splash window, returning its exit code.
fn run_work(
    headless: bool,
    label: &str,
    spec: impl FnOnce() -> splash::SplashSpec,
    work: EngineWork,
    reopen: splash::Reopen,
) -> i32 {
    if headless {
        return crate::engine_exit_code(work(&msg::log_sink()), label);
    }
    match splash::run(spec(), work, reopen) {
        Ok(code) => code,
        Err(e) => {
            win::message_box_error("Peebify Launcher Update", &format!("UI error: {e}"));
            exit::FAILED
        }
    }
}

struct UpdateJob {
    target_dir: Option<PathBuf>,
    wait_pid: Option<u32>,
    relaunch: bool,
    relaunch_slot: RelaunchSlot,
}

impl UpdateJob {
    // Reads the install folder, launcher pid and relaunch choice from the command line.
    fn new(args: &[String], relaunch_slot: RelaunchSlot) -> Self {
        Self {
            target_dir: value_of(args, "install-dir").map(PathBuf::from).or_else(win::registered_install_location),
            wait_pid: value_of(args, "pid").and_then(|v| v.parse::<u32>().ok()),
            relaunch: !flag(args, "no-relaunch"),
            relaunch_slot,
        }
    }
}

// Starts the launcher from the folder left in the relaunch slot, once, and tells whether it started.
fn relaunch_from_slot(slot: &RelaunchSlot, main_binary: &str) -> bool {
    let Some(dir) = slot.lock().ok().and_then(|mut slot| slot.take()) else {
        return false;
    };
    ilog!("update: relaunching launcher from {}", dir.display());
    match install::launch_app(&dir, main_binary) {
        Ok(()) => true,
        Err(e) => {
            ilog!("update: relaunch failed: {e}");
            false
        }
    }
}

// ------------ Update Steps ------------
// The steps an update runs, each with a share of the bar weighted by what it usually costs (closing the launcher and
// unpacking take the longest). Steps that do not run (verified or unpacked ahead) take no share.

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Verify,
    Close,
    Unpack,
    Install,
    Finish,
}

impl Step {
    // Returns the progress label shown while this step runs.
    fn label(self) -> &'static str {
        match self {
            Step::Verify => "Verifying update…",
            Step::Close => "Closing the launcher…",
            Step::Unpack => "Preparing new version…",
            Step::Install => "Installing update…",
            Step::Finish => "Finishing up…",
        }
    }

    // Returns this step's share of the bar, weighted by how long it usually takes.
    fn weight(self) -> f32 {
        match self {
            Step::Verify => 10.0,
            Step::Close => 30.0,
            Step::Unpack => 35.0,
            Step::Install => 15.0,
            Step::Finish => 10.0,
        }
    }
}

struct Plan {
    steps: Vec<Step>,
}

impl Plan {
    // Builds the step list, leaving out Verify and Unpack when they already happened.
    fn new(verify: bool, unpack: bool) -> Self {
        let runs = |step: &Step| match step {
            Step::Verify => verify,
            Step::Unpack => unpack,
            _ => true,
        };
        let all = [Step::Verify, Step::Close, Step::Unpack, Step::Install, Step::Finish];
        Self { steps: all.into_iter().filter(runs).collect() }
    }

    // Returns the overall percent for a fraction of a step, counting only steps that run.
    fn percent(&self, step: Step, fraction: f32) -> f32 {
        let total: f32 = self.steps.iter().map(|s| s.weight()).sum();
        let before: f32 = self.steps.iter().filter(|s| **s < step).map(|s| s.weight()).sum();
        let own = if self.steps.contains(&step) { step.weight() * fraction.clamp(0.0, 1.0) } else { 0.0 };
        ((before + own) / total.max(1.0) * 100.0).min(100.0)
    }

    // Sends the step's label and overall percent to the progress sink.
    fn report(&self, sink: &EventSink, step: Step, fraction: f32) {
        status(sink, step.label(), self.percent(step, fraction));
    }
}

// ------------ Update In Place ------------
// Waits for the launcher to close, unpacks the new version into .staged, swaps it in with crate::swap and registers it.
// Anything that fails before the swap leaves the current version untouched.

type RelaunchSlot = std::sync::Arc<std::sync::Mutex<Option<PathBuf>>>;

// Leaves the install folder in the relaunch slot when the launcher should reopen.
fn arm_relaunch(job: &UpdateJob, dir: &Path) {
    if !job.relaunch {
        return;
    }
    if let Ok(mut slot) = job.relaunch_slot.lock() {
        *slot = Some(dir.to_path_buf());
    }
}

// Closes the launcher, swaps in the new version and registers it, rolling back on a failed swap.
fn perform_update(
    payload: &Payload,
    job: &UpdateJob,
    dir: &Path,
    cancel: &Cancel,
    sink: &EventSink,
) -> Result<(), EngineError> {
    let main_binary = &payload.manifest.main_binary;
    let staged = dir.join(consts::STAGED_DIR_NAME);
    let backup = dir.join(consts::BACKUP_DIR_NAME);
    let marker_path = dir.join(consts::UPDATE_STATE_NAME);

    let started = Instant::now();
    let from_version = InstallManifest::load(dir).map(|m| m.version).unwrap_or_else(|_| "unknown".to_string());
    ilog!(
        "update: v{from_version} -> v{} in {} (pid: {:?}, relaunch: {})",
        payload.manifest.version,
        dir.display(),
        job.wait_pid,
        job.relaunch
    );

    let prestaged = prestaged_files(payload, &staged).is_some();
    let plan = Plan::new(!prestaged, !prestaged);
    let verified = if prestaged {
        Ok(())
    } else {
        plan.report(sink, Step::Verify, 0.0);
        payload.verify_with_progress(|frac| plan.report(sink, Step::Verify, frac))
    };

    plan.report(sink, Step::Close, 0.0);
    if let Some(pid) = job.wait_pid {
        win::wait_for_pid_exit(pid, Duration::from_secs(60));
    }
    plan.report(sink, Step::Close, 0.7);
    if !win::wait_until_gone(main_binary, Duration::from_secs(20))
        && !win::close_all_by_name(main_binary, Duration::from_secs(5), Duration::from_secs(10))
    {
        return Err(format!(
            "{} did not exit and could not be closed, so the update was not applied.",
            consts::PRODUCT_NAME
        )
        .into());
    }
    plan.report(sink, Step::Close, 1.0);

    if let Err(e) = verified {
        ilog!("update: verification failed ({e}), keeping the current version");
        arm_relaunch(job, dir);
        return Err(e.into());
    }
    if let Err(e) = install::release_install_dir(dir) {
        ilog!("update: {e}, keeping the current version");
        arm_relaunch(job, dir);
        return Err(e.into());
    }

    let (old_manifest, replaceable) =
        match prepare_update(payload, dir, cancel, sink, &plan, &staged, &backup, &marker_path) {
            Ok(prepared) => prepared,
            Err(e) => {
                ilog!("update: failed before the swap ({e}), keeping the current version");
                let _ = std::fs::remove_dir_all(&staged);
                arm_relaunch(job, dir);
                return Err(e);
            }
        };

    let mut installed: Vec<PathBuf> = Vec::new();
    let moved = |fraction: f32| plan.report(sink, Step::Install, 0.1 + fraction * 0.9);
    if let Err(e) = swap(dir, &staged, &backup, &replaceable, &mut installed, moved) {
        ilog!("update: swap failed ({e}), rolling back");
        status(sink, "Update failed. Restoring the previous version…", plan.percent(Step::Install, 0.0));
        let restore = roll_back_swap(dir, &backup, &installed);
        let _ = std::fs::remove_dir_all(&staged);
        if let Err(re) = restore {
            return Err(
                format!("update failed ({e}) and rollback also failed ({re}). Reinstall Peebify Launcher").into()
            );
        }
        let _ = std::fs::remove_file(&marker_path);
        arm_relaunch(job, dir);
        return Err(format!("update failed, previous version restored: {e}").into());
    }

    plan.report(sink, Step::Finish, 0.0);
    let registered = win::registered_install_location();
    if should_register(old_manifest.is_some(), registered.as_deref(), dir) {
        if let Err(e) = win::write_uninstall_entry(dir, &payload.manifest.version, payload.manifest.estimated_size_kb) {
            ilog!("update: could not write the uninstall entry ({e})");
        }
        win::fix_run_key(&dir.join(main_binary));
    } else {
        ilog!(
            "update: {} has no install manifest and {} is the registered install, leaving its uninstall entry and Run key alone",
            dir.display(),
            registered.as_deref().map(|p| p.display().to_string()).unwrap_or_default()
        );
    }
    let on_trial = UpdateTrial::begin(dir, &from_version, &payload.manifest.version);
    let _ = std::fs::remove_file(&marker_path);

    plan.report(sink, Step::Finish, 0.3);
    if !on_trial {
        let _ = std::fs::remove_dir_all(&backup);
    }
    plan.report(sink, Step::Finish, 0.8);
    let _ = std::fs::remove_dir_all(&staged);
    install::remove_webview_profile();
    plan.report(sink, Step::Finish, 1.0);
    arm_relaunch(job, dir);
    status(sink, "Done", 100.0);
    ilog!(
        "update: complete (v{from_version} -> v{} in {} ms)",
        payload.manifest.version,
        started.elapsed().as_millis()
    );
    Ok(())
}

// Checks the folder, undoes a stale update, unpacks or reuses the staged files and writes the marker.
#[allow(clippy::too_many_arguments)]
fn prepare_update(
    payload: &Payload,
    dir: &Path,
    cancel: &Cancel,
    sink: &EventSink,
    plan: &Plan,
    staged: &Path,
    backup: &Path,
    marker_path: &Path,
) -> Result<(Option<InstallManifest>, Vec<String>), EngineError> {
    if let Err(refusal) = paths::validate_install_dir(dir) {
        let existing_install = dir.join(consts::INSTALL_MANIFEST_NAME).is_file();
        let hard = matches!(refusal, paths::Refusal::NotSpecific | paths::Refusal::SystemOwned);
        if hard || !existing_install {
            ilog!("update: refusing target {}: {refusal:?}", dir.display());
            return Err(refusal.message().to_string().into());
        }
        ilog!(
            "update: {} would be refused for a new install ({refusal:?}), but it already holds this install, so the update continues",
            dir.display()
        );
    }

    if marker_path.exists() && backup.exists() {
        status(sink, "Recovering from an interrupted update…", plan.percent(Step::Unpack, 0.0));
        ilog!("update: found stale marker + backup, rolling back first");
        restore_backup(dir, backup)?;
        let _ = std::fs::remove_file(marker_path);
    }
    let _ = std::fs::remove_file(dir.join(consts::UPDATE_TRIAL_NAME));
    let _ = std::fs::remove_dir_all(backup);
    if backup.exists() {
        return Err(format!("could not clear the old backup in {}", backup.display()).into());
    }

    let files = match prestaged_files(payload, staged) {
        Some(files) => {
            ilog!("update: v{} was already unpacked in the background", payload.manifest.version);
            files
        }
        None => stage(payload, dir, cancel, |frac| plan.report(sink, Step::Unpack, frac))?,
    };
    let _ = std::fs::remove_file(staged.join(consts::STAGE_STAMP_NAME));

    let old_manifest = InstallManifest::load(dir).ok();
    if old_manifest.is_none() {
        let collisions = foreign_collisions(dir, &files);
        if !collisions.is_empty() {
            ilog!("update: {} is not a Peebify install and already holds {collisions:?}", dir.display());
            return Err(collision_message(&collisions).into());
        }
    }
    let replaceable = replaceable_names(old_manifest.as_ref(), &files);

    cancel.check()?;

    plan.report(sink, Step::Install, 0.0);
    std::fs::write(marker_path, b"{}").map_err(|e| format!("write update marker: {e}"))?;

    Ok((old_manifest, replaceable))
}

// ------------ Stage Ahead ------------
// The launcher runs a downloaded setup with /STAGE to unpack it into .staged while it keeps running.
// The stamp is written last, so an update only trusts a finished unpack of the very same payload.

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StageStamp {
    version: String,
    payload_sha256: String,
}

impl StageStamp {
    // Builds the stamp naming this payload's version and hash.
    fn of(payload: &Payload) -> Self {
        Self {
            version: payload.manifest.version.clone(),
            payload_sha256: payload.footer.sha256.iter().map(|b| format!("{b:02x}")).collect(),
        }
    }

    // Reads the stamp from the staged folder, or nothing when it is missing or unreadable.
    fn load(staged: &Path) -> Option<Self> {
        let bytes = std::fs::read(staged.join(consts::STAGE_STAMP_NAME)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    // Writes the stamp into the staged folder, which marks the unpack as finished.
    fn save(&self, staged: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        std::fs::write(staged.join(consts::STAGE_STAMP_NAME), bytes).map_err(|e| format!("write stage stamp: {e}"))
    }
}

// Returns the staged file list when the folder holds a finished unpack of this payload.
fn prestaged_files(payload: &Payload, staged: &Path) -> Option<Vec<String>> {
    if StageStamp::load(staged)? != StageStamp::of(payload) {
        return None;
    }
    InstallManifest::load(staged).ok().map(|manifest| manifest.files)
}

// Unpacks the payload into .staged with its uninstaller and manifest, stamping it last.
fn stage(
    payload: &Payload,
    dir: &Path,
    cancel: &Cancel,
    mut progress: impl FnMut(f32),
) -> Result<Vec<String>, EngineError> {
    let staged = dir.join(consts::STAGED_DIR_NAME);
    let _ = std::fs::remove_dir_all(&staged);
    install::check_free_space(dir, payload)?;

    progress(0.0);
    let files = payload.extract_to(&staged, cancel, |frac| progress(frac * 0.9))?;
    payload.write_stub_copy(&staged.join(consts::UNINSTALLER_NAME))?;
    progress(1.0);

    let old_manifest = InstallManifest::load(dir).ok();
    InstallManifest {
        version: payload.manifest.version.clone(),
        main_binary: payload.manifest.main_binary.clone(),
        installed_at: chrono::Utc::now().to_rfc3339(),
        desktop_shortcut: old_manifest.as_ref().is_some_and(|m| m.desktop_shortcut),
        created_dir: old_manifest.as_ref().is_some_and(|m| m.created_dir),
        files: files.clone(),
    }
    .save(&staged)?;
    StageStamp::of(payload).save(&staged)?;
    Ok(files)
}

// Unpacks an update ahead of time beside a settled install while the launcher keeps running.
pub fn stage_main(args: &[String]) -> i32 {
    let Some(_instance) = win::claim_single_instance() else {
        ilog!("stage: another copy of setup is running, not staging");
        return exit::ALREADY_RUNNING;
    };
    let payload = match crate::require_payload() {
        Ok(payload) => payload,
        Err(e) => {
            ilog!("stage: {e}");
            return exit::PAYLOAD_CORRUPT;
        }
    };
    let Some(dir) = value_of(args, "install-dir").map(PathBuf::from) else {
        ilog!("stage: no --install-dir");
        return exit::BAD_USAGE;
    };
    if !dir.join(consts::INSTALL_MANIFEST_NAME).is_file() || dir.join(consts::UPDATE_STATE_NAME).exists() {
        ilog!("stage: {} is not a settled install, not staging", dir.display());
        return exit::FAILED;
    }
    let staged = dir.join(consts::STAGED_DIR_NAME);
    if prestaged_files(&payload, &staged).is_some() {
        ilog!("stage: v{} is already staged", payload.manifest.version);
        return exit::OK;
    }

    let started = Instant::now();
    let sink = msg::log_sink();
    let unpacked = |frac: f32| status(&sink, Step::Unpack.label(), frac * 100.0);
    let result =
        payload.verify().map_err(EngineError::from).and_then(|()| stage(&payload, &dir, &Cancel::default(), unpacked));
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staged);
    }
    let code = crate::engine_exit_code(result.map(|_| ()), "stage");
    if code == exit::OK {
        ilog!(
            "stage: v{} unpacked into {} in {} ms",
            payload.manifest.version,
            staged.display(),
            started.elapsed().as_millis()
        );
    }
    code
}

// Tells whether to register the install, skipping only a stray folder beside another install.
fn should_register(has_manifest: bool, registered: Option<&Path>, dir: &Path) -> bool {
    has_manifest || registered.is_none_or(|r| paths::same_path(r, dir))
}

// ------------ Rolling Back A Failing Update ------------
// Setup keeps .backup after an update until the new launcher has run cleanly. When it keeps failing to start, the
// launcher runs a copy of setup with --recover --failed-update, which puts the old version back and reopens it.

const AFTER_RECOVERY_FLAG: &str = "--after-recovery";
const RECOVER_INSTANCE_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateTrial {
    from: String,
    to: String,
    starts: u32,
    #[serde(default)]
    healthy: bool,
}

impl UpdateTrial {
    // Reads the trial record from the install folder, or nothing when it is missing or unreadable.
    fn load(dir: &Path) -> Option<Self> {
        let bytes = std::fs::read(dir.join(consts::UPDATE_TRIAL_NAME)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    // Tells whether this trial can be rolled back: not healthy, still installed, and a whole backup of the old version.
    fn can_roll_back(&self, dir: &Path) -> bool {
        let backup = dir.join(consts::BACKUP_DIR_NAME);
        let version_in = |folder: &Path| InstallManifest::load(folder).ok().map(|m| m.version);
        !self.healthy
            && version_in(dir).as_deref() == Some(self.to.as_str())
            && backup.join(consts::MAIN_BINARY).is_file()
            && version_in(&backup).as_deref() == Some(self.from.as_str())
    }

    // Puts a fresh update on trial so .backup stays until the new launcher marks itself healthy, telling whether it is.
    fn begin(dir: &Path, from: &str, to: &str) -> bool {
        let trial = Self { from: from.to_string(), to: to.to_string(), starts: 0, healthy: false };
        let written = serde_json::to_vec(&trial)
            .map_err(|e| e.to_string())
            .and_then(|bytes| std::fs::write(dir.join(consts::UPDATE_TRIAL_NAME), bytes).map_err(|e| e.to_string()));
        match written {
            Ok(()) => {
                ilog!("update: v{to} is on trial, the previous version stays in .backup until it starts cleanly");
                true
            }
            Err(e) => {
                ilog!("update: could not put v{to} on trial ({e}), dropping the backup");
                false
            }
        }
    }
}

// Rolls back a version that kept failing to start and marks it failed, returning OK, or FAILED keeping the state file.
fn roll_back_failed_update(dir: &Path) -> i32 {
    let trial_path = dir.join(consts::UPDATE_TRIAL_NAME);
    let backup = dir.join(consts::BACKUP_DIR_NAME);
    let Some(trial) = UpdateTrial::load(dir) else {
        ilog!("recover: no update on trial, nothing to roll back");
        return exit::OK;
    };
    if !trial.can_roll_back(dir) {
        ilog!("recover: v{} is healthy, no longer installed or has no whole backup, dropping its trial", trial.to);
        let _ = std::fs::remove_file(&trial_path);
        return exit::OK;
    }
    consts::mark_update_failed(&trial.to);
    let marker_path = dir.join(consts::UPDATE_STATE_NAME);
    if let Err(e) = std::fs::write(&marker_path, b"{}") {
        ilog!("recover: could not write the update state file ({e}), not rolling back");
        return exit::FAILED;
    }
    let new_manifest = InstallManifest::load(dir).ok();
    let installed: Vec<PathBuf> = replaceable_names(new_manifest.as_ref(), &[])
        .into_iter()
        .map(|name| dir.join(name))
        .filter(|path| path.exists())
        .collect();
    if let Err(e) = roll_back_swap(dir, &backup, &installed) {
        ilog!("recover: rolling back v{} failed ({e}), the state file stays for the next update", trial.to);
        return exit::FAILED;
    }
    let _ = std::fs::remove_file(&marker_path);
    let _ = std::fs::remove_file(&trial_path);
    let restored = InstallManifest::load(dir).map(|m| m.version).unwrap_or_else(|_| trial.from.clone());
    if win::registered_install_location().is_some_and(|registered| paths::same_path(&registered, dir)) {
        win::set_uninstall_version(&restored);
    }
    ilog!("recover: v{} kept failing to start, v{restored} is back and v{} is marked failed", trial.to, trial.to);
    exit::OK
}

// Tells whether a helper still runs or a hook DLL is still loaded from the install.
fn install_in_use(dir: &Path) -> bool {
    let helper_running = consts::helper_names().any(|name| !win::pids_by_exe_name_under(name, dir).is_empty());
    let hook_loaded = [dir.to_path_buf(), dir.join(consts::BACKUP_DIR_NAME)].iter().any(|root| {
        consts::HOOK_DLLS.iter().any(|name| win::file_in_use(&root.join(consts::RESOURCES_DIR_NAME).join(name)))
    });
    helper_running || hook_loaded
}

// Deletes this setup copy after it exits when it runs from a temp run folder.
fn clean_up_recover_run_dir() {
    let exe = std::env::current_exe().ok();
    let in_run_dir = exe.as_deref().and_then(Path::parent).is_some_and(install::is_run_dir);
    if in_run_dir {
        install::schedule_self_delete();
    }
}

// Rolls back a version that kept failing to start when nothing is in the way, then reopens the launcher.
pub fn recover_main(args: &[String]) -> i32 {
    let Some(dir) = value_of(args, "install-dir").map(PathBuf::from).or_else(win::registered_install_location) else {
        ilog!("recover: no install folder");
        clean_up_recover_run_dir();
        return exit::BAD_USAGE;
    };
    if let Some(pid) = value_of(args, "pid").and_then(|v| v.parse::<u32>().ok()) {
        win::wait_for_pid_exit(pid, Duration::from_secs(20));
    }
    let instance = win::claim_single_instance().or_else(|| {
        ilog!("recover: another setup is running, waiting briefly");
        wait_for_single_instance(RECOVER_INSTANCE_WAIT)
    });
    let launcher_running = !win::pids_by_exe_name_under(consts::MAIN_BINARY, &dir).is_empty();
    let hard_refusal =
        matches!(paths::validate_install_dir(&dir), Err(paths::Refusal::NotSpecific | paths::Refusal::SystemOwned));
    let code = if launcher_running {
        ilog!("recover: the launcher is running again, leaving {} alone", dir.display());
        exit::OK
    } else if instance.is_none() {
        ilog!("recover: another setup is still running, not rolling back");
        exit::ALREADY_RUNNING
    } else if hard_refusal {
        ilog!("recover: {} is not a folder setup may change, not rolling back", dir.display());
        exit::FAILED
    } else if install_in_use(&dir) {
        ilog!("recover: a Peebify helper or hook is still in use in {}, not rolling back", dir.display());
        exit::FAILED
    } else if flag(args, "failed-update") {
        roll_back_failed_update(&dir)
    } else {
        ilog!("recover: nothing to roll back without --failed-update");
        exit::BAD_USAGE
    };
    drop(instance);
    if !launcher_running {
        ilog!("recover: reopening the launcher from {}", dir.display());
        if let Err(e) = win::spawn_detached(&dir.join(consts::MAIN_BINARY), &[AFTER_RECOVERY_FLAG], Some(&dir)) {
            ilog!("recover: relaunch failed: {e}");
        }
    }
    clean_up_recover_run_dir();
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| a.to_string()).collect()
    }

    fn payload(version: &str, sha: u8) -> Payload {
        Payload {
            exe_path: PathBuf::from("setup.exe"),
            footer: crate::payload::Footer {
                format_version: crate::payload::FORMAT_VERSION,
                payload_offset: 0,
                payload_len: 0,
                manifest_offset: 0,
                manifest_len: 0,
                sha256: [sha; 32],
            },
            manifest: crate::payload::PayloadManifest {
                format_version: crate::payload::FORMAT_VERSION,
                version: version.into(),
                main_binary: consts::MAIN_BINARY.into(),
                estimated_size_kb: 1,
                file_count: 1,
                created_at: String::new(),
            },
        }
    }

    #[test]
    fn only_a_finished_stage_of_the_same_payload_is_reused() {
        let staged = std::env::temp_dir().join(format!("peebify-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staged);
        std::fs::create_dir_all(&staged).unwrap();
        let new = payload("9.9.9", 0xab);
        InstallManifest {
            version: "9.9.9".into(),
            main_binary: consts::MAIN_BINARY.into(),
            installed_at: String::new(),
            desktop_shortcut: false,
            created_dir: false,
            files: vec![consts::MAIN_BINARY.into()],
        }
        .save(&staged)
        .unwrap();
        assert!(prestaged_files(&new, &staged).is_none(), "no stamp, so the unpack may not have finished");

        StageStamp::of(&new).save(&staged).unwrap();
        assert_eq!(prestaged_files(&new, &staged), Some(vec![consts::MAIN_BINARY.to_string()]));
        assert!(prestaged_files(&payload("9.9.9", 0xcd), &staged).is_none(), "a rebuilt payload unpacks again");
        assert!(prestaged_files(&payload("9.9.8", 0xab), &staged).is_none());
        let _ = std::fs::remove_dir_all(&staged);
    }

    #[test]
    fn the_launcher_handoff_switches_are_accepted() {
        let launcher = args(&["/UPDATE", "--pid", "42", "--install-dir", r"D:\Peebify", "--no-relaunch"]);
        assert!(crate::validate_args(&launcher).is_ok());
        assert!(crate::validate_args(&args(&["/STAGE", "--install-dir", r"D:\Peebify"])).is_ok());
        assert!(crate::validate_args(&args(&["/UPDATE", "--pid"])).is_err());
        let job = UpdateJob::new(&launcher, Default::default());
        assert_eq!((job.target_dir, job.wait_pid, job.relaunch), (Some(PathBuf::from(r"D:\Peebify")), Some(42), false));
    }

    #[test]
    fn the_bar_shares_out_only_the_steps_that_run_and_ends_at_a_hundred() {
        let every = Plan::new(true, true);
        assert_eq!(every.percent(Step::Verify, 0.0), 0.0);
        assert_eq!(every.percent(Step::Close, 0.0), 10.0);
        assert_eq!(every.percent(Step::Unpack, 0.5), 57.5);
        assert_eq!(every.percent(Step::Finish, 1.0), 100.0);

        let ahead = Plan::new(false, false);
        assert_eq!(ahead.percent(Step::Close, 0.0), 0.0);
        assert!((ahead.percent(Step::Install, 0.0) - 54.5).abs() < 0.1);
        assert_eq!(ahead.percent(Step::Install, 0.0), ahead.percent(Step::Unpack, 1.0), "a skipped step takes no room");
        assert_eq!(ahead.percent(Step::Finish, 1.0), 100.0);
    }

    #[test]
    fn registration_skips_only_a_stray_folder_beside_another_install() {
        let dir = Path::new(r"D:\Portable\Peebify");
        let other = Path::new(r"C:\Users\x\AppData\Local\Programs\Peebify Launcher");
        assert!(should_register(true, Some(other), dir));
        assert!(should_register(false, None, dir));
        assert!(should_register(false, Some(Path::new(r"d:\portable\peebify\")), dir));
        assert!(!should_register(false, Some(other), dir));
    }

    #[test]
    fn a_failing_update_on_trial_is_rolled_back_to_the_backup() {
        let dir = std::env::temp_dir().join(format!("peebify-lite-trial-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let backup = dir.join(consts::BACKUP_DIR_NAME);
        std::fs::create_dir_all(&backup).unwrap();
        let manifest = |version: &str, files: &[&str]| InstallManifest {
            version: version.into(),
            main_binary: consts::MAIN_BINARY.into(),
            installed_at: String::new(),
            desktop_shortcut: false,
            created_dir: true,
            files: files.iter().map(|f| f.to_string()).collect(),
        };
        manifest("0.0.1-trial-old", &[consts::MAIN_BINARY]).save(&backup).unwrap();
        std::fs::write(backup.join(consts::MAIN_BINARY), b"old").unwrap();
        manifest("0.0.2-trial-new", &[consts::MAIN_BINARY, "extra/new.dll"]).save(&dir).unwrap();
        std::fs::write(dir.join(consts::MAIN_BINARY), b"new").unwrap();
        std::fs::create_dir_all(dir.join("extra")).unwrap();
        std::fs::write(dir.join("extra").join("new.dll"), b"new").unwrap();
        std::fs::write(dir.join("notes.txt"), b"mine").unwrap();

        assert!(UpdateTrial::begin(&dir, "0.0.1-trial-old", "0.0.2-trial-new"));
        assert_eq!(roll_back_failed_update(&dir), exit::OK);

        assert_eq!(std::fs::read(dir.join(consts::MAIN_BINARY)).unwrap(), b"old");
        assert_eq!(InstallManifest::load(&dir).unwrap().version, "0.0.1-trial-old");
        assert!(!dir.join("extra").exists());
        assert!(dir.join("notes.txt").exists());
        assert!(!backup.exists());
        assert!(!dir.join(consts::UPDATE_TRIAL_NAME).exists());
        assert!(!dir.join(consts::UPDATE_STATE_NAME).exists());
        assert_eq!(roll_back_failed_update(&dir), exit::OK, "nothing left on trial");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_trial_without_a_whole_backup_is_dropped_without_a_rollback() {
        let dir = std::env::temp_dir().join(format!("peebify-lite-trial-stale-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(consts::BACKUP_DIR_NAME)).unwrap();
        std::fs::write(dir.join(consts::MAIN_BINARY), b"current").unwrap();
        assert!(UpdateTrial::begin(&dir, "1", "2"));
        assert_eq!(roll_back_failed_update(&dir), exit::OK);
        assert!(!dir.join(consts::UPDATE_TRIAL_NAME).exists());
        assert_eq!(std::fs::read(dir.join(consts::MAIN_BINARY)).unwrap(), b"current");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rollback_flags_and_names_are_the_ones_the_launcher_uses() {
        let launcher = include_str!("../../launcher/src/lib.rs");
        assert!(launcher.contains(&format!("const AFTER_RECOVERY_FLAG: &str = \"{AFTER_RECOVERY_FLAG}\";")));
        assert!(launcher.contains("\"--failed-update\""));
        assert!(launcher.contains(&format!("const RECOVER_RUN_PREFIX: &str = \"{}\";", install::RECOVER_RUN_PREFIX)));
        assert!(launcher.contains(&format!("const UPDATE_TRIAL_NAME: &str = \"{}\";", consts::UPDATE_TRIAL_NAME)));
        let recover = args(&["--recover", "--failed-update", "--pid", "1", "--install-dir", "x"]);
        assert!(crate::validate_args(&recover).is_ok());
    }
}
