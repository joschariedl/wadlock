//! Full-screen views. Each module adds methods to `WadlockApp`.

mod create;
mod detail;
mod display;
mod engine;
mod library;
mod maps;
mod mods;
mod onboarding;
pub(crate) mod options;
pub(crate) use library::LibraryViewSnapshot;
pub(crate) use maps::{
    MapLibraryRowHeights, MapLibrarySnapshot, ProfileMapsCacheKey, ProfileMapsDerived,
};
pub(crate) use mods::ModsViewSnapshot;
mod settings;
