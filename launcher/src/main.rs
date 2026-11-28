// ------------ Launcher Executable ------------
// The launcher's program entry, which hands straight to the library's run.
// Release builds use the Windows subsystem, so no console window opens.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Starts the launcher by running the library's boot sequence.
fn main() {
    peebify_launcher_lib::run();
}
