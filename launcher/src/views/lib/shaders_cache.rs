// ------------ Shader Cache ------------
// The driver's shader cache and its limit as the Shaders page words, sets and warns about them, the recording limits,
// and the sharing status line with the settings it follows.

use std::collections::HashMap;

use super::format::fmt_bytes;
use super::i18n::{t, tv, Arg};
use super::ipc::vocab;
use super::ipc_shaders::{
    CloudState, CloudStatus, ShaderCache, ShaderCacheLimit, ShaderCacheMode, ShaderGameStatus, ShaderQueueItem,
    ShaderQueueState, ShaderVendor,
};
use super::shaders::{fmt_count, fmt_secs, ShaderTone, Vars};
use super::shaders_queue::compiles;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const MIB: f64 = 1024.0 * 1024.0;
const BIG_COMPILE_BYTES: f64 = 16.0 * GIB;
const FIXED_FULL_SHARE: f64 = 0.9;
const GAME_FOOTPRINT_BYTES: f64 = 16.0 * GIB;
const RAM_SHARE: f64 = 0.9;

#[derive(Clone, Debug, PartialEq)]
pub struct GameBytes {
    pub game_id: String,
    pub bytes: f64,
}

// Keeps a number only when it is set, nonzero and not NaN, and gives nothing otherwise.
fn truthy(n: Option<f64>) -> Option<f64> {
    n.filter(|n| *n != 0.0 && !n.is_nan())
}

// ------------ The Driver's Limit ------------
// Warnings about the cache as it is, whether a limit is already set, and the limit in words.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheWarning {
    Default,
    Full,
    FixedFull,
}

// Tells which cache warning to show, if any: a nearly full cap, the driver default, or a filling limit.
pub fn cache_warning(cache: &ShaderCache) -> Option<CacheWarning> {
    if let Some(cap) = truthy(cache.fixed_cap_bytes) {
        return (cache.cap_used_bytes.unwrap_or(0.0) >= cap * FIXED_FULL_SHARE).then_some(CacheWarning::FixedFull);
    }
    let limit = cache.limit.as_ref().filter(|limit| !limit.off)?;
    let bytes = limit.bytes.filter(|bytes| *bytes > 0.0)?;
    if limit.is_default {
        return Some(CacheWarning::Default);
    }
    (cache.used_bytes / bytes > 0.75).then_some(CacheWarning::Full)
}

// Tells whether the limit already set is the one a mode and size would ask for.
pub fn cache_limit_matches(limit: Option<&ShaderCacheLimit>, mode: ShaderCacheMode, gb: f64) -> bool {
    let Some(limit) = limit else {
        return false;
    };
    match mode {
        ShaderCacheMode::Default => limit.is_default,
        ShaderCacheMode::Unlimited => !limit.is_default && limit.bytes.is_none(),
        ShaderCacheMode::Off => !limit.is_default && limit.off,
        ShaderCacheMode::Size => !limit.is_default && limit.raw == gb * 1024.0,
    }
}

// ------------ The Cache Size Option ------------
// NVIDIA's limit as one dropdown: the driver's default, three sizes and no limit, with any other size already set
// listed in its place. A cache that is off shows as Off, which can't be picked; one that can't be read shows a dash.

pub const CACHE_SIZES_MB: [f64; 3] = [10_240.0, 51_200.0, 102_400.0];

// Gives the cache size dropdown's value for the limit, with a dash when it can't be read.
pub fn cache_size_value(limit: Option<&ShaderCacheLimit>) -> String {
    match limit {
        None => "–".to_string(),
        Some(limit) if limit.is_default => "default".to_string(),
        Some(limit) if limit.off => t("shaders.cache.mode.off"),
        Some(limit) if limit.bytes.is_none() => "unlimited".to_string(),
        Some(limit) => limit.raw.to_string(),
    }
}

