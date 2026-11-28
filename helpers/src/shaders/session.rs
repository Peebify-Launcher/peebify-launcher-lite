// ------------ Recorder Session ------------
// The shared memory the recorder helper and DLL agree on (what to record and Peebify's stop one way; status, counts,
// skips and errors the other; a newer field reads zero from an older helper), and the helper's exit codes.

use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};

use crate::common::errbuf;
use crate::shaders::pack::Key;

pub const SECTION_NAME: &str = "Local\\Peebify.ShaderRecorder.v2";
pub const STOP_EVENT: &str = "Local\\Peebify.ShaderRecorder.Stop";
pub const DLL_NAME: &str = "peebify_shader_recorder.dll";
pub const EXPORT_NAME: &str = "RecorderProc";
pub const RECORDING_ASIDE_SUFFIX: &str = ".bad";

pub const SECTION_SIZE: usize = 4096;
pub const MAGIC: u32 = u32::from_le_bytes(*b"PSRC");
pub const LAYOUT_VERSION: u32 = 2;
pub const PATH_CAPACITY: usize = 520;
pub const ERROR_CAPACITY: usize = 256;

pub const STATUS_IDLE: u32 = 0;
pub const STATUS_WAITING: u32 = 1;
pub const STATUS_INJECTING: u32 = 2;
pub const STATUS_ATTACHED: u32 = 3;
pub const STATUS_RECORDING: u32 = 4;
pub const STATUS_FAILED: u32 = 5;
pub const STATUS_STOPPED: u32 = 6;

pub const COMMAND_NONE: u32 = 0;
pub const COMMAND_STOP: u32 = 1;

pub const STAGE_NONE: u32 = 0;
pub const STAGE_MATCHED: u32 = 1;
pub const STAGE_WRITER: u32 = 2;
pub const STAGE_HOOKED: u32 = 3;

pub const API_ANY: u32 = 0;
pub const API_D3D11: u32 = 1;
pub const API_D3D12: u32 = 2;

pub const SKIP_BEFORE_RECORDER: usize = 0;
pub const SKIP_UNSUPPORTED: usize = 1;
pub const SKIP_UNREADABLE: usize = 2;
pub const SKIP_QUEUE_FULL: usize = 3;
pub const SKIP_REASONS: usize = 4;

pub const EXIT_OK: u32 = 0;
pub const EXIT_FAILED: u32 = 1;
pub const EXIT_BAD_ARGUMENTS: u32 = 2;
pub const EXIT_NO_SECTION: u32 = 3;
pub const EXIT_ALREADY_RECORDING: u32 = 10;
pub const EXIT_FOREIGN_SECTION: u32 = 11;
pub const EXIT_STOPPED: u32 = 12;
pub const EXIT_ANTI_CHEAT: u32 = 13;
pub const EXIT_UNCHECKED: u32 = 14;

// Gives a recorder status code's name for logs, or unknown for one it doesn't know.
pub fn status_name(status: u32) -> &'static str {
    match status {
        STATUS_IDLE => "idle",
        STATUS_WAITING => "waiting",
        STATUS_INJECTING => "injecting",
        STATUS_ATTACHED => "attached",
        STATUS_RECORDING => "recording",
        STATUS_FAILED => "failed",
        STATUS_STOPPED => "stopped",
        _ => "unknown",
    }
}

#[repr(C, align(8))]
pub struct Session {
    pub magic: AtomicU32,
    pub layout_version: AtomicU32,
    pub game_pid: AtomicU32,
    pub command: AtomicU32,
    pub game_created: AtomicU64,
    pub status: AtomicU32,
    pub recorded: AtomicU32,
    pub api: AtomicU32,
    pub limit_mb: AtomicU32,
    pub path_len: AtomicU32,
    pub path: [AtomicU16; PATH_CAPACITY],
    pub error: [AtomicU8; ERROR_CAPACITY],
    pub dll_stage: AtomicU32,
    pub skipped: [AtomicU32; SKIP_REASONS],
    pub layouts: AtomicU32,
    pub reuse: AtomicU32,
}

const _: () = assert!(core::mem::size_of::<Session>() <= SECTION_SIZE);

