// ------------ Shader Recorder Report Tests ------------
// Full, recorded, stopped and failed sessions, skipped pipelines put into words, the recorder's log, and the
// helper's exit codes and own words.

use super::*;
use crate::backend::shaders::recorder::tests::scratch;
use std::time::Duration;

fn facts() -> Facts {
    Facts {
        snapshot: None,
        log: LogFacts::default(),
        exit: None,
        helper_log: false,
        dll_log: false,
        bytes_before: 0,
        bytes_after: 0,
        shaders_before: Some(0),
        shaders_after: None,
        secs: None,
    }
}

fn status(report: &Value) -> &str {
    report["status"].as_str().unwrap()
}

fn snap(status: u32, stage: u32, recorded: u32, error: &str) -> Snapshot {
    Snapshot { status, stage, recorded, error: error.to_string(), limit_mb: 0, skipped: [0; SKIP_REASONS] }
}

#[test]
fn a_hooked_session_that_found_the_recording_at_its_limit_says_full_not_nothing_new() {
    let at_limit = |bytes_after| Facts {
        snapshot: Some(Snapshot { limit_mb: 256, ..snap(STATUS_RECORDING, STAGE_HOOKED, 0, "") }),
        helper_log: true,
        bytes_before: 256 << 20,
        bytes_after,
        shaders_before: Some(900),
        shaders_after: Some(900),
        ..facts()
    };
    let report = build_report(&at_limit(256 << 20));
    assert_eq!((status(&report), report["error"].clone()), ("full", Value::Null));
    assert_eq!(status(&build_report(&at_limit((256 << 20) - 1))), "nothing-new");
    let grew = Facts { shaders_after: Some(905), ..at_limit((256 << 20) + 9000) };
    assert_eq!(status(&build_report(&grew)), "recorded", "shaders saved before the limit still count");
    let unlimited = Facts { snapshot: Some(snap(STATUS_RECORDING, STAGE_HOOKED, 0, "")), ..at_limit(1 << 40) };
    assert_eq!(status(&build_report(&unlimited)), "nothing-new");
}

#[test]
fn the_recorders_limit_line_says_full_even_when_its_session_is_gone() {
    let line = |text: &str| format!("2026-10-19T10:00:00.000Z {text}\n");
    let mut log = line("the recording reached its 256 MB limit, so nothing new is saved");
    log += &line(&format!("{DLL_LOG_MARK} in pid 7"));
    log += &line("hooked Direct3D 11");
    assert!(!log_facts("", &log).full, "an earlier session's limit doesn't count");
    log += &line(&format!("the recording reached its 256{LIMIT_REACHED_LINE}"));
    let read = log_facts("", &log);
    assert!(read.full && read.hooked);
    let gone = Facts { log: read, helper_log: true, shaders_before: Some(40), shaders_after: Some(40), ..facts() };
    assert_eq!((status(&build_report(&gone)), build_report(&gone)["error"].clone()), ("full", Value::Null));
    let grew = Facts { shaders_after: Some(52), ..gone };
    assert_eq!(status(&build_report(&grew)), "recorded");
}

#[test]
fn a_recording_that_saved_shaders_and_then_failed_stays_recorded_with_its_error() {
    let report = build_report(&Facts {
        snapshot: Some(snap(STATUS_FAILED, STAGE_HOOKED, 6, "The recording could not be written (disk full).")),
        helper_log: true,
        shaders_before: Some(10),
        shaders_after: Some(16),
        ..facts()
    });
    assert_eq!((status(&report), report["added"].as_u64()), ("recorded", Some(6)));
    assert!(report["error"].as_str().is_some_and(|error| error.contains("written")));
    let payload = recorded_payload("bd2", &report, Some("dx12"));
    assert_eq!((payload["status"].as_str(), payload["api"].as_str()), (Some("recorded"), Some("dx12")));
    assert_eq!(recorded_payload("bd2", &report, None)["api"], Value::Null);
}

