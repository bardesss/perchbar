//! Perchbar: Windows 11 taskbar widgets. The binary in `main.rs` wires these
//! modules together; integration tests drive them directly.

pub mod approvals;
pub mod battery;
pub mod commands;
pub mod display;
pub mod instances;
pub mod link;
pub mod load;
pub mod logbook;
pub mod logger;
pub mod manifest;
pub mod media;
pub mod notify;
pub mod package;
pub mod paths;
pub mod prefs;
pub mod proxy;
pub mod sandbox;
pub mod scheduler;
pub mod secrets;
pub mod settings_window;
pub mod setup;
pub mod shipped;
pub mod startup_task;
pub mod strip;
pub mod update;
pub mod validate;
pub mod window_icon;
pub mod window_size;
