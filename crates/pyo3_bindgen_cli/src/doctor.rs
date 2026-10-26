//! Process environment diagnosis, separate from generation and publication.

mod dispatch;
mod document;
mod probe;

pub use dispatch::run_doctor;
