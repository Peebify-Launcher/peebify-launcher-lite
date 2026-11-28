// ------------ Shader Queue Tests ------------
// Why a game waits and the note under it, the time the waiting games take, the idle line, the cache warning's key,
// and which of the three stages a running compile is in.

use super::*;
use crate::views::lib::ipc_shaders::ShaderQueueSource;
use crate::views::lib::shaders_cache::QueueWarningKind;

fn item(id: &str) -> ShaderQueueItem {
    ShaderQueueItem { game_id: id.to_string(), ..ShaderQueueItem::default() }
}

#[test]
fn a_waiting_scan_says_what_it_will_do_and_a_compile_says_how_much() {
    let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..item("genshin") };
    assert_eq!(wait_note(&scan, None), t("shaders.queue.waitScan"));
    let check = ShaderQueueItem { then_compile: true, ..scan };
    assert_eq!(wait_note(&check, None), t("shaders.queue.waitCheck"));
    assert_eq!(wait_note(&item("genshin"), None), t("shaders.queue.waitCheck"));
    let game = ShaderGameStatus { pending: 1200.0, ..ShaderGameStatus::default() };
    let pipelines = tv("shaders.queue.pipelines", &[("count", Arg::Number(1200.0)), ("n", Arg::Text(num(1200.0)))]);
    assert_eq!(wait_note(&item("genshin"), Some(&game)), pipelines);
    let idle = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Idle), ..item("genshin") };
    assert_eq!(wait_note(&idle, Some(&game)), format!("{pipelines} · {}", t("shaders.status.scheduledIdle")));
    assert_eq!(wait_reason(ShaderWaitingFor::Paused), "shaders.queue.paused");
    assert_eq!(wait_reason(ShaderWaitingFor::NoCard), "shaders.status.waitsNoCard");
}

#[test]
fn the_waiting_games_add_up_their_time_from_the_item_or_the_game() {
    let planned = ShaderQueueItem { estimate_secs: Some(120.0), ..item("genshin") };
    let game =
        ShaderGameStatus { game_id: "zzz".to_string(), estimate_secs: Some(60.0), ..ShaderGameStatus::default() };
    let time = up_next_time(&[planned, item("zzz")], &[game]);
    assert_eq!(time, tv("shaders.status.estimate", &[("time", Arg::Text(fmt_secs(180.0)))]));
    assert_eq!(up_next_time(&[item("hsr")], &[]), "");
}

#[test]
fn the_idle_card_says_press_start_what_the_next_waits_for_or_what_is_ready() {
    let waiting = ShaderQueueItem { source: ShaderQueueSource::Manual, ..item("genshin") };
    let queue = ShaderQueueState { items: vec![waiting.clone()], ..ShaderQueueState::default() };
    assert_eq!(idle_text(&queue, Some(&waiting), 0), t("shaders.status.pressStart"));
    let started = ShaderQueueState { started: true, ..queue };
    let busy = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Busy), ..waiting };
    assert_eq!(idle_text(&started, Some(&busy), 0), t("shaders.status.waitsBusy"));
    let empty = ShaderQueueState::default();
    assert_eq!(idle_text(&empty, None, 2), tv("shaders.overview.idleReady", &count(2)));
    assert_eq!(idle_text(&empty, None, 0), t("shaders.overview.idleDone"));
}

#[test]
fn the_cache_warning_is_worded_from_its_kind() {
    let warning = QueueCacheWarning {
        kind: QueueWarningKind::TooBig,
        bytes: 2048.0,
        limit: Some(1024.0),
        game_id: Some("genshin".to_string()),
        over: None,
        games: Vec::new(),
    };
    let words_of = warning_words(&warning);
    assert!(!words_of.starts_with("shaders.queue.warning."), "{words_of}");
    assert!(words_of.contains(&shader_game_name("genshin")), "{words_of}");
}

#[test]
fn a_running_compile_fills_the_stages_before_its_own() {
    let job = |phase| ShaderJob { phase, ..ShaderJob::default() };
    let compile = item("genshin");
    let checking = stages(&compile, Some(&job(ShaderPhase::Scanning)), 40.0);
    assert_eq!((checking.fills, checking.current), ([40.0, 0.0, 0.0], 0));
    assert_eq!(checking.labels[0], t("shaders.queue.checking"));
    let compiling = stages(&compile, Some(&job(ShaderPhase::Compiling)), 46.0);
    assert_eq!((compiling.fills, compiling.current), ([100.0, 46.0, 0.0], 1));
    let handing = stages(&compile, Some(&job(ShaderPhase::Handing)), 20.0);
    assert_eq!((handing.fills, handing.current), ([100.0, 100.0, 20.0], 2));
    assert_eq!(handing.labels[2], t("shaders.queue.saving"));
    let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..item("genshin") };
    let starting = stages(&scan, None, 0.0);
    assert_eq!((starting.fills, starting.current), ([0.0, 0.0, 0.0], 0));
    assert_eq!(starting.labels[0], t("shaders.queue.scanning"));
}
