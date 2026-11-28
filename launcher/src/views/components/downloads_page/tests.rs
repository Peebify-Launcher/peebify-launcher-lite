// ------------ Downloads Page Tests ------------
// The queue's hint, note and count for each holder, a card's status words, outcomes and the retry offer,
// updates already downloading left out, the list's order check, and the model the page draws from the stores.

use super::*;
use crate::views::store::downloads_store::SpeedSamples;

fn job(id: &str, game: &str, phase: &str, change: impl FnOnce(&mut QueueJob)) -> QueueJob {
    let (id, game_id, kind, phase) = (id.to_string(), game.to_string(), "update".to_string(), phase.to_string());
    let mut job = QueueJob { id, game_id, kind, phase, ..QueueJob::default() };
    change(&mut job);
    job
}

fn entry(phase: HistoryPhase, kind: &str, error: Option<&str>) -> HistoryEntry {
    let (key, game_id, error) = (format!("{kind}-1"), "zzz".to_string(), error.map(str::to_string));
    let kind = kind.to_string();
    HistoryEntry { key, game_id, kind, phase, error, message: None, finished_at: 0.0, freed_bytes: 0.0 }
}

#[test]
fn the_queue_names_the_job_it_waits_behind() {
    let hsr = game_name("hsr");
    let words = queue_words(&[job("a", "hsr", "downloading", |_| {})], 2);
    assert_eq!(words.start_hint, named("downloads.queue.startNowPauses", &hsr));
    assert_eq!(words.wait_note, named("downloads.queue.startsAfter", &hsr));
    assert_eq!(words.count, counted("downloads.queue.countAfter", 2, Some(&hsr)));
    let words = queue_words(&[job("a", "hsr", "downloading", |j| j.paused = true)], 1);
    assert_eq!(words.start_hint, t("downloads.queue.startNow"));
    assert_eq!(words.wait_note, named("downloads.queue.holderPaused", &hsr));
    assert_eq!(words.count, counted("downloads.queue.countAfterPaused", 1, Some(&hsr)));
    let two = [job("a", "hsr", "extracting", |_| {}), job("b", "zzz", "downloading", |_| {})];
    let words = queue_words(&two, 3);
    assert_eq!(words.start_hint, t("downloads.queue.moveToFront"));
    assert_eq!(words.wait_note, t("downloads.queue.startsAfterAny"));
    assert_eq!(words.count, counted("downloads.queue.count", 3, None));
    let words = queue_words(&[], 1);
    assert_eq!(words.start_hint, t("downloads.queue.startNow"));
    assert_eq!(words.wait_note, t("downloads.queue.waitingToStart"));
    assert_eq!(counted("downloads.queue.count", 2, None), "2 waiting");
}

#[test]
fn a_card_says_how_far_how_fast_and_why_it_waits() {
    let busy = job("a", "hsr", "downloading", |j| {
        (j.total, j.downloaded, j.network_speed, j.disk_speed, j.eta_secs) = (2e9, 5e8, 4e6, 9e6, 90.0);
    });
    let sizes = [("done", Arg::Text(fmt_bytes(5e8))), ("total", Arg::Text(fmt_bytes(2e9)))];
    let progress = tv("downloads.job.progress", &sizes);
    let left = tv("downloads.job.timeLeft", &[("eta", Arg::Text(fmt_eta(90.0)))]);
    assert_eq!(card_stats(&busy), format!("{progress} · {} · {left}", fmt_speed(4e6)));
    let disk = QueueJob { network_speed: 0.0, eta_secs: 0.0, total: 0.0, ..busy.clone() };
    assert_eq!(card_stats(&disk), fmt_speed(9e6));
    let waiting = QueueJob { waiting_network: true, ..busy.clone() };
    assert_eq!(card_stats(&waiting), format!("{progress} · {}", t("downloads.job.resumesAutomatically")));
    let held = QueueJob { held_for_game: true, ..busy.clone() };
    assert_eq!(card_stats(&held), format!("{progress} · {}", t("downloads.job.resumesAfterGame")));
    assert_eq!(card_stats(&QueueJob { held_for_game: true, paused: true, ..busy.clone() }), progress);
    let parked = QueueJob { parked: true, ..busy.clone() };
    assert_eq!(card_label(&parked, Some("Genshin")), named("downloads.job.waitingFor", "Genshin"));
    assert_eq!(card_label(&parked, None), phase_label(&parked));
    assert_eq!(card_label(&busy, Some("Genshin")), phase_label(&busy));
    let patching = QueueJob { phase: "patching".to_string(), network_speed: 0.0, eta_secs: 0.0, ..busy.clone() };
    assert_eq!(card_stats(&patching), "");
    let half = job("a", "hsr", "downloading", |j| (j.total, j.percent) = (10.0, 50.0));
    assert_eq!(percent_text(&half, "update"), "47%");
}

