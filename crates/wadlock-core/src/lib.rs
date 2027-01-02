//! WADlock core: a GUI-free library for managing UZDoom, IWADs, mods,
//! load orders, launch plans, artwork and desktop entries.
//!
//! The crate is intentionally free of GUI dependencies so everything here can
//! be unit-tested and later reused by a Windows front end.

pub mod artwork;
pub mod backup;
pub mod catalog;
pub mod cleanup;
pub mod compat;
pub mod desktop;
pub mod diagnostics;
pub mod download;
pub mod engine;
mod ico;
pub mod keymap;
pub mod launch;
pub mod library;
pub mod library_backup;
pub mod mod_options;
pub mod model;
pub mod paths;
mod platform;
pub mod playlist;
pub mod saves;
pub mod settings;
pub mod state;
pub mod sync;
pub mod updater;
pub mod updates;
pub mod util;
pub mod wad;
