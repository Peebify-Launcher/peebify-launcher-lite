#![windows_subsystem = "windows"]

// ------------ Shader Warm ------------
// peebify-shader-warm.exe, the compiler on the segment heap: its manifest asks for it, since on the NT heap NVIDIA's
// compiler threads queue on the heap's lock. AMD's runs peebify-shader-warm-nt.exe, built from the same modules.

#[cfg(windows)]
mod d3d11;
#[cfg(windows)]
mod d3d12;
#[cfg(windows)]
mod supervise;
#[cfg(windows)]
mod vulkan;
#[cfg(windows)]
mod warm;

// Runs the shader warm compiler on the NT heap and exits with its result code.
fn main() {
    #[cfg(windows)]
    std::process::exit(warm::run());
}
