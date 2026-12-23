//! Reveal Inserter replacement (port of the Python `revealins`): `.rvl`/`.rvs` from
//! Diamond's synthesis output, with the Inserter's design rules.

pub mod design;
pub mod diamond;
pub mod drc;
pub mod expr;
pub mod hdl;
pub mod rvl;
pub mod spec;

pub use design::{load as load_design, Design, Signal};
pub use spec::{build as build_core, read_spec, Core};

/// One finding of spec resolution or the design rule check.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    /// "error" | "warning" | "info"
    pub severity: String,
    pub message: String,
}

impl Problem {
    pub fn new(severity: &str, message: impl Into<String>) -> Problem {
        Problem { severity: severity.into(), message: message.into() }
    }

    pub fn is_error(&self) -> bool {
        self.severity == "error"
    }
}
