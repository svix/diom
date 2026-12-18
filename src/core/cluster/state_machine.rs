use std::{
    io::{Seek, SeekFrom},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::{
    cfg::Dir,
    core::{
        cluster::raft::RaftStateWatcher,
        metrics::{DbMetrics, DbType},
    },
};
use anyhow::Context;
use diom_core::{Monotime, PersistableValue, task::spawn_blocking_in_current_span};
use diom_error::CanFailExt;
use diom_operations::FeatureVersion;
use fjall::{Database, Keyspace, KeyspaceCreateOptions, PersistMode};
use fjall_utils::{Databases, FjallFixedKey, ReadonlyKeyspace, StorageType};
use futures_util::{Stream, StreamExt};
use openraft::{EntryPayload, RaftSnapshotBuilder, storage::RaftStateMachine};
use parking_lot::RwLock;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tap::TapOptional;
use tokio::sync::RwLock as TokioRwLock;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    LogId, NodeId, handle::Response, logs::DiomLogs, raft::TypeConfig, serialized_state_machine,
};
use crate::AppState;

type StorageResult<T> = std::io::Result<T>;
type StoredMembership = openraft::type_config::alias::StoredMembershipOf<TypeConfig>;
type SnapshotMeta = openraft::type_config::alias::SnapshotMetaOf<TypeConfig>;
type Snapshot = openraft::type_config::alias::SnapshotOf<TypeConfig, StoredSnapshot>;
type EntryResponder = openraft::storage::EntryResponder<TypeConfig>;

#[derive(Debug, Clone, Default)]
struct TaskWatcher {
    inner: Arc<AtomicBool>,
}

impl TaskWatcher {
    fn start(&self) -> TaskGuard {
        self.inner.store(true, Ordering::Relaxed);
        TaskGuard {
            inner: Arc::clone(&self.inner),
        }
    }

    fn busy(&self) -> bool {
        self.inner.load(Ordering::Relaxed)
    }
}

struct TaskGuard {
    inner: Arc<AtomicBool>,
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.inner.store(false, Ordering::Relaxed);
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct LastSnapshot {
    meta: SnapshotMeta,
    path: PathBuf,
}

fn log_io_err(err: anyhow::Error) -> std::io::Error {
    tracing::warn!(%err, "unhandled I/O error");
    std::io::Error::other(err)
}

fn tempfile() -> tempfile::Builder<'static, 'static> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o600));
    }
    builder
}

#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    Hash,
    PersistableValue,
)]
#[serde(transparent)]
pub struct ClusterId(#[serde(with = "uuid::serde::simple")] Uuid);

impl std::fmt::Display for ClusterId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.simple().fmt(f)
    }
}

impl ClusterId {
    pub(super) fn generate() -> Self {
        Self(Uuid::new_v4())
    }
}

impl JsonSchema for ClusterId {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        String::schema_name()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        String::json_schema(generator)
    }
}

#[derive(Clone)]
pub struct StoreHandle {
    inner: Arc<TokioRwLock<Store>>,
    snapshot_loading: TaskWatcher,
    pub time: Monotime,
}

/// The actual meat of the database; a wrapper around fjall state
/// and any number of module states
pub struct Stores {
    pub databases: Databases,
    pub msgs_state: diom_msgs::State,
    pub kv_state: diom_kv::State,
    pub cache_state: diom_cache::State,
    pub idempotency_state: diom_idempotency::State,
    pub rate_limit_state: diom_rate_limit::State,
    pub auth_token_state: diom_auth_token::State,
    pub admin_auth_state: diom_admin_auth::State,
}

impl Stores {
    /// Replace the contents of both databases with a snapshot.
    pub(super) fn load_snapshot<F: std::io::Read + Seek>(
        &self,
        f: &mut F,
        fast_clear: bool,
    ) -> anyhow::Result<(Option<ClusterId>, FeatureVersion)> {
        let loaded = serialized_state_machine::load_from_file(&self.databases, f, fast_clear);
        // whatever modules cached describes the state that was just replaced, even when loading
        // failed halfway
        self.msgs_state.clear_caches();
        loaded
    }
}

impl From<Store> for StoreHandle {
    fn from(value: Store) -> Self {
        let time = value.time.clone();
        Self {
            snapshot_loading: value.snapshot_loading.clone(),
            inner: Arc::new(TokioRwLock::new(value)),
            time,
        }
    }
}

