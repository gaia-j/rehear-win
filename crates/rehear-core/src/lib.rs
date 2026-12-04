//! Platform-independent core of **rehear.**
//!
//! Everything that does not touch an operating-system API lives here, so it can be
//! unit tested with `cargo test` on any machine and reused by a future Linux port:
//!
//! - [`ring`]: lock-free SPSC ring buffer used by real-time capture threads.
//! - [`clock`]: the common monotonic host clock (QPC on Windows).
//! - [`drift`]: drift / gap correction rules.
//! - [`resampler`]: streaming windowed-sinc sample-rate converter.
//! - [`codec`]: codec traits (AAC on Windows, Opus on Linux later) and a test codec.
//! - [`segment`] and [`pipeline`]: the rolling buffer of ~10 s encoded segments.
//! - [`timeline`], [`export`], [`limiter`], [`wav`]: export path.
//! - [`session`]: temporary folders and clean-up.
//! - [`settings`] and [`format`]: user preferences and display helpers.

#![allow(clippy::needless_range_loop, clippy::new_ret_no_self, clippy::type_complexity)]

pub mod clock;
pub mod codec;
pub mod constants;
pub mod drift;
pub mod error;
pub mod export;
pub mod format;
pub mod limiter;
pub mod pipeline;
pub mod resampler;
pub mod ring;
pub mod segment;
pub mod session;
pub mod settings;
pub mod timeline;
pub mod util;
pub mod wav;

pub use clock::HostClock;
pub use constants::SourceKind;
pub use error::{Error, Result};
