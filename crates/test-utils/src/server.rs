use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::Path,
    sync::Arc,
};

use crate::{TestClient, json::JsonFastAndLoose, retry::run_with_retries};
use diom_backend::{
    Initialized,
    cfg::{
        ClusterConfiguration, ConfigurationInner, DatabaseConfig, Environment, FsyncMode,
        LogFormat, LogLevel, MemorySize, OpenTelemetryConfig, OpenTelemetryProtocol, SyncMode,
    },
    core::cluster::{ClusterId, NodeId, proto::HealthResponse},
    run_with_listeners,
};
use diom_core::{
    Monotime,
    types::{DurationMs, NonZeroDurationMs},
};
use futures_util::TryFutureExt;
use http::StatusCode;
use tempfile::TempDir;
use tokio::{
    net::TcpListener,
    task::JoinHandle,
    time::{Duration, Instant},
};

/// Handle to an isolated test server.
///
/// Once it's DROPed, the server and its resources are cleaned up automatically (or at least, that's the intent.)
pub struct IsolatedServerHandle {
    _dir: Option<TempDir>,
    server_handle: JoinHandle<()>,
}

impl Drop for IsolatedServerHandle {
    fn drop(&mut self) {
        self.server_handle.abort();
    }
}

pub struct TestServerBuilder {
    cfg: ConfigurationInner,
    token: Option<String>,
    listener: Option<TcpListener>,
    repl_listener: Option<TcpListener>,
    workdir: Option<TempDir>,
    wait_for_initialization: bool,
    /// Feature version to wait for before `build` returns. `None` (the default) does not wait, so
    /// most tests are unaffected. Opt in with `set_feature_version`.
    /// Ideally this would be the latest version by default, but I didn't want to slow down all test
    /// runs necessarily. Maybe we can revisit that.
    feature_version: Option<u32>,
}

impl TestServerBuilder {
    pub fn with_default_config() -> Self {
        let workdir = tempfile::tempdir().unwrap();
        let cfg = default_server_config(workdir.path());
        Self {
            cfg,
            workdir: Some(workdir),
            token: None,
            listener: None,
            repl_listener: None,
            wait_for_initialization: true,
            feature_version: None,
        }
    }

    /// Wait for this node to reach `version` (the committed cluster feature version) before `build`
    /// returns, so the server runs with that version's features enabled.
    pub fn set_feature_version(mut self, version: u32) -> Self {
        self.feature_version = Some(version);
        self.cfg.cluster.feature_version_advance_interval =
            NonZeroDurationMs::from_millis(100).unwrap();
        self
    }

    pub fn set_wait_for_initialization(mut self, value: bool) -> Self {
        self.wait_for_initialization = value;
        self
    }

    /// Mutate the current configuration.
    ///
    /// Panics if no config is set (that is to say, if TestServerBuilder wasn't
    /// created with `.with_default_cfg`, or `.cfg` has not been called).
    pub fn tap_cfg(mut self, f: impl FnOnce(&mut ConfigurationInner)) -> Self {
        f(&mut self.cfg);
        self
    }

    pub fn token(mut self, token: String) -> Self {
        self.token = Some(token);
        self
    }

    pub fn listener(mut self, listener: TcpListener) -> Self {
        self.listener = Some(listener);
        self
    }

    pub fn repl_listener(mut self, listener: TcpListener) -> Self {
        self.repl_listener = Some(listener);
        self
    }

    /// Replace the configuration for this test server with a new one
    pub fn cfg(mut self, cfg: ConfigurationInner) -> Self {
        self.cfg = cfg;
        self
    }

    pub async fn build(self) -> TestContext {
        let wait_for_initialization = self.wait_for_initialization;
        let feature_version = self.feature_version;
        let spawned = self.spawn().await;

        if wait_for_initialization {
            spawned
                .initialized
                .wait()
                .await
                .expect("initialization should finish");
        }

        let (node_id, cluster_id) =
            wait_for_initialized(spawned.addr, spawned.repl_addr, Duration::from_secs(8))
                .await
                .expect("failed to initialize server");

        if let Some(target) = feature_version {
            wait_for_feature_version(&spawned.client, target).await;
        }

        TestContext {
            client: spawned.client,
            cfg: spawned.cfg,
            handle: spawned.handle,
            token: spawned.token,
            addr: spawned.addr,
            repl_addr: spawned.repl_addr,
            node_id,
            cluster_id,
            time: spawned.time,
        }
    }

    /// Start the server but do not wait for it to join a cluster.
    ///
    /// Useful for scenarios where a node is expected to be refused entry and so will never
    /// initialize.
    pub async fn build_uninitialized(self) -> UninitializedServer {
        let spawned = self.spawn().await;
        UninitializedServer {
            client: spawned.client,
            repl_addr: spawned.repl_addr,
            _handle: spawned.handle,
        }
    }