// Lists the cache size choices, adding the size already set in its sorted place when it is not a preset.
pub fn cache_size_options(value: &str) -> Vec<(String, String)> {
    let mut sizes = CACHE_SIZES_MB.to_vec();
    if let Some(mb) = value.parse::<f64>().ok().filter(|mb| *mb > 0.0 && !sizes.contains(mb)) {
        sizes.push(mb);
        sizes.sort_by(f64::total_cmp);
    }
    let named = sizes.into_iter().map(|mb| (mb.to_string(), record_limit_text(mb)));
    let first = ("default".to_string(), t("shaders.cache.mode.default"));
    let last = ("unlimited".to_string(), t("shaders.cache.mode.unlimited"));
    std::iter::once(first).chain(named).chain([last]).collect()
}

// Turns a picked cache size value into the mode and gigabytes to ask the backend for.
pub fn cache_size_request(value: &str) -> Option<(ShaderCacheMode, Option<f64>)> {
    match value {
        "default" => Some((ShaderCacheMode::Default, None)),
        "unlimited" => Some((ShaderCacheMode::Unlimited, None)),
        mb => mb.parse::<f64>().ok().filter(|mb| *mb > 0.0).map(|mb| (ShaderCacheMode::Size, Some(mb / 1024.0))),
    }
}

// Returns the cache's limit in bytes, a fixed cap first, and nothing when off or unlimited.
pub fn cache_limit_bytes(cache: &ShaderCache) -> Option<f64> {
    cache.fixed_cap_bytes.or_else(|| cache.limit.as_ref().filter(|limit| !limit.off).and_then(|limit| limit.bytes))
}

// Words the driver's cache limit, with empty text when the limit is unknown.
pub fn limit_text(limit: Option<&ShaderCacheLimit>) -> String {
    let Some(limit) = limit else {
        return String::new();
    };
    let size = |bytes: f64| [("size", Arg::Text(fmt_bytes(bytes)))];
    match (limit.off, limit.is_default, limit.bytes) {
        (true, _, _) => t("shaders.cache.off"),
        (_, true, None) => t("shaders.cache.driverDefaultUnlimited"),
        (_, true, Some(bytes)) => tv("shaders.cache.driverDefault", &size(bytes)),
        (_, false, None) => t("shaders.cache.noLimit"),
        (_, false, Some(bytes)) => tv("shaders.cache.limit", &size(bytes)),
    }
}

// Words the per-game cache cap, or gives empty text when there is none.
pub fn per_game_text(cache: &ShaderCache) -> String {
    truthy(cache.game_cap_bytes)
        .map_or_else(String::new, |bytes| tv("shaders.cache.perGame", &[("size", Arg::Text(fmt_bytes(bytes)))]))
}

// Picks the note for a limit that can't be read or one that can't be changed.
pub fn cache_note_key(cache: &ShaderCache) -> &'static str {
    if cache.can_change {
        "shaders.cache.cantRead"
    } else {
        "shaders.cache.cantChange"
    }
}

// Tells whether the page may offer to raise the limit: changeable and not already unlimited.
pub fn can_raise_limit(cache: &ShaderCache) -> bool {
    let unlimited = cache.limit.as_ref().is_some_and(|limit| !limit.off && limit.bytes.is_none());
    cache.can_change && !unlimited
}

// ------------ What The Queue Adds ------------
// The one warning the queue shows about the cache it will fill, most pressing first.

vocab!(QueueWarningKind {
    #[default]
    CacheOff = "cacheOff",
    TooBig = "tooBig",
    Over = "over",
    Big = "big",
    Close = "close",
    AmdOver = "amdOver",
    AmdBig = "amdBig",
    GameTooBig = "gameTooBig",
    BigRam = "bigRam",
});

#[derive(Clone, Debug, PartialEq)]
pub struct QueueCacheWarning {
    pub kind: QueueWarningKind,
    pub bytes: f64,
    pub limit: Option<f64>,
    pub game_id: Option<String>,
    pub over: Option<f64>,
    pub games: Vec<GameBytes>,
}

