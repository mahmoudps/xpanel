//! In-place migration: a server running another control panel, or none, becomes an xPanel server
//! on the same machine. `docs/planning/SERVER-MIGRATION.md` section 18 records the design.

pub mod checks;
pub mod model;
pub mod panels;
