// ------------ Shader Actions ------------
// Everything the Shaders page asks the backend to do, with confirm dialogs for recording, clearing and deleting.
// Settings and clearing refresh the overview after, queue changes wait for the queue event, a reorder shows at once.

use std::rc::Rc;

use serde_json::json;

use crate::views::app::Cx;
use crate::views::lib::hooks::now_ms;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::ipc::set_config_value;
use crate::views::lib::ipc_shaders::{
    add_ready_shaders, add_to_shader_queue, clear_shader_queue, clear_shaders, compile_shaders,
    delete_shader_recording, get_shader_overview, order_shader_queue, pause_shader_queue, remove_from_shader_queue,
    start_shader_queue, ShaderOverview,
};
use crate::views::lib::shaders::shader_game_name;
use crate::views::lib::shaders_cache::record_consent_key;
use crate::views::lib::shaders_queue::ordered_queue;
use crate::views::store::modal_store::{open_confirm, Confirm};
use crate::views::store::Changed;

// ------------ The Overview Read ------------
// Each read is numbered; only the newest one may set the overview or say the page failed to load, and either change
// marks the shaders bit so the views redraw.

#[derive(Default)]
pub struct Fetch {
    latest: u64,
    pub failed: bool,
}

// Reads the shader overview and stores it only when this is still the newest read, then calls back.
pub fn refresh(cx: &mut Cx, fresh: bool, then: impl FnOnce(&mut Cx, Option<&ShaderOverview>) + 'static) {
    let fetch = cx.ui.slot::<Fetch>();
    fetch.latest += 1;
    let request = fetch.latest;
    let requested_at = now_ms();
    get_shader_overview(cx, fresh, move |cx, _, next| {
        let fetch = cx.ui.slot::<Fetch>();
        if fetch.latest == request {
            let failed = next.is_none();
            if fetch.failed != failed {
                fetch.failed = failed;
                cx.stores.changed.insert(Changed::SHADERS);
            }
            if let Some(overview) = next.clone() {
                if cx.stores.shaders.set_overview(overview, requested_at) {
                    cx.stores.changed.insert(Changed::SHADERS);
                }
            }
        }
        then(cx, next.as_ref());
    });
}

// Reads the shader overview again without forcing a fresh scan.
fn then_refresh(cx: &mut Cx) {
    refresh(cx, false, |_, _| {});
}

// ------------ Compiling ------------

// Asks the backend to compile one game's shaders right away.
pub fn compile_now(cx: &mut Cx, game_id: &str) {
    compile_shaders(cx, vec![game_id.to_string()], |_, _, _| {});
}

// Adds one game to the shader compile queue.
pub fn add_to_queue(cx: &mut Cx, game_id: &str) {
    add_to_shader_queue(cx, vec![game_id.to_string()], |_, _, _| {});
}

// Adds every game whose shaders are ready to compile to the queue.
pub fn add_ready(cx: &mut Cx) {
    add_ready_shaders(cx, |_, _, _| {});
}

// ------------ A Game's Own Settings ------------

// Saves one of a game's own shader settings and reads the overview again.
fn set_game(cx: &mut Cx, game_id: &str, key: &str, value: serde_json::Value) {
    set_config_value(cx, &format!("games.{game_id}.{key}"), value, |cx, _, _| then_refresh(cx));
}

// Turns shader pre-compilation on or off for a game.
pub fn set_enabled(cx: &mut Cx, game_id: &str, on: bool) {
    set_game(cx, game_id, "shaderPrecompile", json!(on));
}

// Gives the game name argument the confirm dialogs use.
fn game_var(game_id: &str) -> [(&'static str, Arg); 1] {
    [("game", Arg::Text(shader_game_name(game_id)))]
}

// Turns recording off at once, or asks the user to confirm before turning it on.
pub fn set_record(cx: &mut Cx, game_id: &str, on: bool) {
    let id = game_id.to_string();
    if !on {
        return set_game(cx, &id, "shaderRecord", json!(false));
    }
    let vendor = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.as_ref()).map(|gpu| gpu.vendor);
    let message = record_consent_key(&cx.stores.settings.values, vendor);
    let confirm = Confirm {
        title: tv("shaders.record.confirmTitle", &game_var(game_id)),
        message: tv(message, &game_var(game_id)),
        confirm_label: Some(t("shaders.record.confirm")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| set_game(cx, &id, "shaderRecord", json!(true))),
    };
    open_confirm(cx.stores, confirm);
}

// Asks the user to confirm, then clears a game's compiled shaders and reads the overview again.
pub fn clear(cx: &mut Cx, game_id: &str) {
    let id = game_id.to_string();
    let confirm = Confirm {
        title: tv("shaders.row.clearConfirmTitle", &game_var(game_id)),
        message: tv("shaders.row.clearConfirmMessage", &game_var(game_id)),
        confirm_label: Some(t("shaders.row.clear")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| clear_shaders(cx, &id, |cx, _, _| then_refresh(cx))),
    };
    open_confirm(cx.stores, confirm);
}

// Asks the user to confirm, then deletes a game's shader recording and reads the overview again.
pub fn delete_recording(cx: &mut Cx, game_id: &str) {
    let id = game_id.to_string();
    let confirm = Confirm {
        title: tv("shaders.record.deleteConfirmTitle", &game_var(game_id)),
        message: tv("shaders.record.deleteConfirmMessage", &game_var(game_id)),
        confirm_label: Some(t("shaders.record.delete")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| delete_shader_recording(cx, &id, |cx, _, _| then_refresh(cx))),
    };
    open_confirm(cx.stores, confirm);
}

// ------------ The Queue ------------

// Asks the backend to start the compile queue.
pub fn start_queue(cx: &mut Cx) {
    start_shader_queue(cx, |_, _, _| {});
}

// Pauses or resumes the compile queue.
pub fn pause_queue(cx: &mut Cx, paused: bool) {
    pause_shader_queue(cx, paused, |_, _, _| {});
}

// Empties the whole compile queue.
pub fn clear_queue(cx: &mut Cx) {
    clear_shader_queue(cx, None, |_, _, _| {});
}

// Takes one game out of the compile queue.
pub fn remove_from_queue(cx: &mut Cx, game_id: &str) {
    remove_from_shader_queue(cx, game_id, |_, _, _| {});
}

// Shows the queue in its new order right away and sends the order to the backend.
pub fn order_queue(cx: &mut Cx, game_ids: Vec<String>) {
    let ordered = ordered_queue(&cx.stores.shaders.queue, &game_ids);
    if cx.stores.shaders.set_queue(ordered) {
        cx.stores.changed.insert(Changed::SHADERS);
    }
    order_shader_queue(cx, game_ids, |_, _, _| {});
}