impl QueueCacheWarning {
    // Builds a queue warning of one kind and size with every other detail left empty.
    fn of(kind: QueueWarningKind, bytes: f64) -> Self {
        QueueCacheWarning { kind, bytes, limit: None, game_id: None, over: None, games: Vec::new() }
    }
}

// Returns how much an item will grow the cache, never below zero.
fn growth_of(item: &ShaderQueueItem) -> f64 {
    item.cache_growth.unwrap_or(0.0).max(0.0)
}

// Returns the item with the largest size by the given measure, the first one on ties.
fn largest_by<'a>(
    items: &[&'a ShaderQueueItem],
    size: impl Fn(&ShaderQueueItem) -> f64,
) -> Option<&'a ShaderQueueItem> {
    items.iter().copied().fold(None, |top, item| match top {
        Some(top) if size(item) <= size(top) => Some(top),
        _ => Some(item),
    })
}

// Warns when a capped game alone outgrows the fixed cap or the queued growth overfills its room.
fn fixed_cap_warning(queued: &[&ShaderQueueItem], cap: f64, used: f64) -> Option<QueueCacheWarning> {
    let growing: Vec<&ShaderQueueItem> =
        queued.iter().copied().filter(|i| i.cache_capped && growth_of(i) > 0.0).collect();
    let planned: f64 = growing.iter().map(|i| growth_of(i)).sum();
    if let Some(largest) = largest_by(&growing, growth_of).filter(|largest| growth_of(largest) > cap) {
        return Some(QueueCacheWarning {
            limit: Some(cap),
            game_id: Some(largest.game_id.clone()),
            ..QueueCacheWarning::of(QueueWarningKind::AmdBig, growth_of(largest))
        });
    }
    let room = (cap - used).max(0.0);
    if planned <= room {
        return None;
    }
    let games = growing.iter().map(|i| GameBytes { game_id: i.game_id.clone(), bytes: growth_of(i) }).collect();
    Some(QueueCacheWarning {
        limit: Some(room),
        over: Some(planned - room),
        games,
        ..QueueCacheWarning::of(QueueWarningKind::AmdOver, planned)
    })
}

// Warns about the largest queued game whose estimated cache is bigger than the limit.
fn too_big_warning(queued: &[&ShaderQueueItem], limit: f64, kind: QueueWarningKind) -> Option<QueueCacheWarning> {
    let estimate = |item: &ShaderQueueItem| item.cache_estimate.unwrap_or(0.0);
    let over: Vec<&ShaderQueueItem> =
        queued.iter().copied().filter(|i| growth_of(i) > 0.0 && estimate(i) > limit).collect();
    let largest = largest_by(&over, estimate)?;
    Some(QueueCacheWarning {
        limit: Some(limit),
        game_id: Some(largest.game_id.clone()),
        ..QueueCacheWarning::of(kind, estimate(largest))
    })
}

