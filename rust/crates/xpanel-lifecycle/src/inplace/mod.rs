//! In-place migration: a server running another control panel, or none, becomes an xPanel server
//! on the same machine. `docs/planning/SERVER-MIGRATION.md` section 18 records the design.

pub mod addresses;
pub mod built;
pub mod checks;
pub mod cleanup;
pub mod cli;
pub mod database;
pub mod held;
pub mod journal;
pub mod later;
pub mod live;
pub mod lock;
pub mod machine;
pub mod mariadb;
pub mod model;
pub mod panels;
pub mod parts;
pub mod restart;
pub mod rollback;
pub mod snapshot;
pub mod system;
#[cfg(test)]
mod tests;
