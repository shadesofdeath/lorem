//! Lorem — a dense, native music player for Windows (Rust + Win32 + Direct2D).
//!
//! All `unsafe` code lives in [`sys`]; every other module is safe Rust.

#![deny(unsafe_code)]

#[allow(unsafe_code)]
pub mod sys;

pub mod app;
pub mod build_info;
pub mod config;
pub mod geom;
pub mod library;
pub mod playlist;
pub mod ui;
pub mod util;

/// Process entry point used by `main.rs`.
pub fn run() -> i32 {
    app::run()
}