// Picks the most pressing warning about how the queued compiles will fill the driver's cache.
pub fn queue_cache_warning(queue: &ShaderQueueState, cache: &ShaderCache) -> Option<QueueCacheWarning> {
    let queued: Vec<&ShaderQueueItem> = queue.items.iter().filter(|i| compiles(i)).collect();
    let largest = largest_by(&queued, growth_of)?;
    if let Some(cap) = truthy(cache.fixed_cap_bytes) {
        return fixed_cap_warning(&queued, cap, cache.cap_used_bytes.unwrap_or(0.0));
    }
    if let Some(cap) = truthy(cache.game_cap_bytes) {
        return too_big_warning(&queued, cap, QueueWarningKind::GameTooBig);
    }
    if cache.limit.as_ref().is_some_and(|limit| limit.off) {
        return Some(QueueCacheWarning::of(QueueWarningKind::CacheOff, 0.0));
    }
    let planned: f64 = queued.iter().map(|i| growth_of(i)).sum();
    let large = growth_of(largest) > BIG_COMPILE_BYTES;
    let big = large.then(|| QueueCacheWarning {
        game_id: Some(largest.game_id.clone()),
        ..QueueCacheWarning::of(QueueWarningKind::Big, growth_of(largest))
    });
    let Some(limit) = truthy(cache.limit.as_ref().and_then(|limit| limit.bytes)) else {
        return big;
    };
    if let Some(too_big) = too_big_warning(&queued, limit, QueueWarningKind::TooBig) {
        return Some(too_big);
    }
    let over = |kind| QueueCacheWarning { limit: Some(limit), ..QueueCacheWarning::of(kind, planned) };
    if large && cache.used_bytes + planned > limit {
        return Some(over(QueueWarningKind::Over));
    }
    if big.is_some() {
        return big;
    }
    (planned > 0.0 && cache.used_bytes + planned > limit * 0.9).then(|| over(QueueWarningKind::Close))
}

// Turns a big compile warning into a memory warning on NVIDIA when the game would run short of RAM.
pub fn with_game_memory(
    warning: Option<QueueCacheWarning>,
    queue: &ShaderQueueState,
    vendor: Option<ShaderVendor>,
    ram_gb: f64,
) -> Option<QueueCacheWarning> {
    let warning = warning?;
    if warning.kind != QueueWarningKind::Big || vendor != Some(ShaderVendor::Nvidia) || ram_gb <= 0.0 {
        return Some(warning);
    }
    let item = queue.items.iter().find(|item| Some(&item.game_id) == warning.game_id.as_ref());
    let cache = item.and_then(|item| item.cache_estimate).unwrap_or(0.0).max(warning.bytes);
    let short = cache / 2.0 + GAME_FOOTPRINT_BYTES > ram_gb * GIB * RAM_SHARE;
    Some(QueueCacheWarning { kind: if short { QueueWarningKind::BigRam } else { warning.kind }, ..warning })
}

// ------------ Recordings ------------
// The recording size limits offered and when a recording has reached one.

pub const RECORD_LIMITS_MB: [f64; 7] = [256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0, 0.0];

// Words a recording size limit in megabytes below one gigabyte and in gigabytes above.
pub fn record_limit_text(limit_mb: f64) -> String {
    if limit_mb < 1024.0 {
        return tv("format.mb", &[("n", Arg::Number(limit_mb))]);
    }
    tv("format.gb", &[("n", Arg::Number((limit_mb / 1024.0 * 10.0).round() / 10.0))])
}

// Tells whether a game's recording, less what is kept aside, has reached a nonzero limit.
pub fn record_limit_reached(game: &ShaderGameStatus, limit_mb: f64) -> bool {
    limit_mb > 0.0 && game.recording_bytes - game.recording_aside_bytes >= limit_mb * MIB
}

// ------------ Sharing Status ------------
// The line said about peebify.net, whether it is trouble worth showing and offers Check now, and the sharing settings
// it follows.

const OFFLINE_RETRY_MS: f64 = 5.0 * 60_000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct CloudLine {
    pub tone: ShaderTone,
    pub key: &'static str,
    pub vars: Vars,
}

impl CloudLine {
    // Builds a sharing line of one tone and key with no values filled in.
    fn plain(tone: ShaderTone, key: &'static str) -> Self {
        CloudLine { tone, key, vars: Vec::new() }
    }
}

// Words the time until the next try, never less than a minute.
fn retry_in(cloud: &CloudStatus, now_ms: f64, fallback_ms: f64) -> Arg {
    Arg::Text(fmt_secs(60f64.max((cloud.retry_at_ms.unwrap_or(fallback_ms) - now_ms) / 1000.0)))
}

