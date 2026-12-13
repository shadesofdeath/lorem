//! Plugins (user request): custom commands, event hooks and plugin processes that
//! talk to Lorem over standard input/output.
//!
//! - [`config`]: the `[plugins]` section of `config.toml` (`[[plugins.command]]`,
//!   `[[plugins.hook]]`, `[[plugins.process]]`) and its validation.
//! - [`fields`]: [`TrackFields`], the field map arguments are expanded against
//!   with the format engine (`%artist%`, `[%date%]`).
//! - [`launch`]: planning a custom command into processes ([`CommandConfig::plan`]).
//! - [`runner`]: [`Runner`] starts commands off the UI thread and reports
//!   [`RunEvent`]s.
//! - [`hooks`]: [`HookDispatcher`] starts hooks for [`Event`]s, at most once per
//!   250 ms per hook.
//! - [`protocol`] and [`host`]: [`PluginHost`] runs plugin processes that speak
//!   JSON lines (protocol version 1) and die with Lorem.
//!
//! Nothing here blocks the calling (UI) thread: processes are started, read
//! and written on background threads, which report through channels and an
//! optional [`Wake`] callback (typically posting a window message).

pub mod config;
pub mod event;
pub mod fields;
pub mod hooks;
pub mod host;
pub mod launch;
mod notify;
pub mod protocol;
pub mod runner;

pub use config::{
    validate, CommandConfig, CommandMode, ConsoleMode, HookConfig, Issue, PluginsConfig, Problem,
    ProcessConfig, Section, ShowIn,
};
pub use event::{Event, EventKind, PlayState};
pub use fields::TrackFields;
pub use hooks::{Clock, HookDispatcher, SystemClock};
pub use host::{PluginCommand, PluginHost, PluginState, PluginStatus};
pub use launch::{Launch, Origin, PlanError};
pub use notify::Wake;
pub use protocol::Request;
pub use runner::{RunEvent, Runner};
