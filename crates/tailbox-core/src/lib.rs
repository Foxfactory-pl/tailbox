//! `tailbox-core`: domain types, pure state reducer, ports and feature flags.
//!
//! This crate depends on no other internal crate (DESIGN.md §2.2). At milestone M0
//! it only holds [`FeatureFlags`]; the rest arrives in M1.
#![deny(missing_docs)]

mod features;

pub use features::FeatureFlags;