#[test]
fn skipped_pipelines_are_counted_by_reason_and_put_into_words() {
    let mut counted = snap(STATUS_RECORDING, STAGE_HOOKED, 0, "");
    counted.skipped[SKIP_BEFORE_RECORDER] = 12;
    counted.skipped[SKIP_QUEUE_FULL] = 2;
    let report = build_report(&Facts { snapshot: Some(counted), helper_log: true, ..facts() });
    assert_eq!(report["skipped"]["beforeRecorder"], 12);
    assert_eq!((report["skipped"]["unsupported"].as_u64(), report["skipped"]["queueFull"].as_u64()), (Some(0), Some(2)));
    let line = skip_sentence(&report).unwrap();
    assert!(line.contains("12 were made with a root signature from before the recorder attached"), "{line}");
    assert!(line.contains("2 came while the recorder's queue was full") && !line.contains("could not be read"), "{line}");
    assert_eq!(skip_sentence(&build_report(&facts())), None);
    assert_eq!(recorded_payload("wuwa", &report, Some("dx12"))["beforeRecorder"], 12, "the event carries what came too early");
    assert_eq!(recorded_payload("wuwa", &build_report(&facts()), None)["beforeRecorder"], 0);
}

#[test]
fn the_recorders_log_gives_the_early_count_and_a_hooked_game_that_made_no_pipeline_its_own_status() {
    let line = |text: &str| format!("2026-10-19T10:00:00.000Z {text}\n");
    let mut log = line("an earlier session");
    log += &line(NO_PIPELINES_LINE);
    log += &line(&format!("{DLL_LOG_MARK} in pid 7"));
    log += &line("hooked Direct3D 12");
    log += &line("325 new entries saved, 325 in the recording");
    log += &line(&format!("4{EARLY_ROOTS_LINE}"));
    log += &line(&format!("9{EARLY_ROOTS_LINE}"));
    let facts_of = |dll: &str| log_facts("", dll);
    let read = facts_of(&log);
    assert_eq!((read.early, read.no_pipelines, read.saved), (9, false, 325), "only this session's lines count");

    let stalled = log.clone() + &line(NO_PIPELINES_LINE);
    let read = facts_of(&stalled);
    assert!(read.no_pipelines && read.hooked);
    let report = build_report(&Facts {
        snapshot: Some(snap(STATUS_RECORDING, STAGE_HOOKED, 325, "")),
        log: read,
        helper_log: true,
        shaders_after: Some(325),
        ..facts()
    });
    assert_eq!((status(&report), report["added"].as_u64()), ("no-pipelines", Some(325)), "not recorded or nothing new");
    assert_eq!(report["skipped"]["beforeRecorder"], 9, "the log's count stands in for a session that is gone");
    assert!(!facts_of(&(stalled + &line(PIPELINES_AFTER_ALL_LINE))).no_pipelines, "a pipeline came after all");
}

#[test]
fn a_game_left_out_while_another_was_recorded_says_so() {
    let report = build_report(&Facts { exit: Some(BUSY), ..facts() });
    assert_eq!(status(&report), "busy");
    assert_eq!(report["attached"], false);
    assert!(report["error"].as_str().unwrap().contains("another game"));
    let payload = recorded_payload("bd2", &report, None);
    assert_eq!(payload["status"], "busy");
}

#[test]
fn a_stopped_recording_is_not_a_failure() {
    let before_hooks = snap(STATUS_STOPPED, 2, 0, "");
    let report = build_report(&Facts { snapshot: Some(before_hooks), helper_log: true, ..facts() });
    assert_eq!(status(&report), "stopped");
    assert!(report["error"].is_null());
    let report = build_report(&Facts { exit: Some(EXIT_STOPPED), helper_log: true, ..facts() });
    assert_eq!(status(&report), "stopped", "the helper stopped before the recorder reached the game");
    let hooked = snap(STATUS_STOPPED, STAGE_HOOKED, 4, "");
    let report = build_report(&Facts {
        snapshot: Some(hooked),
        exit: Some(EXIT_STOPPED),
        helper_log: true,
        shaders_before: Some(10),
        shaders_after: Some(14),
        ..facts()
    });
    assert_eq!((status(&report), report["added"].as_u64()), ("recorded", Some(4)), "what came before the stop counts");
    assert_eq!(exit_sentence(LEFT_RUNNING), None);
    assert_eq!(exit_sentence(CANCELLED), None, "a helper called off for a launch that failed is no failure of its own");
    assert!(explain_exit(EXIT_STOPPED).contains("stopped"));
}

#[test]
fn a_helper_that_rejected_its_arguments_is_reported_as_out_of_date() {
    let report = build_report(&Facts { exit: Some(2), ..facts() });
    assert_eq!(status(&report), "helper-exited");
    assert_eq!(report["attached"], false);
    assert!(report["error"].as_str().unwrap().contains("arguments"));
}

