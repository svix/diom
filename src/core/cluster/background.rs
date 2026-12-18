use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use super::{
    LogId, NodeId,
    discovery::fetch_discover,
    handle::{BackgroundCommand, RaftState},
    network::build_client,
    operations::{RecordLogTimestampOperation, TickOperation},
    raft::TypeConfig,
};
use crate::{
    cfg::{Configuration, PeerAddr},
    core::cluster::operations::{AdvanceFeatureVersionOperation, SetClusterUuidOperation},
};
use anyhow::Context;
use diom_error::CanFailExt;
use diom_operations::{
    BackgroundError, BackgroundResult, OperationWriter, workers::BackgroundWorker,
};
use futures_util::TryFutureExt;
use openraft::error::{ClientWriteError, RaftError};
use tap::TapFallible;
use tokio::task::JoinSet;

trait CanBeForwardToLeader {
    fn is_forward_to_leader_err(&self) -> bool;
}

impl CanBeForwardToLeader for anyhow::Error {
    fn is_forward_to_leader_err(&self) -> bool {
        if let Some(raft_err) =
            self.downcast_ref::<RaftError<TypeConfig, ClientWriteError<TypeConfig>>>()
        {
            raft_err.forward_to_leader().is_some()
        } else {
            false
        }
    }
}

impl CanBeForwardToLeader for BackgroundError {
    fn is_forward_to_leader_err(&self) -> bool {
        matches!(self, Self::NotLeader)
    }
}

#[derive(Clone)]
struct RecordLogTimestamps {
    cfg: Configuration,
    handle: RaftState,
}

impl BackgroundWorker for RecordLogTimestamps {
    const NAME: &str = "record-log-timestamps";

    async fn run(self) -> BackgroundResult<()> {
        let mut ticker = tokio::time::interval(self.cfg.cluster.log_index_interval.into());
        loop {
            tracing::trace!("recording log timestamps");
            let op = RecordLogTimestampOperation {};
            self.handle.write_request(op).await?;
            ticker.tick().await;
        }
    }
}

#[derive(Clone)]
struct Tick {
    handle: RaftState,
}

impl Tick {
    const CHECK_INTERVAL: Duration = Duration::from_millis(50);
    const THRESHOLD: jiff::SignedDuration = jiff::SignedDuration::from_millis(250);
}

impl BackgroundWorker for Tick {
    const NAME: &str = "tick";

    async fn run(self) -> BackgroundResult<()> {
        let mut ticker = tokio::time::interval(Self::CHECK_INTERVAL);
        loop {
            let delta = self.handle.time.offset();
            if delta > Self::THRESHOLD {
                tracing::trace!("recording a no-op event");
                let op = TickOperation {};
                self.handle.write_request(op).await?;
            }
            ticker.tick().await;
        }
    }
}

// XXX: this background operation only exists because a bug caused some clusters
// to lose their cluster UUID around snapshots; this should be removed after it's had
// a chance to run on every live cluster
#[derive(Clone)]
struct RefreshClusterUuid {
    handle: RaftState,
}

impl RefreshClusterUuid {
    const INTERVAL: Duration = Duration::from_mins(5);
}

impl BackgroundWorker for RefreshClusterUuid {
    const NAME: &str = "refresh-cluster-uuid";

    async fn run(self) -> BackgroundResult<()> {
        let mut ticker = tokio::time::interval(Self::INTERVAL);
        loop {
            // tick on both branches, otherwise a node without a cluster id spins on this loop
            ticker.tick().await;
            if let Some(cluster_id) = self.handle.state_machine.cluster_id().await {
                tracing::debug!(%cluster_id, "refreshing cluster uuid");
                let op = SetClusterUuidOperation(cluster_id);
                self.handle.write_request(op).await?;
            } else {
                tracing::warn!("no cluster_id set, not refreshing");
            }
        }
    }
}

