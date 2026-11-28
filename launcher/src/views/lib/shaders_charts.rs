// ------------ Shader Chart Numbers ------------
// The numbers behind the Shaders charts: library buckets and counts, each game's share of the driver's cache
// (Windows' shader cache kept apart) and each game's recent speed.

use std::collections::{HashMap, HashSet};

use super::ipc::vocab;
use super::ipc_shaders::{
    ShaderCoverage, ShaderGameStatus, ShaderJob, ShaderPhase, ShaderQueueState, ShaderReason, ShaderWhy,
};
use super::shaders::is_ready;

// ------------ Library ------------
// Each game in one group, most specific reason first, and how many games each group holds.

vocab!(LibraryBucket {
    #[default]
    Current = "current",
    Pending = "pending",
    Attention = "attention",
    Off = "off",
});

pub const LIBRARY_BUCKETS: &[LibraryBucket] = LibraryBucket::ALL;

// Sorts a game into one library group, most specific reason first, and Off while shaders are off.
pub fn library_bucket(game: &ShaderGameStatus, master: bool) -> LibraryBucket {
    if !master {
        return LibraryBucket::Off;
    }
    if game.reason == Some(ShaderReason::NeedsRecording) {
        return LibraryBucket::Attention;
    }
    if !game.supported || !game.enabled {
        return LibraryBucket::Off;
    }
    if game.why == Some(ShaderWhy::LastFailed) {
        return LibraryBucket::Attention;
    }
    if is_ready(game, master) {
        return LibraryBucket::Pending;
    }
    let noted = matches!(
        game.why,
        Some(
            ShaderWhy::TooBig
                | ShaderWhy::CacheFull
                | ShaderWhy::GameCacheFull
                | ShaderWhy::Partly
                | ShaderWhy::Unreached
                | ShaderWhy::NotReached
        )
    );
    if game.coverage == ShaderCoverage::Partial || noted {
        LibraryBucket::Attention
    } else if game.items > 0.0 {
        LibraryBucket::Current
    } else {
        LibraryBucket::Off
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LibraryCounts {
    pub current: usize,
    pub pending: usize,
    pub attention: usize,
    pub off: usize,
}

impl LibraryCounts {
    // Returns how many games the given library group holds.
    pub fn of(&self, bucket: LibraryBucket) -> usize {
        match bucket {
            LibraryBucket::Current => self.current,
            LibraryBucket::Pending => self.pending,
            LibraryBucket::Attention => self.attention,
            LibraryBucket::Off => self.off,
        }
    }
}

// Counts the games in each library group, empty groups included.
pub fn library_counts(games: &[ShaderGameStatus], master: bool) -> LibraryCounts {
    let mut counts = LibraryCounts::default();
    for game in games {
        match library_bucket(game, master) {
            LibraryBucket::Current => counts.current += 1,
            LibraryBucket::Pending => counts.pending += 1,
            LibraryBucket::Attention => counts.attention += 1,
            LibraryBucket::Off => counts.off += 1,
        }
    }
    counts
}

// ------------ Cache Share ------------
// The driver's cache split by game, largest first, with what no game claims as one other slice.

#[derive(Clone, Debug, PartialEq)]
pub struct CacheSlice {
    pub game_id: Option<String>,
    pub bytes: f64,
}

// Returns a game's bytes in the driver's cache, leaving out Windows' shader cache.
pub fn driver_bytes(game: &ShaderGameStatus) -> f64 {
    match game.cache_on_disk {
        None => game.cache_bytes.unwrap_or(0.0),
        Some(on_disk) => (on_disk - game.windows_cache_bytes.unwrap_or(0.0)).max(0.0),
    }
}

// Splits the driver's cache by game, largest first, with any unclaimed bytes as one other slice.
pub fn cache_slices(games: &[ShaderGameStatus], used_bytes: f64) -> Vec<CacheSlice> {
    let mut slices: Vec<CacheSlice> = games
        .iter()
        .map(|g| CacheSlice { game_id: Some(g.game_id.clone()), bytes: driver_bytes(g) })
        .filter(|slice| slice.bytes > 0.0)
        .collect();
    slices.sort_by(|a, b| b.bytes.total_cmp(&a.bytes));
    let other = used_bytes - slices.iter().map(|slice| slice.bytes).sum::<f64>();
    if other > 0.0 {
        slices.push(CacheSlice { game_id: None, bytes: other });
    }
    slices
}

// ------------ Speed ------------
// A compile's speed sampled at most every two seconds, the last thirty kept, and forgotten once its game leaves the
// queue. Both return whether the history changed.

pub const RATE_SAMPLES: usize = 30;
pub const RATE_SAMPLE_MS: f64 = 2000.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RateHistory {
    pub at: f64,
    pub values: Vec<f64>,
}

// Records the running compile's speed at most every two seconds and tells whether the history changed.
pub fn next_rates(rates: &mut HashMap<String, RateHistory>, job: &ShaderJob, now_ms: f64) -> bool {
    let prev = rates.get(&job.game_id);
    let early = prev.is_some_and(|prev| now_ms - prev.at < RATE_SAMPLE_MS);
    if job.phase != ShaderPhase::Compiling || job.rate <= 0.0 || early {
        return false;
    }
    let mut values = prev.map(|prev| prev.values.clone()).unwrap_or_default();
    values.push(job.rate);
    let cut = values.len().saturating_sub(RATE_SAMPLES);
    values.drain(..cut);
    rates.insert(job.game_id.clone(), RateHistory { at: now_ms, values });
    true
}

// Forgets the speed of games no longer in the queue and tells whether any was dropped.
pub fn listed_rates(rates: &mut HashMap<String, RateHistory>, queue: &ShaderQueueState) -> bool {
    let listed: HashSet<&str> = queue.items.iter().map(|item| item.game_id.as_str()).collect();
    let before = rates.len();
    rates.retain(|id, _| listed.contains(id.as_str()));
    rates.len() != before
}

// ------------ Tests ------------
// The chart numbers from the web's shaders tests.

#[cfg(test)]
mod tests {
    use super::super::ipc_shaders::{ShaderQueueItem, ShaderStatusCode, ShaderWaitingFor};
    use super::super::shaders::tests::{game, item, job, queue};
    use super::*;

    #[test]
    fn sorts_each_game_into_one_library_group_most_specific_reason_first() {
        let bucket = |g: ShaderGameStatus| library_bucket(&g, true);
        assert_eq!(bucket(game()), LibraryBucket::Current);
        assert_eq!(bucket(ShaderGameStatus { ready: true, pending: 4.0, ..game() }), LibraryBucket::Pending);
        assert_eq!(bucket(ShaderGameStatus { ready: true, items: 0.0, ..game() }), LibraryBucket::Pending);
        assert_eq!(bucket(ShaderGameStatus { coverage: ShaderCoverage::Partial, ..game() }), LibraryBucket::Attention);
        let needs = ShaderGameStatus { supported: false, reason: Some(ShaderReason::NeedsRecording), ..game() };
        assert_eq!(bucket(needs), LibraryBucket::Attention);
        assert_eq!(bucket(ShaderGameStatus { enabled: false, ..game() }), LibraryBucket::Off);
        assert_eq!(
            library_bucket(&ShaderGameStatus { ready: true, pending: 4.0, ..game() }, false),
            LibraryBucket::Off
        );
        assert_eq!(bucket(ShaderGameStatus { items: 0.0, ..game() }), LibraryBucket::Off);
        let vulkan = ShaderGameStatus {
            supported: false,
            reason: Some(ShaderReason::NotDirectX),
            api: "vulkan".into(),
            ..game()
        };
        assert_eq!(bucket(vulkan), LibraryBucket::Off);
        let driver = ShaderGameStatus {
            ready: true,
            status: ShaderStatusCode::Stale,
            why: Some(ShaderWhy::Driver),
            pending: 80.0,
            ..game()
        };
        assert_eq!(bucket(driver), LibraryBucket::Pending);
        assert_eq!(bucket(ShaderGameStatus { why: Some(ShaderWhy::TooBig), ..game() }), LibraryBucket::Attention);
        assert_eq!(bucket(ShaderGameStatus { why: Some(ShaderWhy::Partly), ..game() }), LibraryBucket::Attention);
        let failed = ShaderGameStatus { status: ShaderStatusCode::Ready, why: Some(ShaderWhy::LastFailed), ..game() };
        assert_eq!(bucket(failed), LibraryBucket::Attention);
        let below = ShaderGameStatus { why: Some(ShaderWhy::NewBelow), pending: 3.0, ..game() };
        assert_eq!(bucket(below), LibraryBucket::Current);
        assert_eq!(
            LIBRARY_BUCKETS.iter().map(|b| b.as_str()).collect::<Vec<_>>(),
            ["current", "pending", "attention", "off"]
        );
    }

    #[test]
    fn counts_every_group_including_empty_ones() {
        let games = [
            game(),
            ShaderGameStatus { ready: true, pending: 2.0, ..game() },
            ShaderGameStatus { ready: true, pending: 3.0, ..game() },
        ];
        let counts = library_counts(&games, true);
        assert_eq!(counts, LibraryCounts { current: 1, pending: 2, attention: 0, off: 0 });
        assert_eq!(counts.of(LibraryBucket::Pending), 2);
    }

    #[test]
    fn splits_the_cache_by_game_largest_first_with_the_rest_as_one_other_slice() {
        let at = |id: &str, bytes: f64| CacheSlice { game_id: Some(id.into()), bytes };
        let rest = |bytes: f64| CacheSlice { game_id: None, bytes };
        let games = [
            ShaderGameStatus { game_id: "a".into(), cache_bytes: Some(10.0), ..game() },
            ShaderGameStatus { game_id: "b".into(), cache_bytes: Some(30.0), ..game() },
            ShaderGameStatus { game_id: "c".into(), ..game() },
        ];
        assert_eq!(cache_slices(&games, 50.0), [at("b", 30.0), at("a", 10.0), rest(10.0)]);
        assert_eq!(cache_slices(&games, 40.0).len(), 2);
        let measured = [
            ShaderGameStatus { game_id: "a".into(), cache_bytes: Some(10.0), cache_on_disk: Some(25.0), ..game() },
            ShaderGameStatus { game_id: "b".into(), cache_bytes: Some(30.0), cache_on_disk: Some(0.0), ..game() },
        ];
        assert_eq!(cache_slices(&measured, 25.0), [at("a", 25.0)]);
        let windows = [
            ShaderGameStatus {
                game_id: "a".into(),
                cache_on_disk: Some(70.0),
                windows_cache_bytes: Some(60.0),
                ..game()
            },
            ShaderGameStatus { game_id: "b".into(), cache_on_disk: Some(20.0), ..game() },
        ];
        assert_eq!(cache_slices(&windows, 40.0), [at("b", 20.0), at("a", 10.0), rest(10.0)]);
        assert_eq!(driver_bytes(&ShaderGameStatus { cache_bytes: Some(9.0), cache_on_disk: None, ..game() }), 9.0);
        let held = ShaderGameStatus { cache_on_disk: Some(5.0), windows_cache_bytes: Some(8.0), ..game() };
        assert_eq!(driver_bytes(&held), 0.0);
    }

    #[test]
    fn samples_the_compile_speed_at_most_every_couple_of_seconds_and_keeps_the_last_few() {
        let mut rates = HashMap::new();
        assert!(next_rates(&mut rates, &ShaderJob { rate: 10.0, ..job() }, 0.0));
        assert_eq!(rates["bd2"].values, [10.0]);
        let before = rates.clone();
        assert!(!next_rates(&mut rates, &ShaderJob { rate: 20.0, ..job() }, RATE_SAMPLE_MS - 1.0));
        assert_eq!(rates, before);
        for i in 1..=RATE_SAMPLES + 5 {
            next_rates(&mut rates, &ShaderJob { rate: i as f64, ..job() }, i as f64 * RATE_SAMPLE_MS);
        }
        assert_eq!(rates["bd2"].values.len(), RATE_SAMPLES);
        assert_eq!(rates["bd2"].values[RATE_SAMPLES - 1], (RATE_SAMPLES + 5) as f64);
    }

    #[test]
    fn keeps_the_speed_while_the_game_is_still_queued_and_forgets_it_once_the_game_leaves_the_queue() {
        let mut rates = HashMap::new();
        next_rates(&mut rates, &ShaderJob { rate: 10.0, ..job() }, 0.0);
        let before = rates.clone();
        assert!(!next_rates(&mut rates, &ShaderJob { phase: ShaderPhase::Scanning, ..job() }, 5000.0));
        assert!(!next_rates(&mut rates, &ShaderJob { phase: ShaderPhase::Stopped, ..job() }, 5000.0));
        assert_eq!(rates, before);
        let mut empty = HashMap::new();
        assert!(!next_rates(&mut empty, &ShaderJob { rate: 0.0, ..job() }, 0.0));
        assert!(empty.is_empty());
        let listed = queue(vec![ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Paused), ..item("bd2") }]);
        assert!(!listed_rates(&mut rates, &listed));
        assert_eq!(rates, before);
        assert!(listed_rates(&mut rates, &queue(vec![item("hsr")])));
        assert!(rates.is_empty());
    }
}
