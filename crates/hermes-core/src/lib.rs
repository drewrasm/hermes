//! Hermes core: snapshot, ingest, store and read iMessage data.
//!
//! All logic lives here. `hermes-cli` and the app are thin callers.
//! See `GLOSSARY.md` at the repo root for terms and decisions.

pub mod archive;
pub mod contacts;
#[cfg(any(test, feature = "demo"))]
pub mod demo;
pub mod ingest;
pub mod iphone;
pub mod read;
pub mod schema;
pub mod snapshot;
pub mod source;
pub mod verify;
