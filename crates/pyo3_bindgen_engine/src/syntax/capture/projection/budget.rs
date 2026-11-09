use super::{
    Loss, LossReason, Position, Projector, ResourceKind, ResourcePhase, Result, checkpoint,
};

impl Projector<'_> {
    pub(super) fn loss(
        &mut self,
        symbol: &str,
        position: Position,
        reason: LossReason,
    ) -> Result<()> {
        let loss = Loss {
            symbol: symbol.to_owned(),
            position,
            reason,
        };
        self.tick()?;
        if !self.losses.iter().any(|existing| existing == &loss) {
            self.reserve(1)?;
            self.losses.insert(loss);
        }
        Ok(())
    }

    pub(super) fn reserve_metadata(&mut self, count: usize) -> Result<()> {
        self.reserve(count)?;
        self.metadata_nodes = self.metadata_nodes.saturating_add(count);
        Ok(())
    }

    pub(super) fn tick(&mut self) -> Result<()> {
        self.visits = self.visits.wrapping_add(1);
        if self.visits % 128 == 0 {
            checkpoint(self.budget)?;
        }
        Ok(())
    }

    pub(super) fn docstring(&self, value: Option<&str>) -> Option<String> {
        value.filter(|_| self.include_docs).map(str::to_owned)
    }

    pub(super) fn reserve(&mut self, count: usize) -> Result<()> {
        self.tick()?;
        let nodes = self.nodes.saturating_add(count);
        self.budget.check_whole_resource(
            ResourceKind::ModelNodes,
            ResourcePhase::Normalization,
            nodes as u128,
        )?;
        self.nodes = nodes;
        Ok(())
    }
}

#[cfg(test)]
#[path = "budget_tests.rs"]
mod tests;
