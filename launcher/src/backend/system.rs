// ------------ System ------------
// The launcher's own plumbing: the app host, logging, HTTP, files and processes, the config, the windows and tray,
// single-instance handling, wallpapers and self-updates.

pub(crate) mod api_config;
pub(crate) mod config;
pub(crate) mod fs_util;
mod hang_watch;
pub(crate) mod host;
pub mod http;
pub(crate) mod instance;
pub mod logger;
pub(crate) mod native;
pub(crate) mod platform;
pub(crate) mod process_utils;
mod tray;
pub(crate) mod ui_state;
pub(crate) mod updater;
pub(crate) mod wallpaper_cache;
pub(crate) mod window_manager;