impl Session {
    // Resets every field to idle and empty, then stamps the magic and layout version last.
    pub fn initialize(&self) {
        self.game_pid.store(0, Ordering::Relaxed);
        self.command.store(COMMAND_NONE, Ordering::Relaxed);
        self.game_created.store(0, Ordering::Relaxed);
        self.status.store(STATUS_IDLE, Ordering::Relaxed);
        self.recorded.store(0, Ordering::Relaxed);
        self.api.store(API_ANY, Ordering::Relaxed);
        self.limit_mb.store(0, Ordering::Relaxed);
        self.path_len.store(0, Ordering::Relaxed);
        self.clear_error();
        self.dll_stage.store(STAGE_NONE, Ordering::Relaxed);
        self.clear_skips();
        self.layouts.store(0, Ordering::Relaxed);
        self.reuse.store(0, Ordering::Relaxed);
        self.layout_version.store(LAYOUT_VERSION, Ordering::Relaxed);
        self.magic.store(MAGIC, Ordering::Release);
    }

    // Resets the counts, skips and error for a new attempt and sets what to record, then marks it waiting.
    pub fn begin_attempt(&self, api: u32, limit_mb: u32, layouts: bool, reuse: bool) {
        self.recorded.store(0, Ordering::Relaxed);
        self.dll_stage.store(STAGE_NONE, Ordering::Relaxed);
        self.api.store(api, Ordering::Relaxed);
        self.limit_mb.store(limit_mb, Ordering::Relaxed);
        self.layouts.store(u32::from(layouts), Ordering::Relaxed);
        self.reuse.store(u32::from(reuse), Ordering::Relaxed);
        self.clear_error();
        self.clear_skips();
        self.status.store(STATUS_WAITING, Ordering::Release);
    }

    // Zeroes every skip count.
    fn clear_skips(&self) {
        for count in &self.skipped {
            count.store(0, Ordering::Relaxed);
        }
    }

    // Reads how many pipelines were skipped for each reason.
    pub fn skips(&self) -> [u32; SKIP_REASONS] {
        core::array::from_fn(|reason| self.skipped[reason].load(Ordering::Relaxed))
    }

    // Tells whether the recorder should save Direct3D 11 input layouts.
    pub fn saves_layouts(&self) -> bool {
        self.layouts.load(Ordering::Acquire) != 0
    }

    // Tells whether the recorder may reuse pipelines it already saved.
    pub fn reuses_pipelines(&self) -> bool {
        self.reuse.load(Ordering::Acquire) != 0
    }

    // Tells whether the section was set up by a helper of this same layout version.
    pub fn is_valid(&self) -> bool {
        self.magic.load(Ordering::Acquire) == MAGIC
            && self.layout_version.load(Ordering::Relaxed) == LAYOUT_VERSION
    }

    // Hands the game's process, start time and recording path to the DLL, refusing an empty or too long path.
    pub fn publish(&self, game_pid: u32, created: u64, path: &str) -> bool {
        let units: Vec<u16> = path.encode_utf16().collect();
        if units.is_empty() || units.len() > PATH_CAPACITY {
            return false;
        }
        for (slot, unit) in self.path.iter().zip(&units) {
            slot.store(*unit, Ordering::Relaxed);
        }
        self.path_len.store(units.len() as u32, Ordering::Relaxed);
        self.game_created.store(created, Ordering::Relaxed);
        self.game_pid.store(game_pid, Ordering::Release);
        true
    }

    // Gives the published game's process id and start time.
    pub fn game(&self) -> (u32, u64) {
        let pid = self.game_pid.load(Ordering::Acquire);
        (pid, self.game_created.load(Ordering::Relaxed))
    }

    // Clears the published game only if it is still the one given, telling whether it was.
    pub fn finish(&self, game_pid: u32) -> bool {
        if game_pid == 0
            || self.game_pid.compare_exchange(game_pid, 0, Ordering::AcqRel, Ordering::Acquire).is_err()
        {
            return false;
        }
        self.game_created.store(0, Ordering::Relaxed);
        self.path_len.store(0, Ordering::Release);
        true
    }

    // Asks the recorder in the game to stop.
    pub fn request_stop(&self) {
        self.command.store(COMMAND_STOP, Ordering::Release);
    }

    // Tells whether a stop has been asked for.
    pub fn stop_requested(&self) -> bool {
        self.command.load(Ordering::Acquire) == COMMAND_STOP
    }

    // Reads the published recording path, or none when there is none or it is damaged.
    pub fn path(&self) -> Option<String> {
        let len = self.path_len.load(Ordering::Relaxed) as usize;
        if len == 0 || len > PATH_CAPACITY {
            return None;
        }
        let units: Vec<u16> = self.path[..len].iter().map(|u| u.load(Ordering::Relaxed)).collect();
        String::from_utf16(&units).ok()
    }

