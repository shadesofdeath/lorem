//! Settings: paths, `config.toml`, `state.toml`, equalizer preset files.

pub mod autoeq;
pub mod backup;
pub mod eq_presets;
mod file;
pub mod paths;
pub mod settings;
pub mod state;

pub use paths::Paths;
pub use settings::{LoadResult, Settings};
pub use state::State;
