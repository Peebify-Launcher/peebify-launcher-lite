// ------------ Start Morph Tests ------------
// The slack, the slot's height and the card's clip over the grow, and what each card says about its job.

use crate::views::lib::ipc_shaders::ShaderPhase;
use super::*;
use super::shader_card::shader_look;

fn job(kind: &str, phase: &str) -> QueueJob {
    QueueJob { id: "j1".into(), game_id: "wuwa".into(), kind: kind.into(), phase: phase.into(), ..QueueJob::default() }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

#[test]
fn the_slack_opens_only_over_the_last_fifth() {
    assert_eq!(slack(0.0), 0.0);
    assert_eq!(slack(0.8), 0.0);
    assert!(near(slack(0.9), 24.0));
    assert!(near(slack(1.0), 48.0));
    assert_eq!(slack(1.1), 48.0);
}

#[test]
fn the_slot_is_the_buttons_height_at_rest_and_the_cards_once_grown() {
    assert_eq!(slot_height(120.0, 0.0), 46.0);
    assert_eq!(slot_height(120.0, 1.0), 120.0);
    assert!(near(slot_height(120.0, 0.5), 83.0));
    assert_eq!(slot_height(120.0, 1.05), 120.0);
    assert_eq!(slot_height(DEFAULT_CARD_H, 0.0), BUTTON_H);
}

#[test]
fn the_clip_starts_as_the_button_and_ends_past_the_card() {
    let start = card_clip(414.0, 120.0, 0.0);
    assert_eq!(start, Rect { x: 0.0, y: 74.0, w: 200.0, h: 46.0 });
    let end = card_clip(414.0, 120.0, 1.0);
    assert!(near(end.x, -48.0) && near(end.y, -48.0) && near(end.w, 510.0) && near(end.h, 216.0), "{end:?}");
    let half = card_clip(414.0, 120.0, 0.5);
    assert_eq!((half.x, half.y, half.w, half.h), (0.0, 37.0, 307.0, 83.0));
    assert_eq!(morphed(414.0, 120.0, 0.0), Clip::Morph { from: (start, 12.0), to: (start, 12.0) });
}

#[test]
fn a_downloading_job_shows_speed_time_left_and_pause() {
    let mut downloading = job("install", "downloading");
    (downloading.speed, downloading.network_speed, downloading.eta_secs) = (5e6, 5e6, 90.0);
    let look = job_look(&downloading, None);
    assert_eq!(look.first, Some(FirstButton::Pause(t("common.pause"))));
    assert!(look.cancel && !look.muted && look.percent.is_some());
    let stats = look.stats.unwrap_or_default();
    assert!(stats.contains(" · ") && stats.ends_with("left"), "{stats}");
}

#[test]
fn a_queued_job_is_muted_has_no_percent_and_offers_start_now() {
    let look = job_look(&job("update", "queued"), None);
    assert_eq!(look.first, Some(FirstButton::StartNow(t("home.startBar.startNow"))));
    assert!(look.muted && look.percent.is_none() && look.stats.is_none());
    let holder = Holder { name: "Zenless Zone Zero".into(), pauses: true };
    let look = job_look(&job("update", "queued"), Some(&holder));
    assert_eq!(look.first, Some(FirstButton::StartNow("Start now, pauses Zenless Zone Zero".into())));
    let moving = Holder { pauses: false, ..holder.clone() };
    let look = job_look(&job("update", "queued"), Some(&moving));
    assert_eq!(look.first, Some(FirstButton::StartNow(t("home.startBar.moveToFront"))));
    let mut parked = job("update", "downloading");
    parked.parked = true;
    assert_eq!(job_look(&parked, Some(&holder)).label, "Waiting for Zenless Zone Zero");
}

#[test]
fn a_job_that_is_not_downloading_counts_its_bytes() {
    let mut paused = job("update", "downloading");
    (paused.paused, paused.downloaded, paused.total) = (true, 1e9, 4e9);
    let look = job_look(&paused, None);
    assert_eq!(look.first, Some(FirstButton::Resume(t("common.resume"))));
    assert_eq!(look.stats, Some(format!("{} / {}", fmt_bytes(1e9), fmt_bytes(4e9))));
    let moving = job("move", "moving");
    assert!(!job_look(&moving, None).cancel && job_look(&moving, None).first.is_none());
}

#[test]
fn the_holder_is_another_games_running_job() {
    let mut other = job("install", "downloading");
    other.game_id = "zzz".into();
    let jobs = vec![job("install", "queued"), other];
    let holder = holder_of(&jobs, GameId::Wuwa);
    assert_eq!(holder, Some(Holder { name: game(GameId::Zzz).name.to_string(), pauses: true }));
    assert_eq!(holder_of(&jobs[..1], GameId::Wuwa), None);
}

#[test]
fn the_shader_card_says_which_step_it_is_on() {
    let shader = |phase, done, total| ShaderJob { phase, done, total, eta: 30.0, ..ShaderJob::default() };
    let compiling = shader_look(&shader(ShaderPhase::Compiling, 25.0, 100.0));
    assert_eq!(compiling.percent.as_deref(), Some("25%"));
    assert_eq!(compiling.stage, t("home.startBar.shaders.compiling"));
    assert!(compiling.stats.is_some_and(|stats| stats.starts_with("25 / 100 · ")));
    let checking = shader_look(&shader(ShaderPhase::Scanning, 0.0, 0.0));
    assert_eq!((checking.percent, checking.stats), (None, None));
    assert_eq!(checking.stage, t("home.startBar.shaders.checking"));
    let handing = shader_look(&shader(ShaderPhase::Handing, 50.0, 100.0));
    assert!(handing.stage.ends_with("· 50%"), "{}", handing.stage);
    assert_eq!(shader_look(&shader(ShaderPhase::Finishing, 1.0, 1.0)).stage, t("home.startBar.shaders.finishing"));
}
