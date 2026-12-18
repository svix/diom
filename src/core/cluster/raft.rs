use std::{collections::BTreeMap, sync::Arc, time::Instant};

use anyhow::Context;
use diom_core::Monotime;
use diom_error::CanFailExt;
use eyeball::Observable;
use openraft::error::{InitializeError, RaftError};
use tap::TapOptional;

use super::{
    handle::{DEFAULT_HOP_TTL, RaftState, Request, RequestWithContext, Response},
    network::NetworkFactory,
    node::{Node, NodeId},
    proto::ForwardedWriteRequest,
};
use crate::{
    AppState,
    cfg::Configuration,
    core::{
        cluster::{
            operations::SetClusterUuidOperation,
            state_machine::{ClusterId, StoreHandle},
        },
        metrics::{ClusterMetrics, ClusterNetworkMetrics, LogMetrics, OpenraftMetrics},
    },
};

#[cfg(not(test))]
openraft::declare_raft_types!(
    pub TypeConfig:
        D = Arc<RequestWithContext>,
        R = Response,
        Node = Node,
        NodeId = NodeId,
);

// Tests run openraft on a runtime that replays the same way for the same seed. See
// `sim_runtime` and `dst_tests`.
#[cfg(test)]
openraft::declare_raft_types!(
    pub TypeConfig:
        D = Arc<RequestWithContext>,
        R = Response,
        Node = Node,
        NodeId = NodeId,
        AsyncRuntime = super::sim_runtime::SimRuntime,
);

pub type Raft = openraft::Raft<TypeConfig, StoreHandle>;