/// Leader-only worker that advances the cluster feature version once every voter's build supports a
/// higher one. It polls each voter's advertised range and advances to the highest version all voters
/// (and this node) support. If any voter cannot be reached, it does not advance.
#[derive(Clone)]
struct AdvanceFeatureVersion {
    handle: RaftState,
}

impl AdvanceFeatureVersion {
    async fn try_advance(&self, client: &reqwest::Client) -> anyhow::Result<()> {
        let current = self.handle.state_machine.feature_version().await;
        let my_node_id = self.handle.node_id;
        let voters: Vec<(NodeId, PeerAddr)> = self
            .handle
            .raft
            .with_raft_state(move |s| {
                let membership = s.membership_state.committed().membership();
                membership
                    .voter_ids()
                    .filter(|id| *id != my_node_id)
                    .filter_map(|id| {
                        let peer: PeerAddr = membership.get_node(&id)?.clone().try_into().ok()?;
                        Some((id, peer))
                    })
                    .collect()
            })
            .await?;

        // Our own build caps the target; every other voter must also support it, or we do not
        // advance. An unreachable voter aborts this round.
        let mut target = self.handle.cfg.cluster.supported_versions().max;
        for (node_id, peer) in voters {
            let response = fetch_discover(client, &peer)
                .await
                .with_context(|| format!("polling voter {node_id:?} for its supported versions"))?;
            target = target.min(response.supported_versions.max);
        }

        if target > current {
            tracing::info!(
                from = current,
                to = target,
                "all voters support a higher feature version; advancing"
            );
            self.handle
                .write_request(AdvanceFeatureVersionOperation(target))
                .await?;
        }
        Ok(())
    }
}

impl BackgroundWorker for AdvanceFeatureVersion {
    const NAME: &str = "advance-feature-version";

    async fn run(self) -> BackgroundResult<()> {
        let client = build_client(
            &self.handle.cfg,
            Some(self.handle.cfg.cluster.discovery_request_timeout.into()),
            true,
        )
        .map_err(|e| BackgroundError::Other(diom_error::Error::internal(e)))?;
        let interval = self.handle.cfg.cluster.feature_version_advance_interval;
        let mut ticker = tokio::time::interval(interval.into());
        loop {
            ticker.tick().await;
            if let Err(err) = self.try_advance(&client).await {
                tracing::warn!(?err, "feature-version advance check failed");
            }
        }
    }
}

struct BackgroundJobRunner {
    jobs: JoinSet<BackgroundResult<()>>,
    cfg: Configuration,
    handle: RaftState,
    spawned: bool,
}

impl BackgroundJobRunner {
    fn new(cfg: Configuration, handle: RaftState) -> Self {
        Self {
            jobs: JoinSet::new(),
            spawned: false,
            cfg,
            handle,
        }
    }

