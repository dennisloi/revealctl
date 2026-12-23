//! revealctl: open-source replacement for Lattice Reveal (Diamond 3.14, ECP5).
//!
//! * [`analyzer`]: the Reveal Analyzer side. Talks to a Reveal logic-analyzer core over
//!   JTAG (FT2232H MPSSE via libusb, or a recorded Diamond session for offline replay):
//!   trigger setup, arm, poll, manual trigger, trace readout, VCD/text export.
//! * [`inserter`]: the Reveal Inserter side. Builds `.rvl`/`.rvs` project files from
//!   Diamond's synthesis output (`impl1/*.lsedata`), with the Inserter's design rules.
//!
//! Protocol and file formats: `docs/protocol.md`, `docs/inserter.md`.

pub mod analyzer;
pub mod error;
pub mod inserter;

pub use error::{Error, Result};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