    async fn spawn(self) -> SpawnedServer {
        let token = self.token.unwrap_or_else(|| TEST_ADMIN_TOKEN.to_string());

        let listener = if let Some(listener) = self.listener {
            listener
        } else {
            TcpListener::bind("127.0.0.1:0").await.unwrap()
        };

        let repl_listener = if let Some(listener) = self.repl_listener {
            listener
        } else {
            TcpListener::bind("127.0.0.1:0").await.unwrap()
        };

        let addr: SocketAddr = listener.local_addr().unwrap();
        let repl_addr: SocketAddr = repl_listener.local_addr().unwrap();

        let cfg = {
            let mut cfg = self.cfg;
            cfg.listen_address = addr;
            cfg.cluster.listen_address = repl_addr;
            cfg.cluster.advertised_address = Some(repl_addr.into());
            Arc::new(cfg)
        };

        let base_uri = format!("http://{addr}/api");

        let time = Monotime::initial();
        time.update_now();

        let initialized = Initialized::new();

        let server_handle = tokio::spawn({
            let cfg = cfg.clone();
            let time = time.clone();
            let initialized = initialized.clone();
            async move {
                run_with_listeners(
                    cfg,
                    Some(listener),
                    Some(repl_listener),
                    time,
                    initialized,
                    None,
                )
                .await;
            }
        });

        let handle = IsolatedServerHandle {
            _dir: self.workdir,
            server_handle,
        };
        let client = TestClient::new(base_uri, &token);

        SpawnedServer {
            client,
            addr,
            repl_addr,
            handle,
            cfg,
            time,
            initialized,
            token,
        }
    }
}

/// A running server plus the pieces needed to either wait for initialization or return early.
struct SpawnedServer {
    client: TestClient,
    addr: SocketAddr,
    repl_addr: SocketAddr,
    handle: IsolatedServerHandle,
    cfg: Arc<ConfigurationInner>,
    time: Monotime,
    initialized: Initialized,
    token: String,
}

/// A server started without waiting for it to join a cluster.
///
/// See [`TestServerBuilder::build_uninitialized`].
pub struct UninitializedServer {
    pub client: TestClient,
    pub repl_addr: SocketAddr,
    _handle: IsolatedServerHandle,
}

pub struct TestContext {
    pub client: TestClient,
    pub cfg: Arc<ConfigurationInner>,
    pub handle: IsolatedServerHandle,
    pub token: String,
    pub addr: SocketAddr,
    pub repl_addr: SocketAddr,
    pub node_id: NodeId,
    pub cluster_id: ClusterId,
    pub time: Monotime,
}

impl TestContext {
    pub fn builder() -> TestServerBuilder {
        TestServerBuilder::with_default_config()
    }
}