// Words the sharing status line for peebify.net from the cloud state, with its tone.
pub fn cloud_line(cloud: &CloudStatus, now_ms: f64) -> CloudLine {
    match cloud.state {
        CloudState::Synced => CloudLine::plain(ShaderTone::Good, "shaders.cloud.synced"),
        CloudState::Checking if cloud.uploading => CloudLine::plain(ShaderTone::Busy, "shaders.cloud.uploading"),
        CloudState::Checking => CloudLine::plain(ShaderTone::Busy, "shaders.cloud.checking"),
        CloudState::Offline => {
            let time = retry_in(cloud, now_ms, now_ms + OFFLINE_RETRY_MS);
            if cloud.have > 0.0 {
                let vars =
                    vec![("count", Arg::Number(cloud.have)), ("n", Arg::Text(fmt_count(cloud.have))), ("time", time)];
                CloudLine { tone: ShaderTone::Idle, key: "shaders.cloud.offline", vars }
            } else {
                CloudLine { tone: ShaderTone::Idle, key: "shaders.cloud.offlineEmpty", vars: vec![("time", time)] }
            }
        }
        CloudState::Unavailable => CloudLine::plain(ShaderTone::Idle, "shaders.cloud.unavailable"),
        CloudState::Off => CloudLine::plain(ShaderTone::Idle, "shaders.cloud.off"),
        CloudState::Paused => CloudLine::plain(ShaderTone::Idle, "shaders.cloud.paused"),
        CloudState::Waiting => CloudLine {
            tone: ShaderTone::Idle,
            key: "shaders.cloud.waiting",
            vars: vec![("time", retry_in(cloud, now_ms, now_ms))],
        },
        CloudState::Error => {
            let error = cloud.error.as_deref().map(|e| e.trim().trim_end_matches('.')).filter(|e| !e.is_empty());
            match error {
                Some(error) => CloudLine {
                    tone: ShaderTone::Warn,
                    key: "shaders.cloud.error",
                    vars: vec![("error", Arg::Text(error.to_string()))],
                },
                None => CloudLine::plain(ShaderTone::Warn, "shaders.cloud.errorUnknown"),
            }
        }
    }
}

// Tells whether the sharing state is trouble worth showing, such as offline, paused or an error.
pub fn sharing_trouble(cloud: &CloudStatus) -> bool {
    matches!(
        cloud.state,
        CloudState::Offline | CloudState::Error | CloudState::Paused | CloudState::Waiting | CloudState::Unavailable
    )
}

// Tells whether the sharing line should offer Check now.
pub fn offers_check_now(cloud: &CloudStatus) -> bool {
    matches!(cloud.state, CloudState::Offline | CloudState::Error | CloudState::Synced)
}

// Tells whether a setting is anything but false, so a missing one counts as on.
fn not_false(values: &HashMap<String, String>, key: &str) -> bool {
    values.get(key).map(String::as_str) != Some("false")
}

// Tells whether shared shaders are downloaded, needing both pre-compilation and downloads on.
pub fn shares_download(values: &HashMap<String, String>) -> bool {
    not_false(values, "shaderPrecompile") && not_false(values, "shaderShareDownload")
}

// Picks the share upload description, with its own wording for Intel graphics.
pub fn share_upload_key(vendor: Option<ShaderVendor>) -> &'static str {
    if vendor == Some(ShaderVendor::Intel) {
        "shaders.options.shareUpload.descriptionIntel"
    } else {
        "shaders.options.shareUpload.description"
    }
}

// Picks the recording consent message for Intel, for uploads on, or for a recording kept on this PC.
pub fn record_consent_key(values: &HashMap<String, String>, vendor: Option<ShaderVendor>) -> &'static str {
    if vendor == Some(ShaderVendor::Intel) {
        return "shaders.record.confirmMessageIntel";
    }
    if not_false(values, "shaderPrecompile") && not_false(values, "shaderShareUpload") {
        "shaders.record.confirmMessage"
    } else {
        "shaders.record.confirmMessageLocal"
    }
}

#[cfg(test)]
mod tests;