#[test]
fn a_finished_job_names_its_outcome_and_offers_a_retry() {
    assert_eq!(outcome_text(&entry(HistoryPhase::Done, "install", None)), "installed");
    assert_eq!(outcome_text(&entry(HistoryPhase::Error, "uninstall", None)), "removal failed");
    assert_eq!(outcome_text(&entry(HistoryPhase::Done, "shaders", None)), t("downloads.outcome.finished"));
    let odd = [("kind", Arg::Text("shaders".to_string()))];
    let cancelled = outcome_text(&entry(HistoryPhase::Cancelled, "shaders", None));
    assert_eq!(cancelled, tv("downloads.outcome.otherCancelled", &odd));
    assert_eq!(
        outcome_text(&entry(HistoryPhase::Error, "shaders", None)),
        tv("downloads.outcome.otherFailed", &odd)
    );
    assert_eq!(outcome_text(&entry(HistoryPhase::Done, "cleanup", None)), "cleaned up");
    let failed = entry(HistoryPhase::Error, "cleanup", Some("Game path not set."));
    assert!(offer_retry(&failed) && offer_retry(&entry(HistoryPhase::Error, "repair", None)));
    assert!(!offer_retry(&entry(HistoryPhase::Error, "move", None)));
    assert!(!offer_retry(&entry(HistoryPhase::Cancelled, "install", None)));
    assert_eq!(detail_of(&failed), Some(("Game path not set.".to_string(), Color { a: 0.85, ..DANGER_SOFT })));
    assert_eq!(detail_of(&entry(HistoryPhase::Error, "install", Some(""))), None);
    let done = HistoryEntry { message: Some("Patched".to_string()), ..entry(HistoryPhase::Done, "update", None) };
    assert_eq!(detail_of(&done), Some(("Patched".to_string(), white(0.55))));
    let freed = format!("Freed {} of old files", fmt_bytes(4e9));
    let cleaned = HistoryEntry { freed_bytes: 4e9, ..done.clone() };
    assert_eq!(detail_of(&cleaned), Some((format!("Patched · {freed}"), white(0.55))));
    let quiet = HistoryEntry { freed_bytes: 4e9, ..entry(HistoryPhase::Done, "update", None) };
    assert_eq!(detail_of(&quiet), Some((freed, white(0.55))));
    assert_eq!(outcome_mark(HistoryPhase::Cancelled).2, "downloads.history.stopped");
    assert_eq!(outcome_mark(HistoryPhase::Done).1, Color { r: 0x6e, g: 0xe7, b: 0xb7, a: 1.0 });
    assert_eq!(outcome_mark(HistoryPhase::Error).1, DANGER_SOFT);
}

#[test]
fn a_row_keeps_its_place_unless_the_order_changed() {
    assert!(keeps_order(&["a", "b"], &["a", "b", "c"]));
    assert!(keeps_order(&["a", "b", "c"], &["a", "c"]));
    assert!(keeps_order(&[], &["a", "b"]));
    assert!(!keeps_order(&["a", "b"], &["b", "a"]));
    assert!(!keeps_order(&["a", "b"], &["c", "a", "b"]));
    assert!(!keeps_order(&["a", "b"], &["a", "c", "b"]));
}

#[test]
fn the_model_follows_the_queue_the_samples_and_the_history() {
    let mut stores = Stores::default();
    assert!(!Model::of(&stores, 0.0, 2).hydrated);
    stores.queue.hydrated = true;
    (stores.games.updates, stores.games.running) = (vec![GameId::Hsr, GameId::Zzz], vec![GameId::Zzz]);
    let model = Model::of(&stores, 0.0, 2);
    assert_eq!((model.active, model.updates.len()), (false, 2));
    assert!(model.updates[1].1.running && !model.updates[0].1.running);
    stores.queue.jobs = vec![
        job("a", "hsr", "downloading", |j| j.base_kind = Some("install".to_string())),
        job("b", "wuwa", "downloading", |j| j.parked = true),
        job("c", "genshin", "queued", |_| {}),
        job("d", "zzz", "queued", |_| {}),
        job("e", "zzz", "done", |_| {}),
    ];
    let moving = SpeedSamples { network: vec![0.0, 5.0], disk: vec![0.0, 1.0] };
    stores.downloads.by_job.insert("a".to_string(), moving.clone());
    stores.downloads.by_job.insert("b".to_string(), SpeedSamples { network: vec![0.0; 2], disk: vec![0.0; 2] });
    let model = Model::of(&stores, 0.0, 1);
    assert!(model.active && model.cards.iter().map(|(key, _)| key.as_str()).eq(["a", "b"]));
    let (first, second) = (&model.cards[0].1, &model.cards[1].1);
    assert_eq!((first.kind.as_str(), first.samples.as_ref(), first.columns), ("install", Some(&moving), 1));
    assert_eq!((first.waiting_for.clone(), second.samples.clone()), (None, None));
    assert_eq!(second.waiting_for, Some(game_name("hsr")));
    let notes: Vec<(usize, String)> =
        model.queued.iter().map(|(_, row)| (row.position, row.note.clone())).collect();
    assert_eq!(notes, [(1, t("downloads.queue.startsAfterAny")), (2, t("downloads.queue.waitingToStart"))]);
    assert_eq!(model.queue_count, counted("downloads.queue.count", 2, None));
    assert!(model.updates.is_empty());
    (stores.games.installed, stores.games.updates) = (vec![GameId::Zzz], vec![GameId::Hsr]);
    let failed = entry(HistoryPhase::Error, "cleanup", Some("Lost the connection to the download server."));
    stores.downloads.history = vec![failed];
    let model = Model::of(&stores, 120_000.0, 2);
    let row = &model.history[0].1;
    assert_eq!((row.active, row.retry), (true, true));
    assert_eq!(row.when, fmt_rel_time(0.0, 120_000.0));
    assert_eq!(pending_updates(&[GameId::Hsr, GameId::Nte], &stores.queue.jobs), [GameId::Nte]);
}