/// The raft store; has to encapsulate all stored state
pub struct Store {
    pub(super) state: AppState,
    // This is wrapped an an RwLock (even though the StoreHandle has its own RwLock)
    // because it gets sent to `spawn_blocking` invocations all over the place,
    // and it's possible that we could get snapshot-unsafe behavior if one of them outlived
    // the lock on the outer structure, so we only actually lock it later; the lock should
    // almost never be contended unless we're dropping futures.
    //
    // The only thing that gets a write lock to it is taking and applying a snapshot; everything
    // else only needs a read lock.
    stores: Arc<RwLock<Stores>>,
    snapshot_directory: PathBuf,
    meta_keyspace: Keyspace,
    readonly_meta_keyspace: ReadonlyKeyspace,
    has_applied_logs: bool,
    last_applied_log_id: Option<LogId>,
    last_membership: StoredMembership,
    last_snapshot: Arc<RwLock<Option<LastSnapshot>>>,
    cluster_id: Option<ClusterId>,
    feature_version: FeatureVersion,
    pub(super) time: Monotime,
    pub(super) logs: DiomLogs,
    metrics: DbMetrics,
    persist_mode: PersistMode,
    snapshot_loading: TaskWatcher,
    cancellation_token: CancellationToken,
    state_watcher: RaftStateWatcher,
}

pub(super) const METADATA_KEYSPACE: &str = "_raft_metadata";

static LAST_APPLIED_LOG_ID: FjallFixedKey<LogId> = FjallFixedKey::new("last_applied_log_id");
static LAST_SNAPSHOT: FjallFixedKey<LastSnapshot> = FjallFixedKey::new("last_snapshot");
static LAST_MEMBERSHIP: FjallFixedKey<StoredMembership> = FjallFixedKey::new("last_membership");
static CLUSTER_UUID: FjallFixedKey<ClusterId> = FjallFixedKey::new("cluster_uuid");
static FEATURE_VERSION: FjallFixedKey<FeatureVersion> = FjallFixedKey::new("feature_version");

type SnapshotTarget = (StorageType, Database, fjall::Snapshot, Vec<String>);

