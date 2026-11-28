// ------------ Shader Option Panels ------------
// The two Options rows that change a setting outside Peebify as administrator: NVIDIA's cache size and Windows' disk
// cleanup of compiled shaders. Each asks the backend, reads the overview again and says briefly how it went.

use std::time::Duration;

use peebify_ui::event::Event;

use super::shader_actions::refresh;
use crate::views::app::Cx;
use crate::views::lib::i18n::t;
use crate::views::lib::ipc_shaders::{set_shader_cache_limit, set_shader_cleanup};
use crate::views::lib::shaders_cache::{cache_limit_matches, cache_size_request};
use crate::views::store::Changed;

const SAID_FOR: Duration = Duration::from_secs(6);

// ------------ What Each Row Last Said ------------
// Each row's last message, kept beside the views because the backend answers after the turn that asked.
// Opening the Options starts a new generation so old answers are dropped, and a finished message clears itself.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Cache,
    Cleanup,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Note {
    pub message: String,
    pub busy: bool,
    pub asked: Option<String>,
    generation: u64,
    timer: Option<u32>,
}

#[derive(Default)]
pub struct Notes {
    cache: Note,
    cleanup: Note,
}

// Gives the note kept for the cache row or the cleanup row.
fn note_of(notes: &mut Notes, which: Which) -> &mut Note {
    match which {
        Which::Cache => &mut notes.cache,
        Which::Cleanup => &mut notes.cleanup,
    }
}

// Starts a new generation for both rows, clearing their messages so late answers are ignored.
pub fn begin(cx: &mut Cx) {
    for which in [Which::Cache, Which::Cleanup] {
        let note = note_of(cx.ui.slot::<Notes>(), which);
        *note = Note { generation: note.generation + 1, ..Note::default() };
    }
}

// Returns a copy of what the given row last said.
pub fn heard(cx: &mut Cx, which: Which) -> Note {
    note_of(cx.ui.slot::<Notes>(), which).clone()
}

// Gives the row's current generation.
fn generation(cx: &mut Cx, which: Which) -> u64 {
    note_of(cx.ui.slot::<Notes>(), which).generation
}

// Sets the row's message when the generation still matches, timing out a finished one.
fn say(cx: &mut Cx, which: Which, generation: u64, message: String, asked: Option<String>) {
    if self::generation(cx, which) != generation {
        return;
    }
    let busy = asked.is_some();
    let timer = (!busy && !message.is_empty()).then(|| cx.timer(SAID_FOR));
    let note = note_of(cx.ui.slot::<Notes>(), which);
    (note.message, note.busy, note.asked, note.timer) = (message, busy, asked, timer);
    cx.stores.changed.insert(Changed::SHADERS);
}

// Clears a finished message whose timer fired, telling whether any was cleared.
pub fn expire(cx: &mut Cx, event: &Event) -> bool {
    let Event::Timer(id) = event else {
        return false;
    };
    let notes = cx.ui.slot::<Notes>();
    let mut cleared = false;
    for note in [&mut notes.cache, &mut notes.cleanup] {
        if note.timer == Some(*id) && !note.busy {
            (note.message, note.timer) = (String::new(), None);
            cleared = true;
        }
    }
    if cleared {
        cx.stores.changed.insert(Changed::SHADERS);
    }
    cleared
}

// ------------ Cache Size ------------
// The size picked goes to the driver through the elevated GPU tool, then the limit is read back to tell whether it
// took. Picking what the driver already has asks nothing.

// Sends the picked cache size to the driver and reads it back to tell whether it took.
pub fn apply_cache_size(cx: &mut Cx, value: &str) {
    let Some((mode, gigabytes)) = cache_size_request(value) else {
        return;
    };
    let size = gigabytes.unwrap_or(0.0);
    let limit = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.cache.limit.clone());
    if cache_limit_matches(limit.as_ref(), mode, size) {
        return;
    }
    let generation = generation(cx, Which::Cache);
    say(cx, Which::Cache, generation, t("shaders.cache.waiting"), Some(value.to_string()));
    set_shader_cache_limit(cx, mode, gigabytes, move |cx, _, started| {
        if let Err(error) = started {
            return say(cx, Which::Cache, generation, error, None);
        }
        refresh(cx, true, move |cx, next| {
            let took = next.is_some_and(|next| cache_limit_matches(next.cache.limit.as_ref(), mode, size));
            let key = if took { "shaders.cache.saved" } else { "shaders.cache.notSaved" };
            say(cx, Which::Cache, generation, t(key), None);
        });
    });
}

// ------------ Windows Cleanup ------------
// On keeps compiled shaders out of Storage Sense's reach, off lets it clear them again.

// Asks the backend to keep compiled shaders from disk cleanup or allow it, then says it saved.
pub fn apply_cleanup(cx: &mut Cx, keep: bool) {
    let generation = generation(cx, Which::Cleanup);
    say(cx, Which::Cleanup, generation, t("shaders.cache.waiting"), Some(keep.to_string()));
    set_shader_cleanup(cx, keep, move |cx, _, done| match done {
        Ok(_) => refresh(cx, true, move |cx, _| say(cx, Which::Cleanup, generation, t("shaders.cleanup.saved"), None)),
        Err(error) => say(cx, Which::Cleanup, generation, error, None),
    });
}
