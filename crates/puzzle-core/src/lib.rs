//! Puzzle Gateway core: domain model, canonical (provider-neutral) protocol
//! types, configuration and the storage port.
//!
//! This crate deliberately has no I/O dependencies. Everything that talks to a
//! database, the network or the operating system lives in an adapter crate
//! (`puzzle-storage`, `puzzle-providers`, `puzzle-vault`, `puzzle-gateway-api`),
//! which keeps business rules testable without side effects.

pub mod canonical;
pub mod config;
pub mod domain;
pub mod error;
pub mod ports;

pub use error::{Error, Result};
