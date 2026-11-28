// ------------ Deltas ------------
// A delta is one patch that turns files of the installed build into files of the new one.
// Each output keeps its entry's own source, which the engine falls back to whenever a patch cannot be used.
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use peebify_transfer::control::{Control, FileEvent, FileHooks, RunGate};

use super::{Entry, Hash, Source};

pub(in crate::backend) struct Delta {
    pub(in crate::backend) patch: Patch,
    pub(in crate::backend) bases: Vec<Base>,
    pub(in crate::backend) outputs: Vec<Box<str>>,
    pub(in crate::backend) apply: Arc<dyn Patcher>,
}

impl Delta {
    // Makes a delta from a patch, the old files it reads, the files it writes and its patcher.
    pub(in crate::backend) fn new(patch: Patch, bases: Vec<Base>, outputs: Vec<Box<str>>, apply: Arc<dyn Patcher>) -> Self {
        Self { patch, bases, outputs, apply }
    }

    // Makes a delta that turns one old file into one new file.
    pub(in crate::backend) fn single(patch: Patch, base: Base, output: impl Into<Box<str>>, apply: Arc<dyn Patcher>) -> Self {
        Self::new(patch, vec![base], vec![output.into()], apply)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::backend) struct Patch {
    pub(in crate::backend) url: Box<str>,
    pub(in crate::backend) offset: Option<u64>,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) hash: Hash,
}

impl Patch {
    // Describes a patch that is a whole file of its own with a known checksum.
    pub(in crate::backend) fn whole(url: impl Into<Box<str>>, size: u64, hash: Hash) -> Self {
        Self { url: url.into(), offset: None, size, hash }
    }

    // Describes a patch that is a byte range inside a larger file, with no checksum of its own.
    pub(in crate::backend) fn range(url: impl Into<Box<str>>, offset: u64, length: u64) -> Self {
        Self { url: url.into(), offset: Some(offset), size: length, hash: Hash::None }
    }

    // Returns the manifest entry that fetches this patch to the given path.
    pub(in crate::backend) fn entry(&self, path: impl Into<Box<str>>) -> Entry {
        let source = match self.offset {
            Some(offset) => Source::Range { url: self.url.clone(), offset },
            None => Source::Url(self.url.clone()),
        };
        Entry { path: path.into(), size: self.size, hash: self.hash, source, live: false }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::backend) struct Base {
    pub(in crate::backend) path: Box<str>,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) hash: Hash,
}

impl Base {
    // Describes an old file a patch reads, with the size and checksum it must have.
    pub(in crate::backend) fn new(path: impl Into<Box<str>>, size: u64, hash: Hash) -> Self {
        Self { path: path.into(), size, hash }
    }
}

// ------------ Patchers ------------
// The engine hands a patcher the fetched patch, the checked old files and where each output goes.
// A patch job is also the transfer core's file hooks, so an applier written against those takes it as it is.
pub(in crate::backend) trait Patcher: Send + Sync {
    // Applies the patch, writing every output, and returns the checksums it already knows.
    fn apply<'a>(&'a self, job: &'a PatchJob) -> BoxFuture<'a, Result<Patched, String>>;
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::backend) struct PatchFile {
    pub(in crate::backend) rel: Box<str>,
    pub(in crate::backend) path: PathBuf,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) hash: Hash,
}

#[derive(Clone)]
pub(in crate::backend) struct PatchJob {
    pub(in crate::backend) patch: PathBuf,
    pub(in crate::backend) bases: Vec<PatchFile>,
    pub(in crate::backend) outputs: Vec<PatchFile>,
    pub(in crate::backend) control: Arc<dyn Control>,
    pub(in crate::backend) progress: Arc<dyn Fn(u64) + Send + Sync>,
}

pub(in crate::backend) const PATCH_CANCELLED: &str = "Download aborted by user.";

impl PatchJob {
    // Tells whether the job has been cancelled.
    pub(in crate::backend) fn cancelled(&self) -> bool {
        self.control.is_cancelled()
    }

    // Tells whether the job is paused.
    pub(in crate::backend) fn paused(&self) -> bool {
        self.control.is_paused()
    }

    // Returns the cancelled error once the job has been cancelled, and success otherwise.
    pub(in crate::backend) fn check(&self) -> Result<(), String> {
        peebify_transfer::check_cancel(self.control.as_ref(), PATCH_CANCELLED)
    }

    // Reports bytes written to the job's progress.
    pub(in crate::backend) fn wrote(&self, bytes: u64) {
        (self.progress)(bytes);
    }
}

impl Control for PatchJob {
    // Tells whether the patch job's underlying job has been cancelled.
    fn is_cancelled(&self) -> bool {
        self.control.is_cancelled()
    }

    // Returns the underlying job's run gate, if it has one.
    fn gate(&self) -> Option<&RunGate> {
        self.control.gate()
    }

    // Tells whether the patch job's underlying job is paused.
    fn is_paused(&self) -> bool {
        self.control.is_paused()
    }
}

impl FileHooks for PatchJob {
    // Counts written bytes toward the patch job's progress and ignores other file events.
    fn event(&self, event: FileEvent) {
        if let FileEvent::Written { delta } = event {
            self.wrote(delta);
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub(in crate::backend) struct Patched {
    pub(in crate::backend) hashes: Vec<Option<Hash>>,
}

impl Patched {
    // Returns a result that leaves every output to be checked by hashing.
    pub(in crate::backend) fn unchecked() -> Self {
        Self::default()
    }

    // Returns a result carrying the checksums the patcher computed for each output.
    pub(in crate::backend) fn hashed(hashes: Vec<Option<Hash>>) -> Self {
        Self { hashes }
    }
}
