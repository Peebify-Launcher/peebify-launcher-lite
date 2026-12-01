// ------------ System ------------
// The launcher's own plumbing: the app host, logging, HTTP, files and processes, the config, the windows and tray,
// single-instance handling, wallpapers, self-updates and peebify.net's launcher policy.

pub(crate) mod config;
pub(crate) mod fs_util;
pub(crate) mod host;
pub mod http;
pub mod logger;
pub(crate) mod platform;
pub(crate) mod process;
pub(crate) mod remote_config;
pub(crate) mod tray;
pub(crate) mod updater;
pub(crate) mod wallpaper_cache;
pub(crate) mod window;
