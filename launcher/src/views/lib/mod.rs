// ------------ View Library ------------
// The views' shared helpers: backend calls and events, strings, formats, motion, icons, built-in and remote files.

pub mod app_events;
pub mod app_notices;
pub mod assets;
pub mod custom_media;
pub mod download;
pub mod format;
pub mod game_actions;
pub mod gamebanana;
pub mod hooks;
pub mod hotkeys;
pub mod i18n;
pub mod icons;
pub mod inline_format;
pub mod install_preload;
pub mod ipc;
pub mod ipc_games;
pub mod ipc_mods;
pub mod ipc_overlay;
pub mod ipc_shaders;
pub mod launcher_hooks;
pub mod launcher_update;
pub mod motion;
pub mod page_preload;
pub mod playtime;
pub mod remote_image;
pub mod reorder;
pub mod rpc;
pub mod scale_transition;
pub mod shaders;
pub mod shaders_cache;
pub mod shaders_charts;
pub mod shaders_queue;
#[cfg(debug_assertions)]
pub mod snapshot;
pub mod translator;