impl Store {
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        persistent_db: Database,
        ephemeral_db: Database,
        snapshot_directory: Dir,
        app_state: AppState,
        logs: DiomLogs,
        node_id: NodeId,
        time: Monotime,
        cancellation_token: CancellationToken,
        state_watcher: RaftStateWatcher,
    ) -> anyhow::Result<Self> {
        let meta_keyspace =
            persistent_db.keyspace(METADATA_KEYSPACE, KeyspaceCreateOptions::default)?;

        let databases = Databases::new(persistent_db.clone(), ephemeral_db);

        let stores = Stores {
            databases: databases.clone(),
            msgs_state: diom_msgs::State::init(
                persistent_db.clone(),
                app_state.topic_publish_notifier.clone(),
                &app_state.meter,
            )
            .context("initializing msgs state")?,
            kv_state: diom_kv::State::init(databases.clone()).context("initializing kv state")?,
            cache_state: diom_cache::State::init(databases.clone())
                .context("initializing cache state")?,
            idempotency_state: diom_idempotency::State::init(databases.clone())
                .context("initializing idempotency state")?,
            rate_limit_state: diom_rate_limit::State::init(databases.clone())
                .context("initializing rate limit state")?,
            auth_token_state: diom_auth_token::State::init(databases.clone())
                .context("initializing auth token state")?,
            admin_auth_state: diom_admin_auth::State::init(databases.clone())
                .context("initializing admin auth state")?,
        };

        if let Some(timestamp) = logs.get_last_timestamp().await? {
            // if we've ever committed anything, make sure we don't rewind time on restarting
            time.update_from_other(timestamp);
        }

        anyhow::ensure!(
            !logs.is_poisoned().await?,
            "this node was previously removed from a cluster and must be erased before it can be re-added"
        );

        let metrics = DbMetrics::new(&app_state.meter, node_id);

        let persist_mode = app_state
            .cfg
            .sync_mode
            .into_persist_mode(app_state.cfg.fsync_mode);

        let mut this = Self {
            stores: Arc::new(RwLock::new(stores)),
            state: app_state,
            snapshot_directory: snapshot_directory.as_path().canonicalize()?,
            readonly_meta_keyspace: ReadonlyKeyspace::from(meta_keyspace.clone()),
            meta_keyspace,
            last_snapshot: Arc::new(RwLock::new(None)),
            has_applied_logs: false,
            last_applied_log_id: None,
            last_membership: Default::default(),
            cluster_id: None,
            feature_version: 0,
            time,
            logs,
            metrics,
            persist_mode,
            snapshot_loading: TaskWatcher::default(),
            cancellation_token,
            state_watcher,
        };
        this.load_information().await?;
        let supported_max = this.state.cfg.cluster.supported_versions().max;
        if this.feature_version > supported_max {
            anyhow::bail!(
                "committed cluster feature version {committed} exceeds this node's supported maximum {supported_max}. \
                 The node's maximum comes from the build's compiled-in max, or by the supported_feature_version_max config, whichever is lower. \
                 Run a build whose supported maximum is at least {committed}, or raise that cap, otherwise remove \
                 and resync this node",
                committed = this.feature_version,
            );
        }
        this.start_metrics();
        Ok(this)
    }

    pub fn cluster_id(&self) -> Option<&ClusterId> {
        self.cluster_id.as_ref()
    }

    /// The feature version this cluster has advanced to. Gates whether new columns and operations are
    /// emitted. Only ever increases (see `set_feature_version`).
    pub fn feature_version(&self) -> FeatureVersion {
        self.feature_version
    }

    pub fn db_handle(&self) -> parking_lot::ArcRwLockReadGuard<parking_lot::RawRwLock, Stores> {
        self.stores.read_arc()
    }

    fn record_snapshot_metrics(
        metrics: &DbMetrics,
        snapshot_directory: &Path,
    ) -> anyhow::Result<()> {
        let mut count = 0;
        let mut bytes = 0;
        for item in fs_err::read_dir(snapshot_directory)? {
            // TOCTOU: the item might not be there any more, so ignore any
            let Ok(metadata) = item.and_then(|i| i.metadata()) else {
                continue;
            };
            count += 1;
            bytes += metadata.len();
        }
        metrics.record_snapshot_total(count, bytes);
        Ok(())
    }

    /// Run a background task to collect metrics from the database
    fn start_metrics(&self) {
        let stores = Arc::clone(&self.stores);
        let metrics = self.metrics.clone();
        let snapshot_directory = self.snapshot_directory.clone();
        let shutdown = self.cancellation_token.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(10));
            let mut last_fetched_size = std::time::Instant::now();

            while shutdown.run_until_cancelled(ticker.tick()).await.is_some() {
                let should_fetch_size = last_fetched_size.elapsed() > Duration::from_secs(120);

                spawn_blocking_in_current_span({
                    let stores = Arc::clone(&stores);
                    let metrics = metrics.clone();
                    let snapshot_directory = snapshot_directory.clone();
                    move || {
                        let guard = stores.read();
                        metrics
                            .record_db(
                                DbType::Persistent,
                                &guard.databases.persistent,
                                should_fetch_size,
                            )
                            .warn_on_fail("error fetching persistent DB metrics");
                        metrics
                            .record_db(
                                DbType::Ephemeral,
                                &guard.databases.ephemeral,
                                should_fetch_size,
                            )
                            .warn_on_fail("error fetching ephemeral DB metrics");
                        Self::record_snapshot_metrics(&metrics, &snapshot_directory)
                            .warn_on_fail("error fetching snapshot metrics");
                    }
                })
                .await
                .expect("Failed joining blocking task");

                if should_fetch_size {
                    last_fetched_size = std::time::Instant::now();
                }
            }
        });
    }

    pub(super) async fn set_cluster_id(&mut self, id: ClusterId) -> anyhow::Result<()> {
        let keyspace = self.meta_keyspace.clone();
        let handle = self.stores.clone();
        if let Some(existing_id) = self.cluster_id
            && id != existing_id
        {
            tracing::warn!(%existing_id, new_id=%id, "updating cluster_id; this might cause odd issues");
        }
        spawn_blocking_in_current_span(move || -> anyhow::Result<()> {
            let mut tx = handle
                .read()
                .databases
                .persistent
                .batch()
                .durability(Some(PersistMode::SyncAll));
            CLUSTER_UUID.store_tx(&mut tx, &keyspace, &id)?;
            tx.commit()?;
            Ok(())
        })
        .await??;
        self.cluster_id = Some(id);
        Ok(())
    }

    pub(super) fn supports_feature_version(&self, version: FeatureVersion) -> bool {
        version <= self.state.cfg.cluster.supported_versions().max
    }

    fn start_shut_down_if_feature_version_unsupported(&self, version: FeatureVersion) {
        if self.supports_feature_version(version) {
            return;
        }
        tracing::error!(
            feature_version = version,
            supported_max = self.state.cfg.cluster.supported_versions().max,
            "committed feature version exceeds this build's supported range; shutting down"
        );
        self.cancellation_token.cancel();
    }

    /// Advances the feature version to `version` if it is higher than the current one. Monotonic, so
    /// it never lowers the version. Persisted like `cluster_id`.
    pub(super) async fn set_feature_version(
        &mut self,
        version: FeatureVersion,
    ) -> anyhow::Result<()> {
        if version <= self.feature_version {
            return Ok(());
        }
        let keyspace = self.meta_keyspace.clone();
        let handle = self.stores.clone();
        spawn_blocking_in_current_span(move || -> anyhow::Result<()> {
            let mut tx = handle
                .read()
                .databases
                .persistent
                .batch()
                .durability(Some(PersistMode::SyncAll));
            FEATURE_VERSION.store_tx(&mut tx, &keyspace, &version)?;
            tx.commit()?;
            Ok(())
        })
        .await??;
        tracing::info!(
            from = self.feature_version,
            to = version,
            "advanced cluster feature version"
        );
        self.feature_version = version;
        self.start_shut_down_if_feature_version_unsupported(version);
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    async fn load_information(&mut self) -> anyhow::Result<()> {
        let keyspace = self.readonly_meta_keyspace.clone();

        let (last_applied_log_id, last_membership, last_snapshot, cluster_id, feature_version) =
            spawn_blocking_in_current_span(move || -> anyhow::Result<_> {
                let last_applied_log_id = LAST_APPLIED_LOG_ID.get(&keyspace)?;
                let last_membership = LAST_MEMBERSHIP
                    .get(&keyspace)?
                    .tap_none(|| tracing::trace!("found no last membership in the database!"))
                    .unwrap_or_default();
                let last_snapshot = LAST_SNAPSHOT.get(&keyspace)?;
                let cluster_id = CLUSTER_UUID.get(&keyspace)?;
                let feature_version = FEATURE_VERSION.get(&keyspace)?.unwrap_or(0);

                Ok((
                    last_applied_log_id,
                    last_membership,
                    last_snapshot,
                    cluster_id,
                    feature_version,
                ))
            })
            .await??;
        self.last_applied_log_id = last_applied_log_id;
        self.last_membership = last_membership;
        self.cluster_id = cluster_id;
        self.feature_version = feature_version;
        if let Some(cluster_id) = &cluster_id {
            tracing::info!(%cluster_id, "starting up with existing cluster membership");
        }
        *self.last_snapshot.write() = last_snapshot;
        Ok(())
    }

    async fn set_last_snapshot_(
        &mut self,
        meta: SnapshotMeta,
        snapshot_path: PathBuf,
    ) -> anyhow::Result<()> {
        let handle = self.stores.clone();
        let keyspace = self.meta_keyspace.clone();
        let data = LastSnapshot {
            meta,
            path: snapshot_path.clone(),
        };
        tracing::trace!(last_snapshot = ?data, "setting last_snapshot");
        let data = spawn_blocking_in_current_span(move || -> anyhow::Result<LastSnapshot> {
            let mut tx = handle
                .read()
                .databases
                .persistent
                .batch()
                .durability(Some(PersistMode::SyncAll));
            LAST_SNAPSHOT.store_tx(&mut tx, &keyspace, &data)?;
            tx.commit()?;
            Ok(data)
        })
        .await??;
        *self.last_snapshot.write() = Some(data);
        self.delete_unused_snapshots(&snapshot_path)
            .await
            .context("cleaning up snapshots after setting new snapshot")?;
        Ok(())
    }

    async fn record_ids_(&mut self) -> anyhow::Result<()> {
        tracing::trace!(
            last_applied_log_id = ?self.last_applied_log_id,
            last_membership = ?self.last_membership,
            "storing id values",
        );
        let handle = self.stores.clone();
        let meta_keyspace = self.meta_keyspace.clone();
        let last_applied_log_id = self.last_applied_log_id;
        let last_membership = self.last_membership.clone();
        let persist_mode = self.persist_mode;
        spawn_blocking_in_current_span(move || {
            let mut tx = handle
                .read()
                .databases
                .persistent
                .batch()
                .durability(Some(persist_mode));
            if let Some(log_id) = &last_applied_log_id {
                LAST_APPLIED_LOG_ID.store_tx(&mut tx, &meta_keyspace, log_id)?;
            } else {
                LAST_APPLIED_LOG_ID.remove_tx(&mut tx, &meta_keyspace)?;
            }
            LAST_MEMBERSHIP.store_tx(&mut tx, &meta_keyspace, &last_membership)?;
            tx.commit()?;
            Ok(())
        })
        .await?
    }

    async fn delete_unused_snapshots(&self, keep_path: &Path) -> anyhow::Result<()> {
        tracing::debug!("cleaning up unused snapshots");
        let last_file_name = {
            let handle = self.last_snapshot.read();
            handle
                .as_ref()
                .and_then(|s| s.path.file_name())
                .map(|s| s.to_owned())
        };
        let snapshot_directory = self.snapshot_directory.clone();
        let keep_path = keep_path.to_owned();
        spawn_blocking_in_current_span(move || -> anyhow::Result<()> {
            for dent in std::fs::read_dir(&snapshot_directory)? {
                let dent = dent?;
                if let Some(preserve_path) = keep_path.file_name() {
                    if dent.file_name() == preserve_path {
                        tracing::trace!(filename = ?dent.file_name(), "preserving used snapshot");
                        continue;
                    }
                } else {
                    tracing::warn!(path=?keep_path, "very weird snapshot path");
                }
                if let Some(preserve_name) = &last_file_name
                    && dent.file_name() == *preserve_name
                {
                    tracing::trace!(filename = ?dent.file_name(), "preserving last_snapshot");
                    continue;
                }
                if !dent.file_name().as_encoded_bytes().starts_with(b"diom-") {
                    tracing::trace!(filename = ?dent.file_name(), "ignoring non-snapshot file");
                    continue;
                }
                tracing::debug!(filename = ?dent.file_name(), "deleting unused snapshot");
                std::fs::remove_file(dent.path())?;
            }
            Ok(())
        })
        .await?
    }

    async fn install_snapshot_(
        &mut self,
        meta: &SnapshotMeta,
        mut snapshot: StoredSnapshot,
    ) -> anyhow::Result<()> {
        let _guard = self.snapshot_loading.start();
        tracing::info!(
            last_log_id = meta.last_log_id.map(tracing::field::display),
            "starting snapshot installation"
        );
        if !snapshot.is_final {
            snapshot.persist(meta, &self.snapshot_directory)?;
        }
        let mut f = snapshot.file.try_clone_std().await?;
        f.seek(SeekFrom::Start(0))?;
        let fast_clear = self.state.cfg.fast_clear;
        let (cluster_id, feature_version) = spawn_blocking_in_current_span({
            let handle = self.stores.clone();
            move || -> anyhow::Result<_> { handle.write().load_snapshot(&mut f, fast_clear) }
        })
        .await??;
        // do not call .load_information() here, because we don't include the raft metadata keyspace
        // in the snapshot; instead, we need to load the individual fields from the metadata.

        tracing::debug!("loading metadata after snapshot installation");

        // load the cluster ID
        if let Some(new_cluster_id) = cluster_id {
            if let Some(existing_cluster_id) = self.cluster_id {
                if new_cluster_id != existing_cluster_id {
                    tracing::error!(%existing_cluster_id, %new_cluster_id, "cluster_id has changed! switching clusters is not supported!");
                }
            } else {
                tracing::info!(%new_cluster_id, "discovered cluster_id from snapshot");
                self.set_cluster_id(new_cluster_id).await?;
            }
        }
        // adopt the feature version from the snapshot
        self.set_feature_version(feature_version).await?;
        // overwrite any last_log_id and membership in the snapshot with the ones the leader told us
        self.last_applied_log_id = meta.last_log_id;
        self.last_membership = meta.last_membership.clone();
        // save the last_applied_log_id and last_membership to the metadata keyspace
        self.record_ids_().await?;
        // clean up the snapshot directory
        self.set_last_snapshot_(meta.clone(), snapshot.path.clone())
            .await?;
        Ok(())
    }

    #[tracing::instrument(skip_all, fields(num_entries))]
    async fn apply_<S>(&mut self, mut entries: S) -> anyhow::Result<()>
    where
        S: Stream<Item = std::io::Result<EntryResponder>> + Unpin + Send,
    {
        let mut changed_log_id = false;
        let mut changed_membership = false;
        let mut num_entries = 0;
        let start = std::time::Instant::now();
        let context = super::applier::ApplyContext::new(self);

        let mut touched_ephemeral = false;
        let mut touched_persistent = false;
        let mut first_log = false;

        while let Some(entry) = entries.next().await {
            let (item, responder) = entry?;

            first_log |= !self.has_applied_logs;
            self.has_applied_logs = true;
            self.last_applied_log_id = Some(item.log_id);
            changed_log_id = true;

            let reply = match item.payload {
                EntryPayload::Blank => {
                    tracing::trace!("heartbeat");
                    Response::Blank
                }
                EntryPayload::Normal(req) => {
                    tracing::trace!(log_id = ?item.log_id, request=%req, "applying user request");

                    if req.inner.affects_persistent() {
                        touched_persistent = true;
                    }
                    if req.inner.affects_ephemeral() {
                        touched_ephemeral = true;
                    }

                    super::applier::apply_request(&context, req, self, item.log_id)
                        .await
                        .map_err(|err| {
                            tracing::error!(?err, "failed to apply raft log");
                            std::io::Error::other(err)
                        })?
                }
                EntryPayload::Membership(last_membership) => {
                    tracing::trace!("changing cluster membership");
                    self.last_membership =
                        StoredMembership::new(Some(item.log_id), last_membership);
                    changed_membership = true;
                    Response::Blank
                }
            };
            if let Some(responder) = responder {
                responder.send(reply);
            }
            num_entries += 1;
        }
        tracing::Span::current().record("num_entries", num_entries);
        tracing::trace!(num_entries, "applied some entries");
        if changed_log_id || changed_membership {
            self.record_ids_().await.context("recording updated IDs")?;
        }
        if touched_persistent {
            context
                .stores
                .databases
                .persistent
                .persist(self.persist_mode)?;
        }
        if touched_ephemeral {
            context
                .stores
                .databases
                .ephemeral
                .persist(self.persist_mode)?;
        }
        if first_log {
            self.state_watcher.record_first_applied_log();
        }
        self.metrics.record_apply(start.elapsed());
        Ok(())
    }

    async fn begin_receiving_snapshot_(&mut self) -> anyhow::Result<StoredSnapshot> {
        let tempfile = tempfile().tempfile_in(&self.snapshot_directory)?;
        let (f, path) = tempfile.keep()?;
        tracing::info!(?path, "starting receive of a new snapshot");
        let f = diom_core::fs::File::from_std(f);
        Ok(StoredSnapshot {
            path,
            file: f,
            is_final: false,
        })
    }

    #[tracing::instrument(skip_all)]
    async fn get_current_snapshot_(&mut self) -> anyhow::Result<Option<Snapshot>> {
        // clone to avoid holding a lock over an await point
        let last_snapshot = self.last_snapshot.read().clone();
        if let Some(last_snapshot) = last_snapshot {
            tracing::trace!(?last_snapshot, "found last_snapshot");
            let f = diom_core::fs::File::open(&last_snapshot.path)
                .await
                .context("failed to open snapshot")?;
            Ok(Some(Snapshot {
                meta: last_snapshot.meta.clone(),
                snapshot: StoredSnapshot {
                    file: f,
                    path: last_snapshot.path.clone(),
                    is_final: true,
                },
            }))
        } else {
            tracing::trace!("found no last_snapshot");
            Ok(None)
        }
    }

    async fn snapshot_phase_1(
        &mut self,
    ) -> anyhow::Result<(
        SnapshotMeta,
        Vec<SnapshotTarget>,
        Option<ClusterId>,
        FeatureVersion,
    )> {
        let last_log_id = self.last_applied_log_id;
        let last_membership = self.last_membership.clone();

        let meta = SnapshotMeta {
            last_log_id,
            last_membership,
        };

        let handle = self.stores.clone();

        fn list_keyspaces(db: &Database) -> Vec<String> {
            db.list_keyspace_names()
                .into_iter()
                .map(|s| s.to_string())
                .filter(|s| s != METADATA_KEYSPACE)
                .collect()
        }

        let targets = spawn_blocking_in_current_span(move || {
            // this is the only time we lock the underlying databases,
            // and it should just be for the duration of a fjall snapshot
            let store = handle.write();
            let dbs = &store.databases;

            vec![
                (
                    StorageType::Persistent,
                    dbs.persistent.clone(),
                    dbs.persistent.snapshot(),
                    list_keyspaces(&dbs.persistent),
                ),
                (
                    StorageType::Ephemeral,
                    dbs.ephemeral.clone(),
                    dbs.ephemeral.snapshot(),
                    list_keyspaces(&dbs.ephemeral),
                ),
            ]
        })
        .await
        .context("failed to generate snapshot targets")?;

        Ok((meta, targets, self.cluster_id, self.feature_version))
    }
}

