//! Shared support loaded once by the engine's unit-test crate.
use crate::{FunctionKindIr, MethodKindIr, ParameterKindIr};
#[path = "callable.rs"]
pub(crate) mod callable;
#[path = "config.rs"]
pub(crate) mod config;
#[path = "mod.rs"]
pub(crate) mod schema;