    fn spawn_job<J: BackgroundWorker + 'static>(&mut self, job: J) {
        self.jobs
            .spawn(async move { job.run_while_handling_panics().await });
    }

    async fn spawn_all(&mut self) {
        if self.spawned {
            return;
        }
        let cfg = self.cfg.clone();
        let handle = self.handle.clone();
        tracing::debug!("starting leader-only background jobs");
        self.spawn_job(RecordLogTimestamps {
            cfg: cfg.clone(),
            handle: handle.clone(),
        });
        self.spawn_job(Tick {
            handle: handle.clone(),
        });
        self.spawn_job(RefreshClusterUuid {
            handle: handle.clone(),
        });
        self.spawn_job(AdvanceFeatureVersion {
            handle: handle.clone(),
        });
        self.spawn_job(diom_kv::LeaderWorker::new(
            handle.state_machine.kv_store().await,
            handle.time.clone(),
            cfg.background_cleanup_interval.into(),
            handle.clone(),
        ));
        self.spawn_job(diom_cache::LeaderWorker::new(
            handle.state_machine.cache_store().await,
            handle.time.clone(),
            cfg.background_cleanup_interval.into(),
            handle.clone(),
        ));
        self.spawn_job(diom_idempotency::LeaderWorker::new(
            handle.state_machine.idempotency_store().await,
            handle.time.clone(),
            cfg.background_cleanup_interval.into(),
            handle.clone(),
        ));
        self.spawn_job(diom_msgs::svix_poller::LeaderWorker::<
            diom_core::svix_client::RealSvixAutoConfigClient,
            _,
        >::new(
            handle.state_machine.msgs_store().await,
            cfg.background_cleanup_interval.into(),
            handle.clone(),
            diom_msgs::svix_poller::SvixPollerConfig {
                max_concurrent_pollers: cfg.svix_poller_max_concurrency,
                max_task_duration: cfg.svix_poller_max_task_duration.into(),
            },
        ));
        self.spawn_job(diom_msgs::sink::LeaderWorker::new(
            handle.state_machine.msgs_store().await,
            cfg.background_cleanup_interval.into(),
            handle.clone(),
            diom_msgs::sink::SinkWorkerConfig {
                max_concurrent: cfg.sink_max_concurrency,
                max_task_duration: cfg.sink_max_task_duration.into(),
            },
        ));
        tracing::trace!("leader-only background jobs started");
        self.spawned = true;
    }

    async fn stop_all(&mut self) -> anyhow::Result<()> {
        if !self.spawned {
            return Ok(());
        }
        tracing::debug!("shutting down leader-only background jobs");
        self.jobs.abort_all();
        self.spawned = false;
        while let Some(job) = self.jobs.join_next().await {
            match job {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    if e.is_forward_to_leader_err() {
                        tracing::trace!("some worker died with forward-to-leader, who cares");
                    } else {
                        tracing::trace!(error=?e, "leader-only background job had an error");
                        return Err(e.into());
                    }
                }
                Err(e) if e.is_cancelled() => {}
                Err(e) => return Err(e.into()),
            }
        }
        tracing::trace!("leader-only background jobs stopped");
        Ok(())
    }

    async fn reconcile(&mut self, expected: bool) -> anyhow::Result<()> {
        if self.spawned == expected {
            return Ok(());
        }
        if expected {
            self.spawn_all().await;
            Ok(())
        } else {
            self.stop_all().await
        }
    }
}

#[derive(Debug, Copy, Clone)]
enum BackgroundJobLeaderMessage {
    StartBeingLeader,
    StopBeingLeader,
    Reconcile,
}

struct ReconcileDebouncer {
    debounce_waiting: Arc<AtomicBool>,
    tx: tokio::sync::mpsc::Sender<BackgroundJobLeaderMessage>,
}

impl ReconcileDebouncer {
    const DEBOUNCE_TIME: Duration = Duration::from_millis(100);

    fn new(tx: tokio::sync::mpsc::Sender<BackgroundJobLeaderMessage>) -> Self {
        Self {
            debounce_waiting: Arc::new(AtomicBool::new(false)),
            tx,
        }
    }

    fn debounce_reconcile(&self) {
        let debounce_waiting = Arc::clone(&self.debounce_waiting);
        let tx = self.tx.clone();

        if !debounce_waiting.load(Ordering::Acquire) {
            debounce_waiting.store(true, Ordering::Release);
            tokio::task::spawn(async move {
                tokio::time::sleep(Self::DEBOUNCE_TIME).await;
                debounce_waiting.store(false, Ordering::Release);
                let _ = tx.send(BackgroundJobLeaderMessage::Reconcile).await;
            });
        }
    }
}