#[test]
fn a_declined_prompt_and_a_failed_start_are_told_apart() {
    let declined = build_report(&Facts { exit: Some(DECLINED), ..facts() });
    assert_eq!(status(&declined), "helper-exited");
    assert!(declined["error"].as_str().unwrap().contains("declined"));
    let missing = build_report(&Facts { exit: Some(NOT_STARTED), ..facts() });
    assert!(missing["error"].as_str().unwrap().contains("could not start"));
}

#[test]
fn a_hook_that_never_ran_is_a_failure_with_the_helpers_own_words() {
    let message = "The recorder attached to the game but its code never started running.";
    let report = build_report(&Facts {
        helper_log: true,
        exit: Some(1),
        log: LogFacts { failure: Some(message.to_string()), ..LogFacts::default() },
        ..facts()
    });
    assert_eq!(status(&report), "failed");
    assert_eq!(report["error"], message);
    assert_eq!(report["attached"], false);
}

#[test]
fn the_sessions_own_error_wins_while_the_status_is_failed() {
    let report = build_report(&Facts {
        snapshot: Some(snap(STATUS_FAILED, 0, 0, "from the section")),
        helper_log: true,
        log: LogFacts { failure: Some("from the log".into()), ..LogFacts::default() },
        ..facts()
    });
    assert_eq!(report["error"], "from the section");
}

#[test]
fn hooked_without_new_shaders_is_nothing_new() {
    let report = build_report(&Facts {
        helper_log: true,
        log: LogFacts { hooked: true, ..LogFacts::default() },
        shaders_before: Some(28),
        shaders_after: Some(28),
        ..facts()
    });
    assert_eq!(status(&report), "nothing-new");
    assert_eq!(report["attached"], true);
    assert_eq!(report["added"], 0);
    assert_eq!(report["total"], 28);
    assert!(report["error"].is_null());
}

#[test]
fn new_shaders_make_a_recorded_report_with_the_counts() {
    let report = build_report(&Facts {
        helper_log: true,
        log: LogFacts { saved: 12, hooked: true, ..LogFacts::default() },
        shaders_before: Some(28),
        shaders_after: Some(40),
        ..facts()
    });
    assert_eq!(status(&report), "recorded");
    assert_eq!(report["added"], 12);
    assert_eq!(report["total"], 40);
}

#[test]
fn the_pack_growing_counts_even_when_the_logs_are_gone() {
    let report = build_report(&Facts { shaders_before: Some(5), shaders_after: Some(9), bytes_before: 100, bytes_after: 900, ..facts() });
    assert_eq!(status(&report), "recorded");
    assert_eq!(report["added"], 4);
    assert_eq!(report["attached"], true);
}

#[test]
fn attached_but_never_hooked_says_which_part_is_missing() {
    let report = build_report(&Facts {
        snapshot: Some(snap(STATUS_ATTACHED, 2, 0, "")),
        helper_log: true,
        ..facts()
    });
    assert_eq!(status(&report), "not-hooked");
    assert_eq!(report["attached"], true);
}

#[test]
fn a_helper_that_ran_but_never_reached_the_game_is_not_attached() {
    let report = build_report(&Facts { helper_log: true, ..facts() });
    assert_eq!(status(&report), "not-attached");
    assert_eq!(report["attached"], false);
    assert!(report["error"].as_str().unwrap().contains("recorder-helper.log"));
}

#[test]
fn a_launch_over_within_seconds_is_too_short_to_judge_not_a_failed_attach() {
    let attached = |secs| Facts { snapshot: Some(snap(STATUS_ATTACHED, 2, 0, "")), helper_log: true, secs, ..facts() };
    let unreached = |secs| Facts { helper_log: true, secs, ..facts() };
    let quick = [build_report(&attached(Some(12.0))), build_report(&unreached(Some(12.0)))];
    assert!(quick.iter().all(|report| status(report) == "too-short" && report["error"].is_null()));
    assert_eq!(status(&build_report(&attached(Some(30.0)))), "not-hooked");
    assert_eq!(status(&build_report(&unreached(Some(30.0)))), "not-attached");
    assert_eq!(status(&build_report(&attached(None))), "not-hooked", "a launch of unknown length");
    assert_eq!(status(&build_report(&Facts { secs: Some(5.0), ..facts() })), "not-started");
    let failed = Facts { log: LogFacts { failure: Some("blocked".into()), ..LogFacts::default() }, ..facts() };
    assert_eq!(status(&build_report(&Facts { secs: Some(5.0), helper_log: true, ..failed })), "failed");
}

