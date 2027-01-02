//! Platform-independent frame construction and backend selection.
//! No window handles, device contexts or event loop dependencies.
#![forbid(unsafe_code)]
pub mod frame;
pub mod scheduler;
pub mod surfaces;