// Wrapper around a snapshot that has been written to disk and has both a filename
// and a concrete File
pub struct StoredSnapshot {
    file: diom_core::fs::File,
    path: PathBuf,
    is_final: bool,
}

impl Drop for StoredSnapshot {
    fn drop(&mut self) {
        if !self.is_final
            && let Err(err) = std::fs::remove_file(&self.path)
        {
            tracing::warn!(?err, "error unlinking in-progress snapshot");
        }
    }
}

impl std::fmt::Debug for StoredSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "StoredSnapshot {{ path: {:?}, final: {:?} }}",
            self.path, self.is_final
        )
    }
}

impl tokio::io::AsyncWrite for StoredSnapshot {
    fn is_write_vectored(&self) -> bool {
        self.file.is_write_vectored()
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.file).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.file).poll_shutdown(cx)
    }

    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        Pin::new(&mut self.file).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<std::io::Result<usize>> {
        Pin::new(&mut self.file).poll_write_vectored(cx, bufs)
    }
}

impl tokio::io::AsyncRead for StoredSnapshot {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.file).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncSeek for StoredSnapshot {
    fn poll_complete(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<u64>> {
        Pin::new(&mut self.file).poll_complete(cx)
    }

    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> std::io::Result<()> {
        Pin::new(&mut self.file).start_seek(position)
    }
}

impl StoredSnapshot {
    fn final_file_name(metadata: &SnapshotMeta) -> String {
        let uuid = Uuid::now_v7().simple();
        if let Some(log_id) = metadata.last_log_id {
            format!("diom-{}-{}-{uuid}", log_id.leader_id.term, log_id.index)
        } else {
            format!("diom-x-x-{uuid}")
        }
    }