#[test]
fn nothing_at_all_means_the_recorder_never_started() {
    let report = build_report(&facts());
    assert_eq!(status(&report), "not-started");
    assert_eq!(report["attached"], false);
    assert_eq!(report["added"], 0);
    assert_eq!(report["total"], 0);
}

#[test]
fn only_the_last_recorder_session_in_the_log_counts() {
    let dll = format!(
        "{DLL_LOG_MARK} in pid 10\nhooked Direct3D 11\n7 new entries saved, 7 in the recording\n\
             2026-10-18T09:00:00.000Z {DLL_LOG_MARK} in pid 20\n\
             2026-10-18T09:00:00.100Z recording to recording.pack (7 entries already in it)\n"
    );
    let facts = log_facts("", &dll);
    assert_eq!(facts.saved, 0);
    assert!(!facts.hooked);
    let both = format!(
        "{dll}2026-10-18T09:00:01.000Z hooked Direct3D 11\n\
             2026-10-18T09:00:02.000Z 3 new entries saved, 10 in the recording\n\
             2026-10-18T09:00:07.000Z 5 new entries saved, 12 in the recording\n"
    );
    let facts = log_facts("2026-10-17T23:05:28.123Z failed: it broke\n", &both);
    assert_eq!(facts.saved, 5);
    assert!(facts.hooked);
    assert_eq!(facts.failure.as_deref(), Some("it broke"));
    let untimed = format!("{DLL_LOG_MARK} in pid 30\nhooked Direct3D 12\n4 new entries saved, 4 in the recording\n");
    let facts = log_facts("", &untimed);
    assert_eq!((facts.saved, facts.hooked), (4, true), "a log from before lines had times still reads");
}

#[test]
fn a_launch_left_out_for_mods_or_anti_cheat_says_why_and_adds_nothing() {
    for (code, state) in [(MODDED, "modded"), (NEW_ANTI_CHEAT, "anti-cheat"), (UNCHECKED, "unchecked")] {
        let report = build_report(&Facts {
            exit: Some(code),
            shaders_before: Some(40),
            shaders_after: Some(40),
            ..facts()
        });
        assert_eq!(status(&report), state);
        assert_eq!((report["added"].as_u64(), report["attached"].as_bool()), (Some(0), Some(false)));
        assert!(report["error"].as_str().is_some_and(|error| !error.is_empty()));
        assert_eq!(recorded_payload("bd2", &report, None)["status"], state);
    }
}

#[test]
fn added_counts_shaders_not_every_saved_entry() {
    let report = build_report(&Facts {
        helper_log: true,
        snapshot: Some(snap(STATUS_RECORDING, 3, 90, "")),
        log: LogFacts { saved: 95, hooked: true, ..LogFacts::default() },
        shaders_before: Some(10),
        shaders_after: Some(40),
        ..facts()
    });
    assert_eq!(report["added"], 30);
    assert_eq!(report["total"], 40);
}

#[test]
fn entries_that_are_not_shaders_do_not_make_a_recorded_report() {
    let report = build_report(&Facts {
        helper_log: true,
        log: LogFacts { saved: 14, hooked: true, ..LogFacts::default() },
        shaders_before: Some(10),
        shaders_after: Some(10),
        ..facts()
    });
    assert_eq!(status(&report), "nothing-new");
    assert_eq!(report["added"], 0);
}

#[test]
fn the_recorders_own_counters_are_used_only_when_the_pack_cannot_be_compared() {
    let counted = Facts {
        helper_log: true,
        snapshot: Some(snap(STATUS_RECORDING, 3, 6, "")),
        log: LogFacts { saved: 8, hooked: true, ..LogFacts::default() },
        ..facts()
    };
    let unreadable = build_report(&Facts { shaders_after: None, ..counted });
    assert_eq!(unreadable["added"], 8);
    let counted = Facts {
        helper_log: true,
        log: LogFacts { saved: 8, hooked: true, ..LogFacts::default() },
        shaders_before: None,
        shaders_after: Some(50),
        ..facts()
    };
    assert_eq!(build_report(&counted)["added"], 8);
}

#[test]
fn exit_codes_are_explained_in_words() {
    assert!(explain_exit(2).contains("arguments"));
    assert!(explain_exit(0xC000_0135).contains("missing"));
    assert!(explain_exit(11).contains("another program"));
    assert_eq!(explain_exit(77), "exit code 0x4d");
    assert_eq!(exit_sentence(0), None);
}

