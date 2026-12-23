//! Reveal Analyzer replacement (port of the Python `revealctl`).

pub mod capture;
pub mod config;
pub mod expr;
pub mod jtag;
pub mod protocol;
pub mod vcd;

pub use capture::{decode, setup_trigger, Capture, Outcome, Row, TriggerOptions};
pub use config::{load_rvl, load_rvs, Core, Settings};
pub use jtag::{Jtag, MpsseJtag, ReplayJtag};
pub use protocol::RevealCore;
