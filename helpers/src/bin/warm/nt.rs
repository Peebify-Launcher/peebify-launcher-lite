#![windows_subsystem = "windows"]

// ------------ Shader Warm On The NT Heap ------------
// peebify-shader-warm-nt.exe, the same compiler as peebify-shader-warm.exe on the NT heap, for AMD, whose shader
// compiler is slower on the segment heap: its manifest leaves the heap type alone.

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