    async fn new(
        metadata: &SnapshotMeta,
        directory: &Path,
        targets: Vec<(StorageType, Database, fjall::Snapshot, Vec<String>)>,
        cluster_id: Option<ClusterId>,
        feature_version: FeatureVersion,
    ) -> anyhow::Result<Self> {
        let file_name = Self::final_file_name(metadata);
        let path = directory.join(file_name);
        let directory = directory.to_owned();
        let path_c = path.clone();
        let file = spawn_blocking_in_current_span(move || -> anyhow::Result<std::fs::File> {
            let mut tf = tempfile().tempfile_in(directory)?;
            tracing::debug!(
                final_path = %path_c.display(),
                temp_path = %tf.path().display(),
                "writing snapshot",
            );
            serialized_state_machine::serialize_to_file(
                targets,
                cluster_id,
                feature_version,
                tf.as_file_mut(),
            )?;
            tf.as_file_mut().sync_all()?;
            let mut f = tf.persist_noclobber(path_c)?;
            f.seek(SeekFrom::Start(0))?;
            Ok(f)
        })
        .await??;
        let file = diom_core::fs::File::from_std(file);
        Ok(Self {
            file,
            path,
            is_final: true,
        })
    }

    fn persist(&mut self, metadata: &SnapshotMeta, directory: &Path) -> anyhow::Result<()> {
        if self.is_final {
            anyhow::bail!("cannot persist a final snapshot");
        }
        let file_name = Self::final_file_name(metadata);
        let path = directory.join(file_name);
        tracing::debug!(
            current_path = %self.path.display(),
            target_path = %path.display(),
            "persisting incoming snapshot"
        );
        std::fs::rename(&self.path, &path).context("renaming snapshot into place")?;
        self.path = path;
        self.is_final = true;
        Ok(())
    }
}

pub struct StoreSnapshotHandle {
    // a handle to the actual StoreHandle
    inner: Arc<TokioRwLock<Store>>,
    // keep our own references to these (cheaply-copyable) items
    metrics: DbMetrics,
    snapshot_directory: PathBuf,
}

impl RaftSnapshotBuilder<TypeConfig> for StoreSnapshotHandle {
    type SnapshotData = StoredSnapshot;