pub(super) async fn initialize_cluster(
    raft: &Raft,
    network: &NetworkFactory,
    cluster: BTreeMap<NodeId, Node>,
) -> anyhow::Result<ClusterId> {
    let start = Instant::now();
    match raft.initialize(cluster.clone()).await {
        Ok(_) => {}
        Err(RaftError::APIError(InitializeError::NotAllowed(_))) => {
            anyhow::bail!("cluster already initialized");
        }
        Err(err) => {
            tracing::error!(?err, "error initializing cluster");
            return Err(err.into());
        }
    };
    let new_id = ClusterId::generate();
    tracing::info!(cluster_id = %new_id, "cluster initialized, setting cluster_id");
    let mut attempts = 0;
    while let Err(err) = write_cluster_id(raft, network, &cluster, new_id).await {
        attempts += 1;
        if attempts >= 50 {
            tracing::error!(?err, "failed to set initial cluster id");
            return Err(err);
        }
        tracing::debug!(?err, "setting the initial cluster id failed, retrying");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    tracing::debug!(elapsed = ?start.elapsed(), "initialization finished");
    Ok(new_id)
}

/// Write the cluster id through whichever node won the first election.
///
/// Log index 1 (the initial membership) exists before any node leads, so waiting for it is not
/// enough. Writing before the election finished failed with no leader to forward to, and with
/// several initial voters another node may win, which left clusters without an id for good.
async fn write_cluster_id(
    raft: &Raft,
    network: &NetworkFactory,
    cluster: &BTreeMap<NodeId, Node>,
    id: ClusterId,
) -> anyhow::Result<()> {
    let metrics = raft
        .wait(None)
        .metrics(
            |m| m.current_leader.is_some(),
            "waiting for someone to become the leader",
        )
        .await?;
    let leader = metrics.current_leader.context("no leader")?;
    // before initialization there is no cluster Monotime to read yet
    #[allow(clippy::disallowed_methods)]
    let request = RequestWithContext::new(
        Request::ClusterInternal(SetClusterUuidOperation(id).into()),
        jiff::Timestamp::now().into(),
        None,
    );
    if leader == metrics.id {
        #[allow(clippy::disallowed_methods)]
        raft.client_write(Arc::new(request)).await?;
    } else {
        let node = cluster
            .get(&leader)
            .context("leader is not an initial voter")?;
        network
            .client_for(leader, node)
            .forward_request(ForwardedWriteRequest {
                source_node_id: metrics.id,
                request,
                hop_ttl: DEFAULT_HOP_TTL,
            })
            .await?;
    }
    Ok(())
}

struct RaftStateWatcherInner {
    my_node_id: NodeId,
    has_applied_log: bool,
    is_single_node: bool,
    leader: Option<(NodeId, u64)>,
    is_ready: Observable<bool>,
    handle: Option<openraft::raft::WatchChangeHandle<TypeConfig>>,
}

impl RaftStateWatcherInner {
    fn recompute_ready(&mut self) {
        let new_ready = if self.is_single_node {
            self.leader.is_some_and(|n| n.0 == self.my_node_id)
        } else {
            self.leader.is_some() && self.has_applied_log
        };
        Observable::set_if_not_eq(&mut self.is_ready, new_ready);
    }
}

#[derive(Clone)]
pub struct RaftStateWatcher {
    inner: Arc<parking_lot::RwLock<RaftStateWatcherInner>>,
}

impl RaftStateWatcher {
    pub(super) fn new(my_node_id: NodeId) -> Self {
        let inner = Arc::new(parking_lot::RwLock::new(RaftStateWatcherInner {
            my_node_id,
            is_ready: Observable::new(false),
            has_applied_log: false,
            is_single_node: false,
            leader: None,
            handle: None,
        }));
        Self { inner }
    }

    pub(crate) fn record_first_applied_log(&self) {
        let mut inner = self.inner.write();
        if !inner.has_applied_log {
            tracing::debug!("first raft log applied to node");
        }
        inner.has_applied_log = true;
        inner.recompute_ready();
    }

    pub(super) async fn connect_raft(&mut self, raft: &Raft) {
        let inner_h = Arc::clone(&self.inner);
        let handle = raft.on_cluster_leader_change(move |_, (new_leader_id, _)| {
            let inner_h = Arc::clone(&inner_h);
            async move {
                let mut guard = inner_h.write();
                let new_leader = Some((new_leader_id.node_id, new_leader_id.term));
                if new_leader != guard.leader {
                    tracing::debug!(node_id=?new_leader_id.node_id, term=?new_leader_id.term, "leader has changed");
                }
                guard.leader = new_leader;
                guard.recompute_ready();
            }
        });
        let is_single_node = raft
            .with_raft_state(|s| s.membership_state.effective().nodes().count() == 1)
            .await
            .inspect_err(|err| {
                tracing::warn!(?err, "error determining if raft is in single-node mode")
            })
            .unwrap_or(false);
        let mut guard = self.inner.write();
        guard.handle = Some(handle);
        tracing::debug!(is_single_node, "connected to raft state log");
        guard.is_single_node = is_single_node;
        guard.recompute_ready();
    }

    pub(crate) async fn wait_for_up(&self) -> bool {
        let mut rx = {
            let guard = self.inner.read();
            Observable::subscribe(&guard.is_ready)
        };
        if rx.next_now() {
            tracing::debug!("node is already up");
            return true;
        }
        tracing::debug!("waiting for node to come up");
        loop {
            match rx.next().await {
                Some(true) => {
                    tracing::debug!("node has come up");
                    return true;
                }
                Some(false) => {}
                None => {
                    tracing::debug!("state monitor shut down");
                    return false;
                }
            }
        }
    }
}

pub async fn initialize_raft(
    cfg: &Configuration,
    app_state: AppState,
    time: Monotime,
    initialized: crate::Initialized,
) -> anyhow::Result<RaftState> {
    let snapshot_path = cfg.cluster.snapshot_path(cfg)?;

    super::serialized_state_machine::clear_old_snapshot_tempfiles_from(snapshot_path.as_path())
        .await?;

    let mut logs = super::DiomLogs::new(
        cfg.cluster.log_path(cfg)?,
        cfg.cluster.log_sync_interval_commits,
        cfg.cluster.log_sync_interval_duration.into(),
        cfg.cluster.log_sync_interval_auto,
        cfg.cluster.log_sync_mode,
        cfg.fsync_mode,
        app_state.shutdown_token.clone(),
    )
    .await
    .context("setting up log store")?;
    let id: NodeId = logs
        .get_node_id()
        .await
        .context("reading node ID from logs")?;
    logs.enable_metrics(LogMetrics::new(&app_state.meter, id))
        .await?;
    let config = openraft::Config {
        heartbeat_interval: cfg.cluster.heartbeat_interval.as_millis(),
        election_timeout_min: cfg.cluster.election_timeout_min.as_millis(),
        election_timeout_max: cfg.cluster.election_timeout_max.as_millis(),
        cluster_name: cfg.cluster.name.clone(),

        replication_lag_threshold: cfg.cluster.replication_lag_threshold,

        snapshot_policy: openraft::SnapshotPolicy::Never,

        install_snapshot_timeout: cfg.cluster.send_snapshot_timeout.as_millis(),

        broadcast_submitted_on_append: Some(cfg.cluster.broadcast_submitted_on_append),

        ..Default::default()
    };
    let config = Arc::new(config.validate().context("configuring openraft")?);
    let network_metrics = ClusterNetworkMetrics::new(&app_state.meter, id);
    let network = NetworkFactory::new(cfg, network_metrics)?;

    let db = app_state.namespace_state.both_dbs.persistent.clone();
    let edb = app_state.namespace_state.both_dbs.ephemeral.clone();

    let metrics = ClusterMetrics::new(&app_state.meter, id);

    let mut state_watcher = RaftStateWatcher::new(id);

    let state_machine = super::state_machine::Store::new(
        db,
        edb,
        snapshot_path,
        app_state.clone(),
        logs.clone(),
        id,
        time.clone(),
        app_state.shutdown_token.clone(),
        state_watcher.clone(),
    )
    .await?;
    let state_machine: StoreHandle = state_machine.into();

    let raft = Raft::new(id, config, network.clone(), logs, state_machine.clone())
        .await
        .context("initializing openraft")?;

    state_watcher.connect_raft(&raft).await;

    let openraft_metrics = OpenraftMetrics::new(&app_state.meter, id);
    raft.set_metrics_recorder(Some(Arc::new(openraft_metrics)))
        .await?;

    let (bgtx, bgrx) = tokio::sync::mpsc::channel(10);
    let handle = RaftState {
        raft,
        node_id: id,
        state_machine,
        network,
        background_channel: bgtx,
        time,
        cfg: cfg.clone(),
        metrics: metrics.clone(),
        state_watcher,
        shutdown_token: app_state.shutdown_token.clone(),
    };
    tokio::spawn({
        let handle = handle.clone();
        let cfg = cfg.clone();
        let initialized = initialized.clone();
        async move {
            if initialized.wait().await.is_err() {
                return;
            }
            if let Err(err) =
                super::background::run_background_jobs_on_leader(cfg.clone(), handle.clone()).await
            {
                tracing::error!(
                    ?err,
                    "raft administrative process died; shutting everything down"
                );
                handle.shutdown_token.cancel()
            }
        }
    });
    tokio::spawn({
        let handle = handle.clone();
        let cfg = cfg.clone();
        let initialized = initialized.clone();
        async move {
            if initialized.wait().await.is_err() {
                return;
            }
            if let Err(err) = super::background::run_background_jobs_on_all_nodes(
                cfg.clone(),
                handle.clone(),
                bgrx,
            )
            .await
            {
                tracing::error!(
                    ?err,
                    "raft administrative process died; shutting everything down"
                );
                handle.shutdown_token.cancel()
            }
        }
    });
    tokio::spawn({
        let handle = handle.clone();
        let initialized = initialized.clone();
        let my_node_id = handle.node_id;
        let token = diom_core::shutdown::graceful_shutting_down_token();
        async move {
            if initialized.wait().await.is_err() {
                // if we never initialized, it'd be pointless to do a leadership handoff
                return;
            }
            // wait until a graceful shutdown starts
            token.cancelled().await;
            tracing::trace!("graceful shutdown started, can I transfer leadership?");
            let other_node_id = match handle
                .raft
                .with_raft_state(move |f| {
                    if !f.server_state.is_leader() {
                        tracing::debug!("not a leader; doing nothing");
                        return None;
                    }
                    f.membership_state
                        .effective()
                        .nodes()
                        .find_map(|(node_id, _node)| {
                            if *node_id != my_node_id {
                                Some(*node_id)
                            } else {
                                None
                            }
                        })
                        .tap_none(|| {
                            tracing::debug!(
                                "no other node to hand off leadership to; this is a 1-node cluster right now"
                            )
                        })
                })
                .await
            {
                Ok(Some(other_node_id)) => other_node_id,
                Ok(None) => return,
                Err(err) => {
                    tracing::warn!(?err, "error looking up other peers at shutdown; ignoring");
                    return;
                }
            };
            tracing::info!(my_node_id = %handle.node_id, %other_node_id, "transferring leadership to other node at shutdown");
            handle
                .raft
                .trigger()
                .transfer_leader(other_node_id)
                .await
                .can_fail("transferring leadership to other node");
        }
    });
    Ok(handle)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use anyhow::Context;
    use diom_error::CanFailExt;
    use diom_proto::InternalClient;
    use fjall::Database;
    use openraft::testing::log::StoreBuilder;
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use crate::{AppState, cfg::ConfigurationInner};

    use super::{
        super::{
            logs::DiomLogs,
            state_machine::{Store, StoreHandle},
        },
        TypeConfig,
    };
    use crate::cfg::{Dir, FsyncMode};

    struct DiomStoreGuard {
        tempdir: Option<TempDir>,
        cancel: CancellationToken,
    }

    impl Drop for DiomStoreGuard {
        fn drop(&mut self) {
            self.cancel.cancel();
            // wait a beat for it to catch up since cancellation is async and we're sync
            std::thread::sleep(Duration::from_millis(10));
            if let Some(tempdir) = self.tempdir.take() {
                tempdir.close().can_fail("error cleaning up tempdir");
            }
        }
    }

    struct DiomStoreBuilder;

    impl DiomStoreBuilder {
        async fn setup() -> anyhow::Result<(DiomStoreGuard, DiomLogs, StoreHandle)> {
            let workdir = tempfile::tempdir()?;
            let log_path = workdir.path().to_path_buf().join("logs");
            let log_path = Dir::new(log_path)?;
            let token = CancellationToken::new();

            let mut logs = DiomLogs::new(
                log_path,
                1,
                Duration::from_secs(10),
                false,
                crate::cfg::SyncMode::Buffer,
                FsyncMode::default(),
                token.clone(),
            )
            .await?;
            let id = logs
                .get_node_id()
                .await
                .context("reading node ID from logs")?;

            let data_path = workdir.path().join("data");
            let e_data_path = workdir.path().join("edata");

            let snapshot_path = workdir.path().join("snapshots");
            let snapshot_path = Dir::new(snapshot_path)?;

            let mut cfg = ConfigurationInner::default();
            cfg.ephemeral_db.path = e_data_path.clone();
            cfg.persistent_db.path = data_path.clone();
            let cfg = cfg.into();

            let db = Database::builder(data_path).open()?;
            let edb = Database::builder(e_data_path).open()?;

            let time = diom_core::Monotime::initial();
            let _ = time.update_now();

            // FIXME: Should we be spawning an internal API server task here?
            let internal_client = InternalClient::useless_instance_for_tests();
            let app_state = AppState::new(cfg, time.clone(), internal_client, None);

            let store = Store::new(
                db,
                edb,
                snapshot_path,
                app_state,
                logs.clone(),
                1.into(),
                time,
                token.clone(),
                super::RaftStateWatcher::new(id),
            )
            .await?;

            let guard = DiomStoreGuard {
                tempdir: Some(workdir),
                cancel: token,
            };

            Ok((guard, logs, store.into()))
        }
    }

    impl StoreBuilder<TypeConfig, DiomLogs, StoreHandle, DiomStoreGuard> for DiomStoreBuilder {
        async fn build(
            &self,
        ) -> Result<(DiomStoreGuard, DiomLogs, StoreHandle), openraft::StorageError<TypeConfig>>
        {
            Ok(Self::setup().await.unwrap())
        }
    }

    #[tokio::test]
    async fn test_storage_openraft_slow() -> anyhow::Result<()> {
        openraft::testing::log::Suite::test_all(DiomStoreBuilder).await?;
        Ok(())
    }
}
