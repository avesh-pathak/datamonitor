//! Data Monitor shared library: formatting, settings, sampling, WinRT usage,
//! Windows taskbar geometry, and the static landing-page server.

pub mod format;
pub mod sampler;
pub mod settings;
pub mod taskbar;
pub mod usage;
pub mod webserver;
pub mod autostart;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
