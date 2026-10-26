//! Python-free capture projection, separate from ordinary Rust emission.

mod annotation_text;
mod projection;

pub(crate) use projection::{
    Projection, ProjectionSettings, check_input, checkpoint, project_metered_with_nested,
};

#[cfg(test)]
pub(crate) use projection::{Loss, LossReason, Position, project, project_metered};