#[test]
fn every_exit_code_the_helper_shares_has_its_own_wording() {
    let shared = [
        EXIT_FAILED,
        EXIT_BAD_ARGUMENTS,
        EXIT_NO_SECTION,
        EXIT_ALREADY_RECORDING,
        EXIT_FOREIGN_SECTION,
        EXIT_STOPPED,
        EXIT_ANTI_CHEAT,
        EXIT_UNCHECKED,
    ];
    for code in shared {
        assert!(!explain_exit(code).starts_with("exit code"), "{code}");
    }
    assert_eq!(exit_sentence(EXIT_OK), None);
}

fn baseline(since: SystemTime, dll_log_start: u64) -> Baseline {
    Baseline { since, dll_log_start, bytes: 0, shaders: Some(0) }
}

#[test]
fn logs_from_an_earlier_session_do_not_decide_this_ones_report() {
    let dir = scratch("stale");
    std::fs::write(dir.join(LOG_NAME), "2026-10-17T23:05:28.123Z failed: the old problem\n").unwrap();
    std::fs::write(
        dir.join(DLL_LOG_NAME),
        format!("{DLL_LOG_MARK} in pid 10\nhooked Direct3D 11\n7 new entries saved, 7 in the recording\n"),
    )
    .unwrap();
    let later = SystemTime::now() + Duration::from_secs(3600);
    let facts = facts_for(&dir, None, Some(DECLINED), baseline(later, 0));
    assert!(!facts.helper_log && !facts.dll_log);
    let report = build_report(&facts);
    assert_eq!(status(&report), "helper-exited");
    assert!(report["error"].as_str().unwrap().contains("declined"));
    assert_eq!(report["added"], 0);
    assert_eq!(report["attached"], false);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn logs_written_since_the_session_began_are_read() {
    let dir = scratch("fresh");
    std::fs::write(dir.join(LOG_NAME), "2026-10-17T23:05:28.123Z failed: the new problem\n").unwrap();
    let earlier = SystemTime::now() - Duration::from_secs(3600);
    let facts = facts_for(&dir, None, Some(1), baseline(earlier, 0));
    assert!(facts.helper_log);
    assert_eq!(facts.log.failure.as_deref(), Some("the new problem"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_the_recorder_log_written_after_the_session_began_counts() {
    let dir = scratch("offset");
    let path = dir.join(DLL_LOG_NAME);
    let old = format!("{DLL_LOG_MARK} in pid 10\nhooked Direct3D 11\n7 new entries saved, 7 in the recording\n");
    std::fs::write(&path, &old).unwrap();
    let start = old.len() as u64;

    let silent = facts_for(&dir, None, None, baseline(UNIX_EPOCH, start));
    assert!(!silent.dll_log);
    assert_eq!((silent.log.saved, silent.log.hooked), (0, false));

    let new = format!(
        "2026-10-18T09:00:00.000Z {DLL_LOG_MARK} in pid 20\n2026-10-18T09:00:01.000Z hooked Direct3D 12\n\
             2026-10-18T09:00:02.000Z 3 new entries saved, 10 in the recording\n"
    );
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut file, new.as_bytes()).unwrap();
    let current = facts_for(&dir, None, None, baseline(UNIX_EPOCH, start));
    assert!(current.dll_log);
    assert_eq!((current.log.saved, current.log.hooked), (3, true));

    std::fs::write(&path, format!("{DLL_LOG_MARK} in pid 30\n2 new entries saved, 2 in the recording\n")).unwrap();
    let started_over = facts_for(&dir, None, None, baseline(UNIX_EPOCH, start + 1000));
    assert_eq!(started_over.log.saved, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_report_after_the_recorder_started_its_long_log_over_still_finds_this_sessions_lines() {
    let dir = scratch("reset");
    let path = dir.join(DLL_LOG_NAME);
    let filler = "still waiting for Direct3D 11 (30 s)\n";
    let mut old = format!("{DLL_LOG_MARK} in pid 10\nhooked Direct3D 11\n");
    while old.len() as u64 <= DLL_LOG_KEPT {
        old.push_str(filler);
    }
    std::fs::write(&path, &old).unwrap();
    let start = Baseline::now(&dir).dll_log_start;
    assert_eq!(start, 0, "the recorder will start a log this long over");

    let mut new = format!("{DLL_LOG_MARK} in pid 20\nhooked Direct3D 12\n");
    while new.len() <= old.len() {
        new.push_str(filler);
    }
    new.push_str("3 new entries saved, 3 in the recording\n");
    std::fs::write(&path, &new).unwrap();
    let facts = facts_for(&dir, None, None, baseline(UNIX_EPOCH, start));
    assert_eq!((facts.log.saved, facts.log.hooked), (3, true));

    std::fs::write(&path, &old[..1000]).unwrap();
    assert_eq!(Baseline::now(&dir).dll_log_start, 1000, "a short log is kept, so only what follows counts");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_log_with_bytes_that_are_not_text_is_still_read() {
    let dir = scratch("lossy");
    let path = dir.join(DLL_LOG_NAME);
    let mut bytes = format!("{DLL_LOG_MARK} in pid 1\n").into_bytes();
    bytes.extend_from_slice(b"\xff\xfe junk\nhooked Direct3D 11\n4 new entries saved, 4 in the recording\n");
    std::fs::write(&path, bytes).unwrap();
    let facts = facts_for(&dir, None, None, baseline(UNIX_EPOCH, 0));
    assert_eq!((facts.log.saved, facts.log.hooked), (4, true));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_long_log_is_read_from_its_tail_starting_on_a_whole_line() {
    let dir = scratch("tail");
    let path = dir.join(DLL_LOG_NAME);
    let mut text = "0123456789\n".repeat(30_000);
    text.push_str("7 new entries saved, 7 in the recording\n");
    std::fs::write(&path, &text).unwrap();
    let read = read_log(&path, UNIX_EPOCH, 0).unwrap();
    assert!(read.len() as u64 <= LOG_READ_LIMIT);
    assert!(read.starts_with("0123456789\n"));
    assert!(read.ends_with("7 new entries saved, 7 in the recording\n"));
    assert_eq!(recent_text(b"ial line\n5 new entries saved".to_vec(), true), "5 new entries saved");
    assert_eq!(recent_text(b"no break".to_vec(), true), "");
    assert_eq!(recent_text(b"whole\n".to_vec(), false), "whole\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_recorded_event_counts_what_the_session_added() {
    let recorded = recorded_payload("bd2", &json!({ "attached": false, "added": 15, "total": 25, "error": "" }), None);
    assert_eq!((recorded["added"].as_u64(), recorded["total"].as_u64()), (Some(15), Some(25)));
    assert_eq!(recorded["attached"], true, "new shaders mean the recorder reached the game");
    assert_eq!(recorded["error"], Value::Null);
    let silent = recorded_payload("bd2", &json!({ "attached": false, "added": 0, "total": 10 }), None);
    assert_eq!((silent["added"].as_u64(), silent["attached"].clone()), (Some(0), Value::Bool(false)));
    assert_eq!(silent["total"], 10);
    let failed = recorded_payload("bd2", &json!({ "attached": false, "added": 0, "error": "blocked" }), None);
    assert_eq!(failed["error"], "blocked");
    let attached = recorded_payload("bd2", &json!({ "attached": true, "added": 0, "error": "" }), None);
    assert_eq!((attached["attached"].clone(), attached["error"].clone()), (Value::Bool(true), Value::Null));
    let nothing = recorded_payload("bd2", &Value::Null, None);
    assert_eq!((nothing["added"].as_u64(), nothing["total"].as_u64()), (Some(0), Some(0)));
    assert_eq!((nothing["attached"].clone(), nothing["beforeRecorder"].clone()), (Value::Bool(false), json!(0)));
}

#[test]
fn a_failed_attach_is_kept_until_the_recorder_reaches_the_game_and_a_short_launch_changes_nothing() {
    let ended = |status: &str, attached: bool, added: u64| {
        let report = json!({ "status": status, "attached": attached, "added": added });
        recorder_missed(&recorded_payload("bd2", &report, None))
    };
    for status in ["not-attached", "not-started", "helper-exited", "failed"] {
        assert_eq!(ended(status, false, 0), Some(true), "{status}");
    }
    assert_eq!(ended("recorded", false, 6), Some(false));
    assert_eq!(ended("nothing-new", true, 0), Some(false));
    for status in ["too-short", "busy", "modded", "anti-cheat", "unchecked", "missing"] {
        assert_eq!(ended(status, false, 0), None, "{status}");
    }
}