pub(super) async fn run_background_jobs_on_leader(
    cfg: Configuration,
    handle: RaftState,
) -> anyhow::Result<()> {
    let mut runner = BackgroundJobRunner::new(cfg.clone(), handle.clone());
    let shutdown = handle.shutdown_token.clone();

    let (tx, mut rx) = tokio::sync::mpsc::channel(5);

    let watch_tx = tx.clone();
    let debounce = ReconcileDebouncer::new(tx.clone());

    let my_node_id = handle.node_id;

    tracing::debug!("initializing cluster leader change watcher");

    let mut watcher = handle
        .raft
        .on_cluster_leader_change(move |prev, (leader_id, _)| {
            let tx = watch_tx.clone();
            let old_leader_id = prev.map(|x| x.0.node_id);
            tracing::debug!(
                ?old_leader_id,
                new_leader_id = ?leader_id.node_id,
                "cluster leader changed"
            );
            let message = if leader_id.node_id == my_node_id {
                BackgroundJobLeaderMessage::StartBeingLeader
            } else {
                BackgroundJobLeaderMessage::StopBeingLeader
            };
            async move {
                tx.send(message)
                    .await
                    .can_fail("sending notification of leader change")
            }
        });

    tracing::debug!("checking for immediate leadership changes");

    // we might miss the first transition if it happens before our watch is started,
    // so once the watcher is registered, check once by hand
    handle
        .raft
        .with_raft_state(|state| state.server_state.is_leader())
        .map_err(|err| {
            tracing::error!(?err, "unable to determine server state");
            diom_error::Error::internal(err)
        })
        .and_then(|state| {
            let message = if state {
                BackgroundJobLeaderMessage::StartBeingLeader
            } else {
                BackgroundJobLeaderMessage::StopBeingLeader
            };
            tx.send(message).map_err(diom_error::Error::internal)
        })
        .await?;

    tracing::debug!("starting loop waiting to become leader");

    let mut should_be_running = false;

    while !shutdown.is_cancelled() {
        tokio::select! {
            message = rx.recv() => {
                tracing::debug!(?my_node_id, ?message, "receive message in leader background process");
                match message {
                    Some(BackgroundJobLeaderMessage::StartBeingLeader) => {
                        should_be_running = true;
                        debounce.debounce_reconcile();
                    }
                    Some(BackgroundJobLeaderMessage::StopBeingLeader) => {
                        should_be_running = false;
                        debounce.debounce_reconcile();
                    }
                    Some(BackgroundJobLeaderMessage::Reconcile) => {
                        runner.reconcile(should_be_running).await?;
                    }
                    None => {
                        tracing::warn!("leader detection died");
                        break;
                    }
                }
            },
            res = runner.jobs.join_next(), if !runner.jobs.is_empty() => {
                if let Some(res) = res {
                    tracing::debug!("a background job ended unexpectedly");
                    match res {
                        Ok(Ok(_)) => {},
                        Ok(Err(e)) => {
                            if e.is_forward_to_leader_err() {
                                tracing::debug!("failed a write because we are not the leader");
                                should_be_running = false;
                                // don't debounce this, because we just failed a write so we need to
                                // shut down right away
                                runner.stop_all().await?;
                            } else {
                                tracing::warn!(err=?e, "other error in background job; shutting down all background jobs");
                                runner.stop_all().await?;
                                return Err(e.into());
                            }
                        }
                        Err(e) => {
                            if !e.is_cancelled() {
                                tracing::warn!(err=?e, "other error in background job; shutting down all background jobs");
                                runner.stop_all().await?;
                                return Err(e.into());
                            }
                        }
                    }
                }
            },
            _ = shutdown.cancelled() => {
                tracing::debug!("shutting down");
                break
            }
        }
    }
    tracing::debug!("shutting down leader-change watcher");
    watcher.close().await;
    tracing::debug!("shutting down any remaining background jobs");
    runner.stop_all().await?;
    tracing::debug!("and we're outta here");
    Ok(())
}

enum PurgeBy {
    Time(Duration),
    Index(u64),
    Nothing,
}

