//! The clocks: std's everywhere but a browser, whose WebAssembly target
//! has no clock std can read (`Instant::now` panics there), so
//! `performance.now()` and `Date.now()` stand in. Portable crates take
//! their `Instant` and `SystemTime` from here. On every other target
//! these are std's own types, re-exported, which is also why clippy can't
//! ban std's `now` for them: both paths name the same function there.

pub use web_time::{Instant, SystemTime, UNIX_EPOCH};
