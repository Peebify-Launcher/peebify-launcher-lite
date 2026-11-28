// ------------ Shader Job Outcomes ------------
// How a scan or compile ended: the failure codes the Shaders page translates (the English detail goes to the log only),
// what a scan found, and the finished entries the queue lists with their kind, source and counts.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::queue::{Kind, Source};
use super::status::Unsupported;

// ------------ Failures ------------
// The codes a failed job ends with, which the Shaders page words; the English detail beside each goes to the log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Code {
    DataFolderMissing,
    CompilerMissing,
    CompilerStart,
    CompilerSilent,
    CompilerCrashed,
    StoppedAtStart,
    LargePages,
    DriverCrashed,
    DriverHung,
    Prepare,
    PackWrite,
    StateWrite,
    ReadFailed,
    Device,
    DriverRejectedAll,
    CantBuildAll,
    PlanTime,
    PlanMemory,
    NothingToCompile,
    Other,
}

impl Code {
    // Returns the failure code the Shaders page words for the person.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Code::DataFolderMissing => "dataFolderMissing",
            Code::CompilerMissing => "compilerMissing",
            Code::CompilerStart => "compilerStart",
            Code::CompilerSilent => "compilerSilent",
            Code::CompilerCrashed => "compilerCrashed",
            Code::StoppedAtStart => "stoppedAtStart",
            Code::LargePages => "largePages",
            Code::DriverCrashed => "driverCrashed",
            Code::DriverHung => "driverHung",
            Code::Prepare => "prepare",
            Code::PackWrite => "packWrite",
            Code::StateWrite => "stateWrite",
            Code::ReadFailed => "readFailed",
            Code::Device => "device",
            Code::DriverRejectedAll => "driverRejectedAll",
            Code::CantBuildAll => "cantBuildAll",
            Code::PlanTime => "planTime",
            Code::PlanMemory => "planMemory",
            Code::NothingToCompile => "nothingToCompile",
            Code::Other => "other",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(in crate::backend) struct Failure {
    pub(super) code: Code,
    pub(super) detail: String,
}

impl Failure {
    // Makes a failure with its code and the English detail for the log.
    pub(super) fn new(code: Code, detail: impl Into<String>) -> Failure {
        Failure { code, detail: detail.into() }
    }
}

impl std::fmt::Display for Failure {
    // Formats the failure as its English detail, for the log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

// ------------ What A Job Ends As ------------
// How a job finished: a finished entry, and whether the item keeps its place after a stop for a game, the person or a
// pause. A scan ends with the unique shaders read, in how many files, and the unreadable.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(in crate::backend) struct ScanCounts {
    pub(super) files: usize,
    pub(super) with_shaders: usize,
    pub(super) blobs: usize,
    pub(super) unreadable: usize,
}

pub(in crate::backend) enum Outcome {
    Done,
    Nothing,
    Deferred,
    Stopped,
    Unsupported(Unsupported),
    Failed(Failure),
    Scanned(ScanCounts),
}

impl Outcome {
    // Returns a failed outcome with its code and the English detail for the log.
    pub(super) fn failed(code: Code, detail: impl Into<String>) -> Outcome {
        Outcome::Failed(Failure::new(code, detail))
    }
}

// Tells whether the queue item keeps its place, only after a stop or deferral asked to come back.
pub(super) fn keeps_item(requeue: bool, outcome: &Outcome) -> bool {
    requeue && matches!(outcome, Outcome::Stopped | Outcome::Deferred)
}

// ------------ Finished Entries ------------
// One per game, saved with the queue: how it ended and its code, scan or compile, its source and whether a launch ran
// it, what it found, how far it got and what was refused or skipped. An older entry loads with its reason as the code.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Ended {
    Done,
    Nothing,
    Stopped,
    Failed,
    Unsupported,
    Scanned,
}