async fn check_initialized(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<Option<(NodeId, ClusterId)>> {
    tracing::debug!("checking if server is initialized yet...");
    let response = client
        .get(url)
        .timeout(Duration::from_millis(10))
        .send()
        .await?;
    if response.status() != 200 {
        tracing::debug!(status = %response.status(), "server returned an error");
        return Ok(None);
    }
    let body: HealthResponse = response.json().await?;
    if body.server_state.is_candidate() {
        tracing::warn!(state = ?body.server_state, "booted, but just a candidate");
        return Ok(None);
    }
    if let Some(cluster_id) = body.cluster_id {
        Ok(Some((body.node_id, cluster_id)))
    } else {
        Ok(None)
    }
}

/// Polls the status endpoint until the committed feature version reaches `target`.
async fn wait_for_feature_version(client: &TestClient, target: u32) {
    run_with_retries(async || {
        let body = client
            .get("v1.cluster-admin.status")
            .await?
            .ensure(StatusCode::OK)?
            .json();
        anyhow::ensure!(body["feature_version"].assert_u64() >= target as u64);
        Ok(())
    })
    .await
    .expect("feature version should advance to the requested version");
}

async fn wait_for_initialized(
    main_addr: SocketAddr,
    repl_addr: SocketAddr,
    max_wait: Duration,
) -> anyhow::Result<(NodeId, ClusterId)> {
    tracing::info!("waiting for server to boot up");
    let main_url = format!("http://{main_addr}/api/v1.health.ping");
    let url = format!("http://{repl_addr}/repl/health");
    let deadline = Instant::now() + max_wait;
    let client = reqwest::Client::new();
    let mut backoff_ms = 10;
    let max_backoff_time = Duration::from_millis(500);
    let mut repl_booted = None;
    let mut regular_booted = false;
    loop {
        // First, check that the cluster has initialized
        match tokio::time::timeout_at(deadline, check_initialized(&client, &url)).await {
            Ok(Ok(Some(info))) => {
                tracing::info!("replication is ready");
                repl_booted = Some(info);
            }
            Ok(Ok(None)) => {
                tracing::debug!("server not yet up");
            }
            Ok(Err(err)) => {
                tracing::warn!(%err, "error waiting for server to boot");
            }
            Err(_) => anyhow::bail!("timed out waiting for server to boot"),
        }
        // Then, make sure that the regular comms port is up
        match tokio::time::timeout_at(
            deadline,
            client
                .get(&main_url)
                .timeout(Duration::from_millis(10))
                .send()
                .and_then(|r| async { r.error_for_status() }),
        )
        .await
        {
            Ok(Ok(_)) => {
                tracing::info!("regular HTTP server is ready");
                regular_booted = true
            }
            Ok(Err(err)) => {
                tracing::warn!(?err, "error waiting for server to boot");
            }
            Err(_) => anyhow::bail!("timed out waiting for server to boot"),
        }
        if regular_booted && let Some(info) = repl_booted {
            return Ok(info);
        }
        tokio::time::sleep(Duration::from_millis(backoff_ms).min(max_backoff_time)).await;
        backoff_ms *= 2;
    }
}

/// TestContext without a running server.
///
/// Since there's no background task for a server, you need to ensure to keep this context object
/// alive for your whole test to prevent the workdir from being dropped and cleaned up.
pub struct ServerlessTestContext {
    pub cfg: Arc<ConfigurationInner>,
    _workdir: TempDir,
}

pub const TEST_ADMIN_TOKEN: &str = "admin_abcdefghijlmnopqrstuvwxyz";

pub fn default_server_config(workdir: &Path) -> ConfigurationInner {
    let db_dir = workdir.join("db");
    let log_path = workdir.join("logs");
    let snapshot_path = workdir.join("snapshots");

    let addr: SocketAddr = "0.0.0.0:0".parse().unwrap();
    let cluster_addr: SocketAddr = "0.0.0.0:0".parse().unwrap();

    ConfigurationInner {
        listen_address: addr,
        ephemeral_db: DatabaseConfig {
            path: db_dir.clone(),
            filename: "fjall_ephemeral".into(),
            cache_size: MemorySize::fjall_default_cache(),
            worker_threads: Some(1.try_into().unwrap()),
        },
        persistent_db: DatabaseConfig {
            path: db_dir,
            filename: "fjall_persistent".into(),
            cache_size: MemorySize::fjall_default_cache(),
            worker_threads: Some(1.try_into().unwrap()),
        },
        log_level: LogLevel::Debug,
        log_format: LogFormat::Default,
        opentelemetry: OpenTelemetryConfig {
            address: None,
            metrics_address: None,
            metrics_protocol: OpenTelemetryProtocol::default(),
            metrics_period: NonZeroDurationMs::from_secs(10).unwrap(),
            sample_ratio: None,
            service_name: "diom-test".to_string(),
        },
        environment: Environment::Dev,
        bootstrap_max_wait_time: NonZeroDurationMs::from_secs(10),
        cluster: ClusterConfiguration {
            log_level: None,
            advertised_address: None,
            listen_address: cluster_addr,
            name: "diom-test".to_string(),
            snapshot_path: Some(snapshot_path),
            log_path: Some(log_path),
            connection_timeout: NonZeroDurationMs::from_millis(50).unwrap(),
            heartbeat_interval: NonZeroDurationMs::from_millis(50).unwrap(),
            election_timeout_min: NonZeroDurationMs::from_millis(100).unwrap(),
            election_timeout_max: NonZeroDurationMs::from_millis(300).unwrap(),
            auto_initialize: true,
            discovery_request_timeout: NonZeroDurationMs::from_secs(3).unwrap(),
            discovery_timeout: NonZeroDurationMs::from_secs(10).unwrap(),
            secret: None,
            seed_nodes: vec![],
            replication_request_timeout: NonZeroDurationMs::from_secs(3).unwrap(),
            startup_discovery_delay: DurationMs::from(0),
            log_index_interval: NonZeroDurationMs::from_millis(500).unwrap(),
            snapshot_after_writes: None,
            snapshot_after_time: None,
            log_sync_interval_commits: 1,
            log_sync_interval_duration: NonZeroDurationMs::from_millis(5).unwrap(),
            log_sync_interval_auto: false,
            log_sync_mode: SyncMode::Buffer,
            shut_down_on_go_away: true,
            replication_lag_threshold: 1_000_000,
            send_snapshot_timeout: NonZeroDurationMs::from_secs(3).unwrap(),
            forward_opentelemetry_context: false,
            minimum_snapshot_interval: NonZeroDurationMs::from_secs(10).unwrap(),
            broadcast_submitted_on_append: false,
            supported_feature_version_min: None,
            supported_feature_version_max: None,
            feature_version_advance_interval: NonZeroDurationMs::from_secs(60).unwrap(),
        },
        background_cleanup_interval: NonZeroDurationMs::from_secs(10).unwrap(),
        svix_poller_max_concurrency: 32.try_into().unwrap(),
        svix_poller_max_task_duration: NonZeroDurationMs::from_secs(5).unwrap(),
        sink_max_concurrency: 32.try_into().unwrap(),
        sink_max_task_duration: NonZeroDurationMs::from_secs(5).unwrap(),
        bootstrap_cfg: None,
        bootstrap_cfg_paths: vec![],
        bootstrap_cfg_path: None,
        bootstrap_delay: None,
        sync_mode: SyncMode::Buffer,
        fsync_mode: FsyncMode::SyncData,
        admin_token: Some(TEST_ADMIN_TOKEN.to_string()),
        jwt: Default::default(),
        max_body_size: 2_000_000,
        graceful_shutdown_time: NonZeroDurationMs::from_millis(10).unwrap(),
        fast_clear: true,
    }
}

pub async fn start_server() -> TestContext {
    TestServerBuilder::with_default_config().build().await
}

pub struct ClusterTestContext {
    pub handles: BTreeMap<NodeId, TestContext>,
    pub admin_token: String,
}

impl ClusterTestContext {
    /// Return a reference to a client pointed at the leader
    ///
    /// Panics if there is no leader
    pub async fn leader_client(&self) -> &TestClient {
        &self.handles[&self.get_leader_id().await].client
    }

    /// Return a reference to a client pointed at some arbitrary follower
    ///
    /// Panics if there is no follower
    pub async fn follower_client(&self) -> &TestClient {
        &self.handles[&self.get_follower_id().await].client
    }

    pub async fn get_leader_id(&self) -> NodeId {
        for (node_id, ctx) in &self.handles {
            let Ok(resp) = ctx.client.get("v1.cluster-admin.status").await else {
                continue;
            };
            let Ok(resp) = resp.ensure(StatusCode::OK) else {
                continue;
            };
            let resp = resp.json();
            if resp["this_node_state"] == "leader" {
                return *node_id;
            }
        }
        panic!("failed to get leader from any peer");
    }

    /// Return some arbitrary non-leader id
    pub async fn get_follower_id(&self) -> NodeId {
        for (node_id, ctx) in &self.handles {
            let Ok(resp) = ctx.client.get("v1.cluster-admin.status").await else {
                continue;
            };
            let Ok(resp) = resp.ensure(StatusCode::OK) else {
                continue;
            };
            let resp = resp.json();
            if resp["this_node_state"] == "follower" {
                return *node_id;
            }
        }
        panic!("failed to get follower from any peer");
    }

    pub fn node_ids(&self) -> BTreeSet<NodeId> {
        self.handles.keys().copied().collect()
    }
}

pub async fn start_cluster(num_nodes: usize) -> ClusterTestContext {
    start_cluster_with(num_nodes, |_, _| {}).await
}

/// Like [`start_cluster`], but `customize` runs against each node's config (by node index) after the
/// standard cluster wiring, so individual nodes can be configured differently.
pub async fn start_cluster_with(
    num_nodes: usize,
    mut customize: impl FnMut(usize, &mut ConfigurationInner),
) -> ClusterTestContext {
    if num_nodes < 2 {
        panic!("cannot start a cluster with fewer than 2 nodes");
    }
    let mut peers = vec![];
    let mut handles = BTreeMap::new();
    let admin_token = TEST_ADMIN_TOKEN.to_owned();
    for node_idx in 0..num_nodes {
        let context = TestServerBuilder::with_default_config()
            .token(admin_token.clone())
            .tap_cfg(|cfg| {
                cfg.cluster.auto_initialize = node_idx == 0;
                cfg.cluster.seed_nodes = peers.clone();
                cfg.cluster.shut_down_on_go_away = false;
                customize(node_idx, cfg);
            })
            .build()
            .await;
        peers.push(context.repl_addr.into());
        handles.insert(context.node_id, context);
    }

    let client = &handles.first_key_value().unwrap().1.client;

    run_with_retries(async || {
        let num_found_nodes = client
            .get("v1.cluster-admin.status")
            .await?
            .ensure(StatusCode::OK)?
            .json()["nodes"]
            .assert_array()
            .len();
        anyhow::ensure!(num_found_nodes == num_nodes);
        Ok(())
    })
    .await
    .expect("cluster failed to start up");

    ClusterTestContext {
        handles,
        admin_token,
    }
}
