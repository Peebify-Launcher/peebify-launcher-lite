#![windows_subsystem = "windows"]

// ------------ Elevated Helper ------------
// peebify-elevated.exe, the one helper that asks for administrator rights. Its first argument names the job (the FPS
// unlocker, the mod loader, the launch shim or the GPU tool); the job reads its own arguments after it.

mod fps;
mod gpu;
mod mods;
mod shim;

const JOB_ARGUMENTS: usize = 2;
const EXIT_BAD_ARGUMENTS: i32 = 2;

// Runs the job the first argument names and exits with its code, or with the bad-arguments code for any other.
#[cfg(windows)]
fn main() {
    use peebify_helpers::common::{MODE_FPS, MODE_GPU, MODE_MODS, MODE_SHIM};

    let code = match std::env::args().nth(1).as_deref() {
        Some(MODE_FPS) => fps::helper::main(),
        Some(MODE_MODS) => mods::host::main(),
        Some(MODE_SHIM) => shim::shim::main(),
        Some(MODE_GPU) => gpu::tool::main(),
        _ => EXIT_BAD_ARGUMENTS,
    };
    std::process::exit(code);
}

// Exits with the bad-arguments code, since the helper only works on Windows.
#[cfg(not(windows))]
fn main() {
    std::process::exit(EXIT_BAD_ARGUMENTS);
}