impl Ended {
    // Returns the name the queue list uses for how a job ended.
    fn as_str(self) -> &'static str {
        match self {
            Ended::Done => "done",
            Ended::Nothing => "nothing",
            Ended::Stopped => "stopped",
            Ended::Failed => "failed",
            Ended::Unsupported => "unsupported",
            Ended::Scanned => "scanned",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Finished {
    pub(super) game_id: String,
    pub(super) ended: Ended,
    #[serde(default, alias = "reason")]
    pub(super) code: Option<String>,
    #[serde(default)]
    pub(super) kind: Option<Kind>,
    #[serde(default)]
    pub(super) source: Option<Source>,
    #[serde(default)]
    pub(super) prelaunch: bool,
    #[serde(default)]
    pub(super) scan: Option<ScanCounts>,
    #[serde(default)]
    pub(super) done: usize,
    #[serde(default)]
    pub(super) total: usize,
    #[serde(default)]
    pub(super) refused: usize,
    #[serde(default)]
    pub(super) skipped: usize,
    pub(super) secs: Option<f64>,
    pub(super) at_ms: i64,
}

pub(super) struct Ran {
    pub(super) kind: Kind,
    pub(super) source: Source,
    pub(super) prelaunch: bool,
    pub(super) done: usize,
    pub(super) total: usize,
    pub(super) refused: usize,
    pub(super) skipped: usize,
    pub(super) secs: f64,
}

impl Finished {
    // Makes a finished entry for the game stamped with the time now and nothing else filled in.
    pub(super) fn now(game_id: &str, ended: Ended) -> Finished {
        Finished {
            game_id: game_id.to_string(),
            ended,
            code: None,
            kind: None,
            source: None,
            prelaunch: false,
            scan: None,
            done: 0,
            total: 0,
            refused: 0,
            skipped: 0,
            secs: None,
            at_ms: crate::backend::now_ms(),
        }
    }

    // Makes the finished entry for a job the game cannot run, with the reason as its code.
    pub(super) fn unsupported(game_id: &str, reason: Unsupported, kind: Kind) -> Finished {
        Finished {
            code: Some(reason.code().to_string()),
            kind: Some(kind),
            source: Some(Source::Now),
            ..Finished::now(game_id, Ended::Unsupported)
        }
    }

    // Returns the finished entry as the Shaders page reads it.
    pub(super) fn json(&self) -> Value {
        json!({
            "gameId": self.game_id,
            "outcome": self.ended.as_str(),
            "code": self.code,
            "kind": self.kind.map(Kind::as_str),
            "source": self.source.map(Source::as_str),
            "prelaunch": self.prelaunch,
            "scan": self.scan,
            "done": self.done,
            "total": self.total,
            "refused": self.refused,
            "skipped": self.skipped,
            "secs": self.secs,
            "atMs": self.at_ms,
        })
    }
}

// Returns the finished entry for a job, or nothing for a deferral or an unlisted launch that did nothing.
pub(super) fn finished_entry(game_id: &str, outcome: &Outcome, ran: &Ran, listed: bool) -> Option<Finished> {
    let (ended, code, scan) = match outcome {
        Outcome::Done => (Ended::Done, None, None),
        Outcome::Nothing => (Ended::Nothing, None, None),
        Outcome::Stopped => (Ended::Stopped, None, None),
        Outcome::Failed(failure) => (Ended::Failed, Some(failure.code.as_str()), None),
        Outcome::Unsupported(reason) => (Ended::Unsupported, Some(reason.code()), None),
        Outcome::Scanned(counts) => (Ended::Scanned, None, Some(*counts)),
        Outcome::Deferred => return None,
    };
    if !listed && !matches!(ended, Ended::Done | Ended::Failed) {
        return None;
    }
    Some(Finished {
        code: code.map(str::to_string),
        kind: Some(ran.kind),
        source: Some(ran.source),
        prelaunch: ran.prelaunch,
        scan,
        done: ran.done,
        total: ran.total,
        refused: ran.refused,
        skipped: ran.skipped,
        secs: Some(ran.secs).filter(|_| ended != Ended::Unsupported),
        ..Finished::now(game_id, ended)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ran(kind: Kind, source: Source) -> Ran {
        Ran { kind, source, prelaunch: false, done: 40, total: 100, refused: 3, skipped: 2, secs: 3.0 }
    }

    #[test]
    fn only_a_stopped_job_that_was_asked_to_wait_keeps_its_place_in_the_queue() {
        assert!(keeps_item(true, &Outcome::Stopped));
        assert!(keeps_item(true, &Outcome::Deferred));
        assert!(!keeps_item(false, &Outcome::Stopped));
        assert!(!keeps_item(true, &Outcome::Done));
        assert!(!keeps_item(true, &Outcome::failed(Code::Other, "x")));
    }

    #[test]
    fn every_queued_attempt_leaves_a_finished_entry_with_its_code_kind_and_source() {
        let manual = ran(Kind::Compile, Source::Manual);
        let entry = |outcome: Outcome| finished_entry("zzz", &outcome, &manual, true).map(|f| (f.ended, f.code, f.secs));
        assert_eq!(entry(Outcome::Done), Some((Ended::Done, None, Some(3.0))));
        assert_eq!(entry(Outcome::Nothing), Some((Ended::Nothing, None, Some(3.0))));
        assert_eq!(entry(Outcome::Stopped), Some((Ended::Stopped, None, Some(3.0))));
        let unsupported = entry(Outcome::Unsupported(Unsupported::NeedsRecording));
        assert_eq!(unsupported, Some((Ended::Unsupported, Some("needsRecording".into()), None)));
        let failed = entry(Outcome::failed(Code::CompilerCrashed, "the shader compiler closed partway"));
        assert_eq!(failed, Some((Ended::Failed, Some("compilerCrashed".into()), Some(3.0))), "a code, not the English");
        let blocked = entry(Outcome::failed(Code::StoppedAtStart, "Windows closed the compiler's copy"));
        assert_eq!(blocked.and_then(|entry| entry.1).as_deref(), Some("stoppedAtStart"), "not a compiler crash");
        assert_eq!(Code::LargePages.as_str(), "largePages");
        assert!(entry(Outcome::Deferred).is_none());
        let stopped = finished_entry("zzz", &Outcome::Stopped, &manual, true).unwrap();
        assert_eq!((stopped.kind, stopped.source, stopped.done, stopped.total), (Some(Kind::Compile), Some(Source::Manual), 40, 100));
        assert_eq!((stopped.refused, stopped.skipped, stopped.prelaunch), (3, 2, false));
        let counts = ScanCounts { files: 10, with_shaders: 2, blobs: 759, unreadable: 3 };
        let scan = finished_entry("zzz", &Outcome::Scanned(counts), &ran(Kind::Scan, Source::Background), true).unwrap();
        assert_eq!((scan.ended, scan.scan, scan.kind, scan.source), (Ended::Scanned, Some(counts), Some(Kind::Scan), Some(Source::Background)));
        let json = scan.json();
        assert_eq!((json["kind"].as_str(), json["source"].as_str()), (Some("scan"), Some("background")));
        assert_eq!(json["scan"], json!({ "files": 10, "withShaders": 2, "blobs": 759, "unreadable": 3 }));
        assert!(json.get("reason").is_none());
    }

    #[test]
    fn a_compile_before_launch_only_shows_in_the_list_when_it_did_something() {
        let launch = Ran { prelaunch: true, ..ran(Kind::Compile, Source::Now) };
        assert!(finished_entry("bd2", &Outcome::Done, &launch, false).is_some());
        let failed = finished_entry("bd2", &Outcome::failed(Code::Device, "x"), &launch, false).unwrap();
        assert!(failed.prelaunch && failed.code.as_deref() == Some("device"));
        assert!(finished_entry("bd2", &Outcome::Nothing, &launch, false).is_none());
        assert!(finished_entry("bd2", &Outcome::Unsupported(Unsupported::Gpu), &launch, false).is_none());
        assert!(finished_entry("bd2", &Outcome::Stopped, &launch, false).is_none());
    }

    #[test]
    fn a_failed_state_save_keeps_its_own_code_through_the_saved_finished_list() {
        let outcome = Outcome::failed(Code::StateWrite, "could not save state.json");
        let failed = finished_entry("bd2", &outcome, &ran(Kind::Compile, Source::Manual), true).unwrap();
        assert_eq!(failed.code.as_deref(), Some("stateWrite"));
        assert_ne!(Code::StateWrite.as_str(), Code::PackWrite.as_str());
        let back: Finished = serde_json::from_str(&serde_json::to_string(&failed).unwrap()).unwrap();
        assert_eq!((back.ended, back.code.as_deref()), (Ended::Failed, Some("stateWrite")));
        assert_eq!(back.json()["code"], "stateWrite");
    }

    #[test]
    fn an_entry_saved_before_codes_loads_its_reason_as_the_code() {
        let old: Finished =
            serde_json::from_str(r#"{"gameId":"bd2","ended":"unsupported","reason":"needsRecording","secs":null,"atMs":5}"#)
                .unwrap();
        assert_eq!((old.code.as_deref(), old.kind, old.source, old.scan), (Some("needsRecording"), None, None, None));
        let back: Finished = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
        assert_eq!(back.code.as_deref(), Some("needsRecording"));
        let entry = Finished::unsupported("bd2", Unsupported::NotDirectX, Kind::Scan);
        assert_eq!((entry.code.as_deref(), entry.kind, entry.source), (Some("notDirectX"), Some(Kind::Scan), Some(Source::Now)));
    }
}
