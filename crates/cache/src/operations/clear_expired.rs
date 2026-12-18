use super::{CacheRequest, ClearExpiredResponse};
use crate::{State, operations::CacheRaftState};
use diom_core::PersistableValue;
use diom_error::Result;
use diom_operations::OpContext;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PersistableValue)]
pub struct ClearExpiredOperation {}

impl ClearExpiredOperation {
    pub fn new() -> Self {
        Self {}
    }
}

impl ClearExpiredOperation {
    fn apply_real(self, state: &State, ctx: &OpContext) -> Result<()> {
        state.controller().clear_expired_in_raft(ctx.timestamp)?;
        Ok(())
    }
}

impl CacheRequest for ClearExpiredOperation {
    fn apply(self, state: CacheRaftState<'_>, ctx: &OpContext) -> ClearExpiredResponse {
        ClearExpiredResponse::new(self.apply_real(state.state, ctx))
    }
}
