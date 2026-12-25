//! Platform boundary for OS-specific behaviour.
//!
//! The public modules (`paths`, `engine`, `desktop`, `launch`, `util`) expose
//! one portable API; the submodules here hold the Linux and Windows
//! implementations selected at compile time. Linux behaviour is the reference
//! implementation and stays unchanged.

pub(crate) mod desktop;
pub(crate) mod engine;
pub(crate) mod launch;
pub(crate) mod paths;
pub(crate) mod util;