    async fn build_snapshot(&mut self) -> StorageResult<Snapshot> {
        self.build_snapshot_().await.map_err(log_io_err)
    }
}

impl StoreSnapshotHandle {
    async fn build_snapshot_(&mut self) -> anyhow::Result<Snapshot> {
        let start = std::time::Instant::now();

        // lock the underlying store while we pull out some fields atomically
        let (meta, targets, cluster_id, feature_version) = {
            let mut guard = self.inner.write().await;
            guard.snapshot_phase_1().await
        }?;

        let snapshot = StoredSnapshot::new(
            &meta,
            &self.snapshot_directory,
            targets,
            cluster_id,
            feature_version,
        )
        .await
        .context("failed to build snapshot")?;

        let path = snapshot.path.clone();

        let size = spawn_blocking_in_current_span({
            let path = path.clone();
            move || std::fs::metadata(path)
        })
        .await?
        .context("getting size of snapshot")?
        .len();

        let runtime = start.elapsed();
        let path = snapshot.path.clone();

        tracing::debug!(
            ?path,
            last_log_id = meta.last_log_id().map(tracing::field::display),
            size,
            ?runtime,
            "finished generating a snapshot"
        );

        self.metrics.record_snapshot(size, runtime);

        // set the last_snapshot_ field with a write lock to serialize
        self.inner
            .write()
            .await
            .set_last_snapshot_(meta.clone(), path)
            .await
            .context("failed to set last snapshot")
            .map_err(log_io_err)?;

        Ok(Snapshot { meta, snapshot })
    }
}

impl RaftStateMachine<TypeConfig> for StoreHandle {
    type SnapshotBuilder = StoreSnapshotHandle;
    type SnapshotData = StoredSnapshot;