    // Empties the error message.
    pub fn clear_error(&self) {
        errbuf::clear(&self.error);
    }

    // Writes an error message and marks the session failed.
    pub fn fail(&self, message: &str) {
        errbuf::write(&self.error, message);
        self.status.store(STATUS_FAILED, Ordering::Release);
    }

    // Reads the error message the other side wrote.
    pub fn error_message(&self) -> String {
        errbuf::read(&self.error)
    }
}

#[cfg(windows)]
impl crate::common::section::Layout for Session {
    const NAME: &'static str = SECTION_NAME;
    const SIZE: usize = SECTION_SIZE;
    // Sets up a freshly created section by resetting the session to idle.
    fn initialize(&self) {
        Session::initialize(self);
    }
}

#[cfg(windows)]
pub type SessionView = crate::common::section::SectionView<Session>;

// ------------ Pipeline Creation Times ------------
// creates.bin beside the recording: each Direct3D 12 pipeline's first create time in a session, in microseconds, keyed
// like its item after a session start mark; written only while the launcher leaves the file there, up to a size cap.
pub const CREATES_NAME: &str = "creates.bin";
pub const CREATES_LIMIT: u64 = 4 << 20;
pub const CREATE_RECORD: usize = 24;
const SESSION_MARK: Key = [0xFF; 20];

pub struct Creates {
    pub started_secs: u32,
    pub times: Vec<(Key, u32)>,
}

// Builds one creates.bin record from a pipeline key and its create time in microseconds.
pub fn create_record(key: &Key, micros: u32) -> [u8; CREATE_RECORD] {
    let mut record = [0u8; CREATE_RECORD];
    record[..20].copy_from_slice(key);
    record[20..].copy_from_slice(&micros.to_le_bytes());
    record
}

// Builds the creates.bin mark that starts a session, holding its start time in seconds.
pub fn session_mark(started_secs: u32) -> [u8; CREATE_RECORD] {
    create_record(&SESSION_MARK, started_secs)
}

