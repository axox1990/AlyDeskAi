pub mod audio;
pub mod bench;
pub mod control;
pub mod desktop;
pub mod diag;
pub mod features;
pub mod guardian;
pub mod gui;
pub mod keys;
pub mod mcp;
pub mod models;
pub mod overlay;
pub mod relay;
#[cfg(target_os = "linux")]
pub mod session;
#[rustfmt::skip]
pub mod ui_copy;
