// ------------ Shader Options Tests ------------
// The thread and memory choices, and which cache rows each card and driver gets.

use super::*;
use crate::views::lib::ipc_shaders::{ShaderCache, ShaderCleanup, ShaderGpu};

fn values(options: &[(String, String)]) -> Vec<&str> {
    options.iter().map(|(value, _)| value.as_str()).collect()
}

#[test]
fn threads_offer_automatic_then_each_count_and_a_saved_count_past_this_pc_reads_as_its_most() {
    let options = thread_options(4.0);
    assert_eq!(values(&options), ["0", "1", "2", "3", "4"]);
    assert_eq!(options[0].1, t("shaders.options.automatic"));
    let of = tv("shaders.options.of", &[("count", Arg::Number(3.0)), ("max", Arg::Number(4.0))]);
    assert_eq!(options[3].1, of);
    assert_eq!(
        (thread_value(0.0, 16.0), thread_value(6.0, 16.0), thread_value(40.0, 16.0)),
        ("0".into(), "6".into(), "16".into())
    );
    assert_eq!(values(&thread_options(0.0)), ["0"]);
}

#[test]
fn memory_offers_whole_gigabytes_from_2_up_to_what_this_pc_allows_keeping_a_saved_size() {
    assert_eq!(values(&memory_options(13.6, 0.0)), ["0", "2", "3", "4", "6", "8", "12", "13"]);
    assert_eq!(values(&memory_options(13.6, 5.0)), ["0", "2", "3", "4", "5", "6", "8", "12", "13"]);
    assert_eq!(
        values(&memory_options(16.0, 40.0)),
        ["0", "2", "3", "4", "6", "8", "12", "16"],
        "past the most isn't offered"
    );
    assert_eq!(
        (memory_value(0.0, 16.0), memory_value(40.0, 16.0), memory_value(8.0, 16.0)),
        ("0".into(), "16".into(), "8".into())
    );
}

#[test]
fn the_cache_group_holds_what_the_card_and_driver_offer() {
    let nvidia = Some(ShaderGpu { vendor: ShaderVendor::Nvidia, ..ShaderGpu::default() });
    let mut overview = ShaderOverview { gpu: nvidia, ..ShaderOverview::default() };
    assert_eq!(cache_shape(&overview), CacheShape::Hidden, "a limit it can neither change nor read");
    assert!(!shows_cleanup(&overview));
    overview.cache = ShaderCache { can_change: true, ..ShaderCache::default() };
    overview.cleanup = Some(ShaderCleanup { present: true, ..ShaderCleanup::default() });
    assert_eq!(cache_shape(&overview), CacheShape::Choose);
    assert!(shows_cleanup(&overview));
    overview.cache.game_cap_bytes = Some(1024.0);
    assert_eq!(cache_shape(&overview), CacheShape::PerGame(1024.0));
    overview.cache.fixed_cap_bytes = Some(2048.0);
    assert_eq!(cache_shape(&overview), CacheShape::Fixed(2048.0));
    overview.gpu = Some(ShaderGpu { vendor: ShaderVendor::Amd, ..ShaderGpu::default() });
    assert!(!shows_cleanup(&overview), "Windows' cleanup only matters for NVIDIA's cache");
}

#[test]
fn every_group_names_its_rows_once_and_only_the_rows_that_follow_pre_compiling_rest() {
    let all: Vec<Opt> = GROUPS.iter().flat_map(|(_, opts)| opts.iter().copied()).collect();
    assert_eq!(all.len(), 12);
    let resting: Vec<Opt> = all.iter().copied().filter(|opt| opt.rests_while_off()).collect();
    assert_eq!(resting, [Opt::BeforeLaunch, Opt::Background, Opt::RayTracing, Opt::ShareDownload, Opt::ShareUpload]);
    for opt in all {
        let (title, description) = opt.words();
        assert_ne!(t(title), title, "{opt:?}");
        assert_ne!(t(description), description, "{opt:?}");
    }
}
