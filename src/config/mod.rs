//! Settings: paths, `config.toml`, `state.toml`.

mod file;
pub mod paths;
pub mod settings;
pub mod state;

pub use paths::Paths;
pub use settings::{LoadResult, Settings};
pub use state::State;
