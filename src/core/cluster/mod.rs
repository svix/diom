use openraft::type_config::alias::{LogIdOf, NodeIdOf, NodeOf};

pub(crate) mod app;
mod applier;
mod background;
#[cfg(test)]
mod determinism_tests;
mod discovery;
#[cfg(test)]
mod dst_tests;
mod handle;
mod logs;
pub(crate) mod middleware;
#[cfg(test)]
mod model_tests;
pub(crate) mod network;
mod node;
mod operations;
pub mod proto;
pub(crate) mod raft;
mod serialized_state_machine;
#[cfg(test)]
mod sim_runtime;
mod state_machine;
#[cfg(test)]
mod test_workload;
pub(crate) mod version;

pub use self::{
    app::router,
    handle::{RaftState, RequestWithContext},
    logs::DiomLogs,
    raft::{Raft, TypeConfig, initialize_raft},
    state_machine::Stores,
};

pub(crate) type LogId = LogIdOf<TypeConfig>;
pub type NodeId = NodeIdOf<TypeConfig>;
pub(crate) type Node = NodeOf<TypeConfig>;
pub(crate) type RaftError<E = openraft::errors::Infallible> =
    openraft::error::RaftError<TypeConfig, E>;
pub(crate) type ClientWriteError = openraft::error::ClientWriteError<TypeConfig>;
pub(crate) type SnapshotSignature = openraft::type_config::alias::SnapshotSignatureOf<TypeConfig>;

pub use state_machine::ClusterId;