async fn trigger_snapshot(
    handle: &RaftState,
    state: openraft::ServerState,
    purge_by: PurgeBy,
    committed: Option<LogId>,
) -> anyhow::Result<bool> {
    if committed.is_none() {
        tracing::warn!("refusing to snapshot without any committed logs");
        return Ok(false);
    }
    if state.is_learner() {
        tracing::warn!("refusing to snapshot a learner");
        return Ok(false);
    }
    if handle.state_machine.is_loading_snapshot() {
        tracing::warn!("refusing to snapshot while loading another snapshot");
        return Ok(false);
    }

    tracing::debug!("triggering background snapshot");
    if let Err(err) = handle.raft.trigger().snapshot().await {
        tracing::error!(?err, "error triggering background snapshot; ignoring");
        return Ok(false);
    }

    let offset_to_purge = match purge_by {
        PurgeBy::Time(duration) => {
            #[allow(clippy::disallowed_methods)]
            let then = jiff::Timestamp::now() - duration;
            handle
                .state_machine
                .log_id_before_time(then)
                .await
                .tap_err(|err| {
                    tracing::warn!(?err, "unable to find index for timestamp; not purging logs")
                })
                .ok()
                .flatten()
        }
        PurgeBy::Index(log_id) => Some(log_id),
        PurgeBy::Nothing => None,
    };

    if let Some(offset_to_purge) = offset_to_purge {
        tracing::debug!(offset_to_purge, "triggering purge of old logs");
        if let Err(err) = handle.raft.trigger().purge_log(offset_to_purge).await {
            tracing::error!(?err, "failed to purge old logs");
        }
    }

    Ok(true)
}

pub(super) async fn run_background_jobs_on_all_nodes(
    cfg: Configuration,
    handle: RaftState,
    mut receiver: tokio::sync::mpsc::Receiver<BackgroundCommand>,
) -> anyhow::Result<()> {
    tracing::debug!("starting all-node background jobs");

    let mut last_snapshot_time = std::time::Instant::now();
    let mut last_snapshot_index = handle
        .raft
        .with_raft_state(|st| st.local_committed().copied())
        .await?;
    let mut ticker = tokio::time::interval(cfg.cluster.minimum_snapshot_interval.into());
    let shutdown = handle.shutdown_token.clone();

    loop {
        let event = tokio::select! {
            event = receiver.recv() => {
                if event.is_some() {
                    event
                } else {
                    break;
                }
            },
            _ = ticker.tick() => None,
            _ = shutdown.cancelled() => break,
        };
        let (committed, state) = handle
            .raft
            .with_raft_state(|st| (st.local_committed().copied(), st.server_state))
            .await?;

        let delta = match (committed, last_snapshot_index) {
            (Some(a), Some(b)) => Some(a.index - b.index),
            (Some(a), None) => Some(a.index),
            _ => None,
        };
        let (should_snapshot, purge_by, responder) = if let Some(threshold) =
            cfg.cluster.snapshot_after_time
            && last_snapshot_time.elapsed() > threshold.as_duration()
        {
            (true, PurgeBy::Time(threshold.into()), None)
        } else if let Some(threshold) = cfg.cluster.snapshot_after_writes
            && let Some(delta) = delta
            && delta > (threshold as u64)
        {
            let purge_by = if let Some(idx) = last_snapshot_index {
                PurgeBy::Index(idx.index)
            } else {
                PurgeBy::Nothing
            };
            (true, purge_by, None)
        } else if let Some(BackgroundCommand::Snapshot(tx)) = event {
            (true, PurgeBy::Nothing, Some(tx))
        } else {
            (false, PurgeBy::Nothing, None)
        };

        if should_snapshot {
            if committed == last_snapshot_index && responder.is_none() {
                tracing::trace!("skipping background snapshot because nothing has changed");
                continue;
            }
            last_snapshot_time = std::time::Instant::now();
            last_snapshot_index = committed;
            // this timestamp is just for debugging so that users can see
            // when their request was actually processed
            #[allow(clippy::disallowed_methods)]
            let last_snapshot_timestamp = jiff::Timestamp::now();
            let payload = if trigger_snapshot(&handle, state, purge_by, committed).await?
                && let Some(index) = last_snapshot_index
            {
                Some((last_snapshot_timestamp, index))
            } else {
                None
            };
            if let Some(tx) = responder {
                tx.send(payload)
                    .can_fail("error sending response to snapshot request");
            }
        }
    }
    tracing::debug!("shutting down all-node background jobs");
    Ok(())
}
