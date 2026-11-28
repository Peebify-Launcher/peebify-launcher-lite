// ------------ How A Leg Ends ------------
// A leg is one warm run, and only items its states file marks created count, once each, as far as the driver saved.
// A complete leg that created nothing on a fresh target fails, and memory give-ups never fail a compile.

use std::collections::HashSet;

use peebify_helpers::shaders::pack::Key;
use peebify_helpers::shaders::warm_states::{Reason, State};

use super::super::outcome::{Code, Failure, Outcome};
use super::super::status::{record_leg, Counts, FailedKeys, GameState};
use super::super::warm::{Ended, Tally, WarmEnd};
use super::{add_created, CRASHED};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LegEnd {
    Done,
    Stopped,
    Crashed,
    Failed,
    Refused,
    Killed,
}

impl LegEnd {
    // Returns how the compile ends after this leg, with the failure for a crashed or refused one.
    pub(super) fn outcome(self, end: &WarmEnd, compiled: &Counts) -> Outcome {
        match self {
            LegEnd::Done => Outcome::Done,
            LegEnd::Stopped => Outcome::Stopped,
            LegEnd::Crashed | LegEnd::Failed => {
                Outcome::Failed(end.error.clone().unwrap_or_else(|| Failure::new(Code::CompilerCrashed, CRASHED)))
            }
            LegEnd::Refused => Outcome::failed(failure_code(compiled), failure_reason(compiled, &end.top)),
            LegEnd::Killed => Outcome::Stopped,
        }
    }
}

// Tells how a leg ended, as refused when a complete leg on a fresh target created nothing.
pub(super) fn leg_end(created_before: usize, leg: &Counts, ended: Ended) -> LegEnd {
    match ended {
        Ended::Crashed | Ended::Removed | Ended::Hang | Ended::Memory => LegEnd::Crashed,
        Ended::Failed => LegEnd::Failed,
        Ended::Killed => LegEnd::Killed,
        Ended::Stopped => LegEnd::Stopped,
        Ended::Complete if leg.created == 0 && leg.failed() > 0 && created_before == 0 => LegEnd::Refused,
        Ended::Complete => LegEnd::Done,
    }
}

// Returns the failure code for a compile whose items all failed, from what most failed of.
pub(super) fn failure_code(counts: &Counts) -> Code {
    match counts.refused.max(counts.unbuilt) {
        0 => Code::Other,
        most if most < counts.hung.max(counts.crashed) => Code::Other,
        most if most == counts.refused => Code::DriverRejectedAll,
        _ => Code::CantBuildAll,
    }
}

// Returns the reason shown for a compile whose items all failed, naming what most of them failed of.
pub(super) fn failure_reason(counts: &Counts, top: &[Tally]) -> String {
    let n = counts.failed();
    if counts.refused == n && top.first().is_some_and(|t| t.reason == Reason::RootSignature) {
        format!("the driver refused the root signature of all {n} pipelines")
    } else if counts.refused == n {
        format!("the driver refused all {n} pipelines")
    } else if counts.unbuilt == n {
        format!("Peebify can't build any of the {n} pipelines yet")
    } else {
        let most = [
            (counts.refused, "were refused by the driver"),
            (counts.unbuilt, "can't be built by Peebify yet"),
            (counts.hung, "hung the graphics driver"),
            (counts.crashed, "crashed the graphics driver"),
        ]
        .into_iter()
        .max_by_key(|(count, _)| *count)
        .map_or("", |(_, why)| why);
        format!("all {n} pipelines failed, most {most}")
    }
}

#[derive(Default)]
pub(super) struct Sorted {
    pub(super) created: Vec<Key>,
    pub(super) refused: Vec<Key>,
    pub(super) unbuilt: Vec<Key>,
    pub(super) unsupported: Vec<Key>,
    pub(super) counts: Counts,
}

// Sorts a leg's items by what became of them, treating a complete saved run without states as all created.
pub(super) fn sort_leg(written: &[Key], end: &WarmEnd) -> Sorted {
    let filled;
    let saved = end.durable >= written.len();
    let states: &[u8] = match &end.states {
        Some(states) if states.len() == written.len() => states,
        _ if end.ended == Ended::Complete && end.reported.created == written.len() && saved => {
            filled = vec![State::Created as u8; written.len()];
            &filled
        }
        _ => &[],
    };
    let mut sorted = Sorted::default();
    for (key, byte) in written.iter().zip(states) {
        match State::from_byte(*byte) {
            Some(State::Created) => sorted.created.push(*key),
            Some(State::Refused) => sorted.refused.push(*key),
            Some(State::Unbuildable) => sorted.unbuilt.push(*key),
            Some(State::Unsupported) => sorted.unsupported.push(*key),
            Some(State::Hung) => sorted.counts.hung += 1,
            _ => {}
        }
    }
    sorted.counts.created = sorted.created.len();
    sorted.counts.refused = sorted.refused.len();
    sorted.counts.unbuilt = sorted.unbuilt.len() + sorted.unsupported.len();
    sorted.counts.items = sorted.counts.created + sorted.counts.failed();
    sorted
}

// Records what a leg created, refused or couldn't build in the state and tells how the leg ended.
pub(super) fn settle_leg(
    state: &mut GameState,
    warmed: &mut HashSet<Key>,
    failed: &mut FailedKeys,
    written: &[Key],
    end: &WarmEnd,
    mark: String,
    blamed: usize,
    grown: impl FnOnce() -> u64,
) -> LegEnd {
    let sorted = sort_leg(written, end);
    let counts = Counts { items: sorted.counts.items + blamed, crashed: blamed, ..sorted.counts };
    let created_before = state.created.unwrap_or(0);
    let leg = leg_end(created_before, &counts, end.ended);
    failed.refused.extend(sorted.refused);
    failed.unbuilt.extend(sorted.unbuilt);
    failed.unsupported.extend(sorted.unsupported);
    if leg == LegEnd::Refused {
        warmed.clear();
        state.failed_at = Some(mark);
        state.cache_partial = 0;
        state.secs_partial = 0.0;
        let mut compiled = std::mem::take(&mut state.counts_partial);
        compiled.add(&counts);
        state.last = Some(compiled);
        return leg;
    }
    add_created(state, warmed, sorted.created);
    if writes_mark(leg, state) {
        state.failed_at = None;
    }
    let broken = matches!(end.ended, Ended::Crashed | Ended::Failed);
    let grown = if counts.items > 0 { grown() } else { 0 };
    record_leg(state, &counts, end.seconds, grown, leg == LegEnd::Done, broken);
    leg
}

// Counts the pipelines given up for memory with the skipped ones of the compile.
pub(super) fn count_starved(state: &mut GameState, leg: LegEnd, starved: usize) {
    let counts = match leg {
        LegEnd::Done | LegEnd::Refused => state.last.get_or_insert_default(),
        _ => &mut state.counts_partial,
    };
    (counts.items, counts.crashed) = (counts.items + starved, counts.crashed + starved);
}

// Tells whether this leg's result decides the game's refusal mark.
pub(super) fn writes_mark(leg: LegEnd, state: &GameState) -> bool {
    leg == LegEnd::Refused || state.created.is_some_and(|created| created > 0)
}