// Reads creates.bin into sessions of create times, dropping records before the first mark and a cut tail.
pub fn parse_creates(bytes: &[u8]) -> Vec<Creates> {
    let mut sessions: Vec<Creates> = Vec::new();
    for record in bytes.as_chunks::<CREATE_RECORD>().0 {
        let [key @ .., a, b, c, d] = *record;
        let value = u32::from_le_bytes([a, b, c, d]);
        if key == SESSION_MARK {
            sessions.push(Creates { started_secs: value, times: Vec::new() });
        } else if let Some(session) = sessions.last_mut() {
            session.times.push((key, value));
        }
    }
    sessions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_times_read_back_by_session_and_a_torn_tail_or_unmarked_start_is_dropped() {
        let mut bytes = create_record(&[7; 20], 5).to_vec();
        bytes.extend(session_mark(1_700_000_000));
        bytes.extend(create_record(&[1; 20], 42_000));
        bytes.extend(create_record(&[2; 20], 900));
        bytes.extend(session_mark(1_700_000_600));
        bytes.extend(create_record(&[1; 20], 4_000));
        bytes.extend(&create_record(&[3; 20], 1)[..10]);
        let sessions = parse_creates(&bytes);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].started_secs, 1_700_000_000);
        assert_eq!(sessions[0].times, vec![([1; 20], 42_000), ([2; 20], 900)]);
        assert_eq!((sessions[1].started_secs, sessions[1].times.clone()), (1_700_000_600, vec![([1; 20], 4_000)]));
        assert!(parse_creates(&[]).is_empty());
    }

    fn blank() -> Box<Session> {
        let session: Box<Session> = Box::new(unsafe { core::mem::zeroed() });
        session.initialize();
        session
    }

    #[test]
    fn a_published_path_reads_back_for_its_process() {
        let session = blank();
        assert!(session.is_valid());
        assert_eq!(session.path(), None);
        assert!(session.publish(42, 133_000_000_000_000_000, "C:\\Users\\Zoë\\shaders\\recording.pack"));
        assert_eq!(session.game(), (42, 133_000_000_000_000_000));
        assert_eq!(session.path().as_deref(), Some("C:\\Users\\Zoë\\shaders\\recording.pack"));
    }

    #[test]
    fn a_new_attempt_clears_what_the_last_one_left() {
        let session = blank();
        session.fail("it went wrong");
        session.recorded.store(5, Ordering::Relaxed);
        session.dll_stage.store(STAGE_HOOKED, Ordering::Relaxed);
        session.skipped[SKIP_BEFORE_RECORDER].store(7, Ordering::Relaxed);
        session.begin_attempt(API_D3D12, 300, true, true);
        assert!(session.saves_layouts() && session.reuses_pipelines());
        session.begin_attempt(API_D3D12, 300, false, false);
        assert!(!session.saves_layouts() && !session.reuses_pipelines(), "each attempt says it again");
        assert_eq!(session.status.load(Ordering::Relaxed), STATUS_WAITING);
        assert_eq!(session.recorded.load(Ordering::Relaxed), 0);
        assert_eq!(session.dll_stage.load(Ordering::Relaxed), STAGE_NONE);
        assert_eq!(session.api.load(Ordering::Relaxed), API_D3D12);
        assert_eq!(session.limit_mb.load(Ordering::Relaxed), 300);
        assert_eq!(session.error_message(), "");
        assert_eq!(session.skips(), [0; SKIP_REASONS]);
    }

    #[test]
    fn the_layouts_field_comes_after_every_older_one_so_an_older_section_reads_it_as_off() {
        let session = blank();
        session.layouts.store(1, Ordering::Relaxed);
        session.dll_stage.store(STAGE_HOOKED, Ordering::Relaxed);
        let base = core::ptr::from_ref(&*session) as usize;
        let at = |field: usize| field - base;
        assert!(at(core::ptr::from_ref(&session.layouts) as usize) > at(core::ptr::from_ref(&session.skipped) as usize));
        assert!(at(core::ptr::from_ref(&session.reuse) as usize) > at(core::ptr::from_ref(&session.layouts) as usize));
        assert_eq!(session.dll_stage.load(Ordering::Relaxed), STAGE_HOOKED, "the stage keeps its own values");
        session.reuse.store(1, Ordering::Relaxed);
        session.initialize();
        assert!(!session.saves_layouts() && !session.reuses_pipelines());
        assert_eq!(LAYOUT_VERSION, 2, "an added field doesn't need a new layout");
    }

    #[test]
    fn every_status_has_a_name() {
        let names: Vec<_> = (STATUS_IDLE..=STATUS_STOPPED).map(status_name).collect();
        assert_eq!(names, ["idle", "waiting", "injecting", "attached", "recording", "failed", "stopped"]);
        assert_eq!(status_name(99), "unknown");
    }

    #[test]
    fn empty_and_oversized_paths_are_refused() {
        let session = blank();
        assert!(!session.publish(1, 5, ""));
        assert!(!session.publish(1, 5, &"x".repeat(PATH_CAPACITY + 1)));
        assert!(session.publish(1, 5, &"x".repeat(PATH_CAPACITY)));
    }

    #[test]
    fn a_stop_reads_back_through_the_layout_and_only_a_new_session_clears_it() {
        let session = blank();
        assert_eq!((LAYOUT_VERSION, SECTION_NAME), (2, "Local\\Peebify.ShaderRecorder.v2"));
        assert!(!session.stop_requested());
        session.request_stop();
        assert_eq!(session.command.load(Ordering::Relaxed), COMMAND_STOP);
        session.begin_attempt(API_D3D11, 0, false, false);
        assert!(session.stop_requested(), "a new attempt keeps the stop");
        session.initialize();
        assert_eq!(session.command.load(Ordering::Relaxed), COMMAND_NONE);
    }

    #[test]
    fn a_finished_attempt_leaves_no_game_behind_but_keeps_its_outcome_and_the_stop() {
        let session = blank();
        assert!(session.publish(42, 7, "C:\\data\\recording.pack"));
        session.status.store(STATUS_RECORDING, Ordering::Relaxed);
        session.recorded.store(9, Ordering::Relaxed);
        session.request_stop();
        assert!(!session.finish(43), "another attempt's game is left alone");
        assert_eq!(session.game(), (42, 7));
        assert!(session.finish(42));
        assert_eq!(session.game(), (0, 0));
        assert_eq!(session.path(), None);
        assert_eq!(session.status.load(Ordering::Relaxed), STATUS_RECORDING);
        assert_eq!(session.recorded.load(Ordering::Relaxed), 9);
        assert!(session.stop_requested(), "the DLL still in the game reads the stop");
        assert!(!session.finish(0));
    }
}