    async fn applied_state(&mut self) -> StorageResult<(Option<LogId>, StoredMembership)> {
        let this = self.inner.read().await;
        Ok((this.last_applied_log_id, this.last_membership.clone()))
    }

    async fn apply<S>(&mut self, entries: S) -> std::io::Result<()>
    where
        S: Stream<Item = std::io::Result<EntryResponder>> + Unpin + Send,
    {
        self.inner
            .write()
            .await
            .apply_(entries)
            .await
            .map_err(log_io_err)
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        // briefly lock
        let (metrics, snapshot_directory) = {
            let guard = self.inner.read().await;
            (guard.metrics.clone(), guard.snapshot_directory.clone())
        };

        StoreSnapshotHandle {
            inner: self.inner.clone(),
            metrics,
            snapshot_directory,
        }
    }

    #[tracing::instrument(skip_all)]
    async fn get_current_snapshot(&mut self) -> StorageResult<Option<Snapshot>> {
        self.inner
            .write()
            .await
            .get_current_snapshot_()
            .await
            .map_err(log_io_err)
    }

    #[tracing::instrument(skip_all)]
    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMeta,
        snapshot: StoredSnapshot,
    ) -> StorageResult<()> {
        let mut this = self.inner.write().await;
        this.install_snapshot_(meta, snapshot)
            .await
            .map_err(log_io_err)
    }
}

