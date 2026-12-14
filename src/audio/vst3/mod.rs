//! VST3 effect plugins as stages of the DSP chain (Faz 38), hosted without the
//! Steinberg SDK (the interfaces are in [`crate::sys::vst3`]).
//!
//! * [`scan`]: finding modules and listing their effects, cached in the data
//!   folder ([`store`]) so that startup never loads a plugin. Modules load when
//!   the user scans, or when a plugin in the chain is first needed.
//! * [`host`]: the `lorem-vst3` thread. It loads modules, makes and sets up
//!   instances, keeps their state and hosts the editor windows; nothing else
//!   calls into a plugin except the decode thread's `setProcessing` / `process`.
//! * [`slot`]: one plugin class as the chain sees it (prepared instances leased
//!   by the decode thread, the status the DSP Manager shows).
//! * [`stage`]: the chain stage (dry/wet fades, failures).
//!
//! Safety around third-party code: a marker file is written before a module is
//! loaded and before an instance is set up and runs its first block, and removed
//! once that went well; a marker found at startup puts the plugin on the
//! blacklist. A plugin whose setup or processing fails is taken out of the chain
//! (the audio goes on without it).

pub mod host;
pub mod scan;
pub mod slot;
pub mod stage;
pub mod store;

use std::path::PathBuf;

pub use crate::sys::vst3::Tuid;
pub use host::{Catalog, EditorRequest, Host, HostEvent, ParamRow};
pub use slot::{Bypass, Fmt, PluginRef, Slot, Status};
pub use stage::Vst3Stage;
pub use store::{class_key, BlackEntry};

/// Frames per `process` call (the decode thread's chunk).
pub const MAX_BLOCK: usize = 2048;
/// Instances of one plugin at most: two runs during a crossfade between tracks,
/// and one more while the chain's order changes.
pub const MAX_INSTANCES: usize = 3;
/// How long a starting run waits for its plugins (all together).
pub const START_WAIT: std::time::Duration = std::time::Duration::from_millis(1000);

/// An effect a scan found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginInfo {
    pub id: Tuid,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub sub_categories: String,
    /// The module file.
    pub path: PathBuf,
}
