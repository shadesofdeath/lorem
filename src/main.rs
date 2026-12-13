#![deny(unsafe_code)]
#![windows_subsystem = "windows"]

/// Debug builds count the application's own heap (README §19: ≤ 3 MB at T0); the
/// counters are logged 10 s and 30 s after start-up and at exit.
#[cfg(debug_assertions)]
#[global_allocator]
static HEAP: lorem::sys::alloc::Counting = lorem::sys::alloc::Counting;

fn main() {
    #[cfg(debug_assertions)]
    lorem::sys::alloc::log_at(&[10, 30]);
    let code = lorem::run();
    #[cfg(debug_assertions)]
    lorem::log_info!("{} (at exit)", lorem::sys::alloc::stats());
    std::process::exit(code);
}
