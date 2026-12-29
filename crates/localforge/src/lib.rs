//! The LocalForge agent as a library, for the command line program and the desktop app.
//!
//! A program that uses it must pass its arguments to [`server::guard`] when the first one is
//! [`server::GUARD`], because the model server is watched by a second copy of the program.

pub mod agent;
pub mod approval;
pub mod bench;
pub mod chat;
pub mod code;
pub mod data;
pub mod diff;
pub mod event;
pub mod gguf;
pub mod llm;
#[cfg(test)]
mod more_tests;
pub mod notes;
pub mod plan;
pub mod process;
pub mod server;
pub mod show;
pub mod stop;
pub mod tools;
