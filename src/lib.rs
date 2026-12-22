//! Runs and checks Claude Code hooks outside of Claude Code.
//!
//! The rules follow the public hooks reference. Only [`run`] starts processes.

pub mod condition;
pub mod decision;
pub mod events;
pub mod fire;
pub mod lint;
pub mod locate;
pub mod matcher;
pub mod payload;
pub mod report;
pub mod run;
pub mod settings;
pub mod shell;
pub mod suite;