impl openraft_legacy::network_v1::SnapshotReceiverFactory<TypeConfig> for StoreHandle {
    type SnapshotReceiver = StoredSnapshot;

    async fn begin_receiving_snapshot(&mut self) -> StorageResult<Self::SnapshotData> {
        self.inner
            .write()
            .await
            .begin_receiving_snapshot_()
            .await
            .map_err(log_io_err)
    }
}

impl StoreHandle {
    pub async fn cluster_id(&self) -> Option<ClusterId> {
        self.inner.read().await.cluster_id().copied()
    }

    pub async fn feature_version(&self) -> FeatureVersion {
        self.inner.read().await.feature_version()
    }

    pub async fn log_id_before_time(
        &self,
        timestamp: jiff::Timestamp,
    ) -> anyhow::Result<Option<u64>> {
        self.inner
            .read()
            .await
            .logs
            .log_index_before(timestamp)
            .await
    }

    pub fn now(&self) -> jiff::Timestamp {
        self.time.update_now()
    }

    /// The databases the state machine applies to.
    #[cfg(test)]
    pub(crate) async fn databases(&self) -> Databases {
        self.inner.read().await.stores.read().databases.clone()
    }

    pub(crate) async fn msgs_store(&self) -> diom_msgs::State {
        self.inner.read().await.stores.read().msgs_state.clone()
    }

    #[allow(unused)]
    pub(crate) async fn kv_store(&self) -> diom_kv::State {
        self.inner.read().await.stores.read().kv_state.clone()
    }

    #[allow(unused)]
    pub(crate) async fn cache_store(&self) -> diom_cache::State {
        self.inner.read().await.stores.read().cache_state.clone()
    }

    #[allow(unused)]
    pub(crate) async fn idempotency_store(&self) -> diom_idempotency::State {
        self.inner
            .read()
            .await
            .stores
            .read()
            .idempotency_state
            .clone()
    }

    pub(crate) async fn rate_limit_store(&self) -> diom_rate_limit::State {
        self.inner
            .read()
            .await
            .stores
            .read()
            .rate_limit_state
            .clone()
    }

    pub(crate) async fn auth_token_store(&self) -> diom_auth_token::State {
        self.inner
            .read()
            .await
            .stores
            .read()
            .auth_token_state
            .clone()
    }

    pub(crate) async fn admin_auth_store(&self) -> diom_admin_auth::State {
        self.inner
            .read()
            .await
            .stores
            .read()
            .admin_auth_state
            .clone()
    }

    /// Mark this node as removed from a cluster and ineligible to continue
    pub(super) async fn poison(&self, cluster_id: ClusterId) -> anyhow::Result<()> {
        let handle = self.inner.write().await;
        handle.logs.poison(cluster_id).await?;
        Ok(())
    }

    pub(crate) async fn last_snapshot_signature(&self) -> Option<super::SnapshotSignature> {
        let handle = self.inner.read().await;
        let snap = handle.last_snapshot.read();
        snap.as_ref().map(|s| s.meta.signature())
    }

    pub(crate) fn is_loading_snapshot(&self) -> bool {
        self.snapshot_loading.busy()
    }
}
