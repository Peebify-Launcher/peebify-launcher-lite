// ------------ Transfer Adapters ------------
// How the transfer core and the publishers' scanners reach a job: its pause and cancel, its progress, its network
// status and the mirrors it fetches from.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use peebify_transfer::control::{self, RunGate};
use peebify_transfer::net::url_host;
use peebify_transfer::progress::ProgressTracker;

use crate::backend::{library::game_profiles, system::http};

use super::{status, JobCore, JobKind, MirrorSet, Switch};

pub(crate) type BeforeWrite = Option<Arc<dyn Fn() + Send + Sync>>;

// Runs the before-write note when the job has one.
pub(crate) fn note_write(before_write: &BeforeWrite) {
    if let Some(note) = before_write {
        note();
    }
}

pub(super) struct TransferJob {
    core: Arc<JobCore>,
    install_dir: PathBuf,
    mirrors: Option<Arc<MirrorSet>>,
    verified: Option<Arc<Mutex<HashSet<String>>>>,
}

impl TransferJob {
    // Creates the transfer hooks for a job writing into the folder, with optional mirrors.
    pub(super) fn new(core: &Arc<JobCore>, install_dir: &Path, mirrors: Option<Arc<MirrorSet>>) -> Self {
        Self {
            core: Arc::clone(core),
            install_dir: install_dir.to_path_buf(),
            mirrors,
            verified: None,
        }
    }

    // Makes the hooks record each file id the transfer verifies into the shared set.
    pub(super) fn noting_verified(mut self, verified: Arc<Mutex<HashSet<String>>>) -> Self {
        self.verified = Some(verified);
        self
    }

    // Wraps the hooks for handing to the transfer core.
    pub(super) fn shared(self) -> Arc<dyn peebify_transfer::JobHooks> {
        Arc::new(self)
    }

    // Asks the mirror set to move off a failed URL's server and logs the switch, false when it cannot.
    fn switch_from(&self, url: &str) -> bool {
        let Some(mirrors) = &self.mirrors else {
            return false;
        };
        match mirrors.switch_from(url) {
            Switch::Stuck => false,
            Switch::Moved => true,
            Switch::To { failed, to } => {
                if self.core.kind == JobKind::Repair {
                    log::warn!("{failed} failed, so the repair continues from {}.", url_host(&to));
                } else {
                    log::warn!("{failed} is unreachable, switching the download to {}.", url_host(&to));
                    self.core.report_transfer();
                }
                true
            }
        }
    }
}

impl peebify_transfer::JobHooks for TransferJob {
    // Returns the job's run gate for pause and cancel.
    fn gate(&self) -> &RunGate {
        &self.core.gate
    }

    // Returns the job's progress tracker.
    fn tracker(&self) -> &ProgressTracker {
        &self.core.tracker
    }

    // Returns the folder the transfer writes into.
    fn install_dir(&self) -> &Path {
        &self.install_dir
    }

    // Moves a URL onto the active mirror, or leaves it as it is without mirrors.
    fn route(&self, url: &str) -> String {
        match &self.mirrors {
            Some(mirrors) => mirrors.route(url),
            None => url.to_string(),
        }
    }

    // Returns the mirror epoch, or zero without mirrors.
    fn route_epoch(&self) -> u64 {
        self.mirrors.as_ref().map_or(0, |m| m.epoch())
    }

    // Tries the next mirror when a server refuses a file.
    fn on_refused(&self, url: &str) -> bool {
        self.switch_from(url)
    }

    // Tries the next mirror when a server is down.
    fn on_outage(&self, url: &str) -> bool {
        self.switch_from(url)
    }

    // Checks whether the internet itself can be reached.
    fn reaches_home(&self) -> futures::future::BoxFuture<'static, bool> {
        Box::pin(http::reaches_home())
    }

    // Checks whether the server behind the URL can be reached.
    fn can_reach(&self, url: &str) -> futures::future::BoxFuture<'static, bool> {
        let url = url.to_string();
        Box::pin(async move { http::can_reach(&url).await })
    }

    // Notes whether the network is reachable and shows or clears the offline status.
    fn network_waiting(&self, waiting: bool) {
        if waiting {
            http::note_unreachable();
        } else {
            http::note_reachable();
        }
        self.core.report_offline(if waiting { status::OFFLINE } else { "" });
    }

    // Records a verified file id when the hooks were asked to note them.
    fn verified(&self, id: &str) {
        if let Some(verified) = &self.verified {
            verified.lock().insert(id.to_string());
        }
    }

    // Words a locked-file error for an install as advice to close the game, other jobs keep it as it is.
    fn locked_message(&self, error: &str) -> String {
        match self.core.kind {
            JobKind::Install => format!(
                "A game file is in use and could not be replaced. Close {} and press Update again. ({error})",
                game_profiles::display_name(self.core.profile())
            ),
            _ => error.to_string(),
        }
    }
}

pub(super) struct FileProgress {
    core: Arc<JobCore>,
    mirrors: Option<Arc<MirrorSet>>,
}

impl FileProgress {
    // Creates file progress hooks for the job with no mirrors.
    pub(super) fn transfer(core: &Arc<JobCore>) -> Self {
        Self {
            core: Arc::clone(core),
            mirrors: None,
        }
    }

    // Makes the file progress hooks reroute URLs through the mirror set.
    pub(super) fn on(mut self, mirrors: &Arc<MirrorSet>) -> Self {
        self.mirrors = Some(Arc::clone(mirrors));
        self
    }
}

impl control::Control for FileProgress {
    // Tells whether the job has been cancelled.
    fn is_cancelled(&self) -> bool {
        self.core.is_cancelled()
    }

    // Returns the job's run gate so file work pauses with it.
    fn gate(&self) -> Option<&RunGate> {
        Some(&self.core.gate)
    }
}

impl control::FileHooks for FileProgress {
    // Feeds file bytes, writes and finished files into the tracker, counting repaired files on a repair.
    fn event(&self, event: control::FileEvent) {
        let tracker = &self.core.tracker;
        match event {
            control::FileEvent::Bytes { path, delta } => {
                tracker.update_file_progress(path, delta as f64, false);
                if tracker.should_update_ui() {
                    self.core.report_transfer();
                }
            }
            control::FileEvent::Written { delta } => tracker.add_disk(delta),
            control::FileEvent::FileDone { path } => {
                tracker.update_file_progress(path, 0.0, true);
                if self.core.kind == JobKind::Repair {
                    tracker.increment_repaired_files();
                }
            }
        }
    }

    // Returns the URL moved onto the active mirror, or nothing when it stays the same.
    fn rebase_url(&self, url: &str) -> Option<String> {
        let moved = self.mirrors.as_ref()?.route(url);
        (moved != url).then_some(moved)
    }

    // Passes a network status message on as the job's offline status.
    fn status(&self, message: &str) {
        self.core.report_offline(message);
    }
}
