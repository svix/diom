//! Deterministic simulation tests of a whole cluster.
//!
//! Several nodes run in one process, each with the real openraft core, log store, state machine
//! and fjall databases. Only the world around them is simulated. They talk over a simulated network
//! that delays, drops and partitions messages, time is tokio's paused clock (so a long run takes
//! seconds), and every random choice (the network's, the faults', the clients', and openraft's
//! election timeouts) is drawn from one seed. Everything runs on a single thread, blocking work
//! included (see [`diom_core::sim`]), so a seed always replays the same run, and a failing seed is
//! a reproducible bug report.
//!
//! fjall is treated as a correct store, like an in memory map that happens to live on disk. A
//! crash stops a node's tasks and closes its databases, and a restart opens them again, so
//! recovery from the log and from snapshots is exercised, but torn writes and lost fsyncs are not.
//!
//! While faults are injected, clients run two workloads. Registers are kv keys that clients read,
//! write and compare and set, which is checked for linearizability. Everything else is a random
//! mix of operations over every module, which is not checked on its own, but once the cluster
//! heals every node must have applied the same log to exactly the same state.
//!
//! `DST_SEEDS` sets how many seeds to run (new ones every time, 3 by default), `DST_SECS` how
//! many simulated seconds each runs for (20 by default), and `DST_SEED` replays one seed. With
//! `DST_TRACE` set the trace of every run is printed, and `DST_TRACE_NET` adds every message to
//! it, which helps when two runs of a seed differ.
//!
//! ```sh
//! DST_SEEDS=100 DST_SECS=60 just test dst_tests
//! DST_SEED=1234 just test dst_tests::simulated_cluster_stays_consistent
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use diom_core::{Monotime, types::ByteString};
use diom_kv::{KvNamespace, operations::KvOperation};
use diom_namespace::entities::NamespaceName;
use diom_proto::InternalClient;
use fjall_utils::Databases;
use openraft::{
    ReadPolicy,
    error::{NetworkError, RemoteError},
    network::{RPCOption, RaftNetworkFactory},
    raft::{
        AppendEntriesRequest, AppendEntriesResponse, TransferLeaderRequest, TransferLeaderResponse,
        VoteRequest, VoteResponse,
    },
    rt::watch::WatchReceiver as _,
};
use openraft_legacy::network_v1::{
    Adapter, ChunkedSnapshotReceiver as _, InstallSnapshotError, InstallSnapshotRequest,
    InstallSnapshotResponse, RaftNetwork,
};
use parking_lot::Mutex;
use proptest::{
    strategy::{Strategy, ValueTree},
    test_runner::{Config as ProptestConfig, RngAlgorithm, TestRng, TestRunner},
};
use rand::{RngExt, SeedableRng, rngs::StdRng, seq::IndexedRandom};
use serde::{Serialize, de::DeserializeOwned};
use test_utils::linearizable::{self, Entry, Op, Verdict};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::{
    Node, NodeId, RaftError,
    determinism_tests::{Dump, assert_same_state, dump_databases, hex},
    handle::{Request, RequestWithContext, Response},
    logs::DiomLogs,
    network::over_the_wire,
    raft::{Raft, RaftStateWatcher, TypeConfig},
    state_machine::{METADATA_KEYSPACE, Store, StoreHandle, StoredSnapshot},
    test_workload::{NAMESPACES, NamespaceLookup, WorkloadTracker, action, setup_requests},
};
use crate::{
    AppState,
    cfg::{ConfigurationInner, Dir, FsyncMode, SyncMode},
};

type Rt = super::sim_runtime::SimRuntime;
type RPCError<E = openraft::errors::Infallible> = openraft::error::RPCError<TypeConfig, E>;

const NODES: u64 = 5;
const CLIENTS: usize = 6;
const REGISTERS: usize = 3;
/// How long a client waits for a write before it gives up and calls the outcome unknown.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(3);
/// Mid November 2023, so that times in failure reports are recognisable.
const START_MS: i64 = 1_700_000_000_000;

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok().map(|v| {
        v.parse()
            .unwrap_or_else(|_| panic!("{name} must be a number"))
    })
}

// The world, made of nodes, the network between them, and the record of what happened.

/// A running node, as seen by the network, clients and the nemesis.
#[derive(Clone)]
struct Running {
    raft: Raft,
    store: StoreHandle,
    logs: DiomLogs,
    app: AppState,
    time: Monotime,
    /// Dropped when nothing refers to this run of the node any more, so its databases are closed.
    alive: Arc<()>,
}

impl NamespaceLookup for Running {
    fn namespace_state(&self) -> &diom_namespace::State {
        &self.app.namespace_state
    }
}

struct World {
    rng: StdRng,
    running: BTreeMap<NodeId, Running>,
    /// Links (from, to) that drop everything.
    cut: BTreeSet<(NodeId, NodeId)>,
    drop_rate: f64,
    latency_ms: (u64, u64),
    ticks: u64,
    /// What happened, in order, with virtual timestamps. Two runs of a seed must agree on it.
    trace: Vec<String>,
}

#[derive(Clone)]
struct Sim {
    world: Arc<Mutex<World>>,
    ids: Vec<NodeId>,
    started: Instant,
}

impl Sim {
    /// A logical clock for histories. Simulated time moves in whole milliseconds, so many events
    /// share a timestamp, but every event gets its own tick, in the order events happened.
    fn tick(&self) -> u64 {
        let mut w = self.world.lock();
        w.ticks += 1;
        w.ticks
    }

    fn trace(&self, event: impl Into<String>) {
        let line = format!(
            "{:>12}us {}",
            self.started.elapsed().as_micros(),
            event.into()
        );
        self.world.lock().trace.push(line);
    }

    fn running(&self, id: NodeId) -> Option<Running> {
        self.world.lock().running.get(&id).cloned()
    }

    fn rng<T>(&self, f: impl FnOnce(&mut StdRng) -> T) -> T {
        f(&mut self.world.lock().rng)
    }

    /// A fresh seed drawn from the world's generator, for a task or a sub generator.
    fn fork_seed(&self) -> u64 {
        self.rng(|r| r.random())
    }

    /// Carry a message from `from` to `to`. Returns whether it arrived, after the time it took.
    async fn deliver(&self, from: NodeId, to: NodeId) -> bool {
        let (lost, latency) = {
            let mut w = self.world.lock();
            let drop_rate = w.drop_rate;
            let lost = w.cut.contains(&(from, to)) || w.rng.random_bool(drop_rate);
            let (lo, hi) = w.latency_ms;
            (lost, w.rng.random_range(lo..=hi))
        };
        if std::env::var_os("DST_TRACE_NET").is_some() {
            self.trace(format!("msg {from} -> {to} lost={lost} latency={latency}"));
        }
        sleep(Duration::from_millis(latency)).await;
        // the link may have been cut, or the target stopped, while the message was in flight
        !lost && !self.world.lock().cut.contains(&(from, to)) && self.running(to).is_some()
    }

    async fn leader(&self) -> Option<NodeId> {
        let mut best: Option<(u64, NodeId)> = None;
        for id in &self.ids {
            let Some(node) = self.running(*id) else {
                continue;
            };
            let metrics = node.raft.metrics().borrow_watched().clone();
            if metrics.state.is_leader() && best.is_none_or(|(term, _)| metrics.current_term > term)
            {
                best = Some((metrics.current_term, *id));
            }
        }
        best.map(|(_, id)| id)
    }
}

// The simulated network, implemented the same way the HTTP one is, as a v1 network.

struct SimNetworkFactory {
    sim: Sim,
    from: NodeId,
}

impl RaftNetworkFactory<TypeConfig> for SimNetworkFactory {
    type Network = Adapter<TypeConfig, SimClient, StoredSnapshot>;

    async fn new_client(&mut self, target: NodeId, _node: &Node) -> Self::Network {
        SimClient {
            sim: self.sim.clone(),
            from: self.from,
            to: target,
        }
        .into_v2()
    }
}

struct SimClient {
    sim: Sim,
    from: NodeId,
    to: NodeId,
}

fn timed_out<E: std::error::Error>() -> RPCError<E> {
    RPCError::Network(NetworkError::new(&std::io::Error::from(
        std::io::ErrorKind::TimedOut,
    )))
}

impl SimClient {
    /// Send a request, let the target handle it, and carry the answer back, losing either leg
    /// as the network decides. A lost message looks like a timeout to the sender. Both legs are
    /// encoded and decoded like the HTTP network does, so no node ever shares another's values.
    async fn call<Resp, E, F, Fut>(&self, ttl: Duration, handle: F) -> Result<Resp, RPCError<E>>
    where
        Resp: Serialize + DeserializeOwned,
        E: std::error::Error + Serialize + DeserializeOwned,
        F: FnOnce(Raft) -> Fut,
        Fut: Future<Output = Result<Resp, E>>,
    {
        let round_trip = async {
            if !self.sim.deliver(self.from, self.to).await {
                return None;
            }
            let target = self.sim.running(self.to)?;
            let result = over_the_wire(handle(target.raft).await);
            self.sim.deliver(self.to, self.from).await.then_some(result)
        };
        match timeout(ttl, round_trip).await {
            Ok(Some(result)) => {
                result.map_err(|e| RPCError::RemoteError(RemoteError::new(self.to, e)))
            }
            Ok(None) => {
                // lost, so the sender only finds out when it gives up waiting
                sleep(ttl).await;
                Err(timed_out())
            }
            Err(_) => Err(timed_out()),
        }
    }
}

impl RaftNetwork<TypeConfig> for SimClient {
    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<AppendEntriesResponse<TypeConfig>, RPCError<RaftError>> {
        if std::env::var_os("DST_TRACE_NET").is_some() {
            self.sim.trace(format!(
                "append {} -> {} prev={:?} n={} commit={:?}",
                self.from,
                self.to,
                rpc.prev_log_id.map(|l| l.index),
                rpc.entries.len(),
                rpc.leader_commit.map(|l| l.index)
            ));
        }
        let rpc = over_the_wire(rpc);
        self.call(option.soft_ttl(), async |raft| {
            raft.append_entries(rpc)
                .await
                .map(AppendEntriesResponse::from)
        })
        .await
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<RaftError>> {
        let rpc = over_the_wire(rpc);
        self.call(option.soft_ttl(), async |raft| raft.vote(rpc).await)
            .await
    }

    async fn install_snapshot(
        &mut self,
        rpc: InstallSnapshotRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<InstallSnapshotResponse<TypeConfig>, RPCError<RaftError<InstallSnapshotError>>>
    {
        let rpc = over_the_wire(rpc);
        self.call(option.soft_ttl(), async |raft| {
            raft.install_snapshot(rpc).await
        })
        .await
    }

    async fn transfer_leader(
        &mut self,
        rpc: TransferLeaderRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<TypeConfig>, RPCError> {
        let rpc = over_the_wire(rpc);
        self.call(option.soft_ttl(), async |raft| {
            raft.handle_transfer_leader(rpc).await
        })
        .await
        .map_err(|err| match err {
            RPCError::RemoteError(remote) => {
                RPCError::Unreachable(openraft::error::Unreachable::new(&remote))
            }
            RPCError::Network(e) => RPCError::Network(e),
            RPCError::Unreachable(e) => RPCError::Unreachable(e),
            RPCError::Timeout(e) => RPCError::Timeout(e),
        })
    }
}

// Nodes.

fn raft_config() -> Arc<openraft::Config> {
    let defaults = ConfigurationInner::default();
    openraft::Config {
        heartbeat_interval: 50,
        election_timeout_min: 300,
        election_timeout_max: 600,
        cluster_name: "dst".to_owned(),
        replication_lag_threshold: 50,
        snapshot_policy: openraft::SnapshotPolicy::Never,
        install_snapshot_timeout: 2000,
        broadcast_submitted_on_append: Some(defaults.cluster.broadcast_submitted_on_append),
        ..Default::default()
    }
    .validate()
    .expect("valid raft config")
    .into()
}

/// Open a node's databases and logs in `dir` and start its raft core, as `initialize_raft`
/// does, but on the simulated network and without the background jobs that the simulation
/// drives itself.
async fn start_node(sim: &Sim, id: NodeId, dir: &Path, token: CancellationToken) -> Running {
    let first_start = !dir.join("logs").exists();

    let mut cfg = ConfigurationInner::default();
    for (db, name) in [
        (&mut cfg.persistent_db, "persistent"),
        (&mut cfg.ephemeral_db, "ephemeral"),
    ] {
        db.path = dir.join(name);
        db.worker_threads = Some(1.try_into().unwrap());
    }
    let cfg = cfg.into();

    let time = Monotime::initial();
    let app = AppState::new(
        cfg,
        time.clone(),
        InternalClient::useless_instance_for_tests(),
        None,
    );

    let mut logs = DiomLogs::new(
        Dir::new(dir.join("logs")).unwrap(),
        // flush every commit, so the flush worker never waits on a timer tuned from real fsyncs
        1,
        Duration::from_millis(5),
        false,
        SyncMode::Buffer,
        FsyncMode::default(),
        token.clone(),
    )
    .await
    .expect("open logs");
    if first_start {
        logs.set_node_id(id).await.unwrap();
    }
    assert_eq!(logs.get_node_id().await.unwrap(), id);

    let mut watcher = RaftStateWatcher::new(id);
    let store: StoreHandle = Store::new(
        app.namespace_state.both_dbs.persistent.clone(),
        app.namespace_state.both_dbs.ephemeral.clone(),
        Dir::new(dir.join("snapshots")).unwrap(),
        app.clone(),
        logs.clone(),
        id,
        time.clone(),
        token,
        watcher.clone(),
    )
    .await
    .expect("open state machine")
    .into();

    let network = SimNetworkFactory {
        sim: sim.clone(),
        from: id,
    };
    let raft = Raft::new(id, raft_config(), network, logs.clone(), store.clone())
        .await
        .expect("start raft");
    watcher.connect_raft(&raft).await;

    Running {
        raft,
        store,
        logs,
        app,
        time,
        alive: Arc::new(()),
    }
}

struct NodeSlot {
    id: NodeId,
    dir: PathBuf,
    token: Option<CancellationToken>,
    /// Kept after a crash, to wait until every reference to the old run is gone.
    last_run: Option<std::sync::Weak<()>>,
}

impl Sim {
    async fn start(&self, slot: &mut NodeSlot) {
        // never open the databases while anything still uses the previous run's handles
        if let Some(weak) = slot.last_run.take() {
            while weak.strong_count() > 0 {
                sleep(Duration::from_millis(10)).await;
            }
        }
        let token = CancellationToken::new();
        let node = start_node(self, slot.id, &slot.dir, token.clone()).await;
        slot.token = Some(token);
        self.world.lock().running.insert(slot.id, node);
    }

    /// Stop a node abruptly. Nothing more reaches it, and requests it was serving fail.
    async fn crash(&self, slot: &mut NodeSlot) {
        let Some(node) = self.world.lock().running.remove(&slot.id) else {
            return;
        };
        if let Some(token) = slot.token.take() {
            token.cancel();
        }
        node.raft.shutdown().await.ok();
        slot.last_run = Some(Arc::downgrade(&node.alive));
    }
}

// Clients.

enum Outcome<T> {
    Ok(T),
    /// Definitely had no effect.
    Fail,
    /// May or may not have taken effect.
    Unknown,
}

impl Sim {
    /// Write through node `via`, which forwards to the leader if it is not the leader itself,
    /// as `RaftState::client_write` does.
    async fn write(&self, via: NodeId, request: Request) -> Outcome<Response> {
        let Some(node) = self.running(via) else {
            return Outcome::Fail;
        };
        let request = RequestWithContext::new(request, node.time.update_now().into(), None);
        let result = timeout(
            CLIENT_TIMEOUT,
            node.raft.client_write(Arc::new(request.clone())),
        );
        match result.await {
            Ok(Ok(response)) => Outcome::Ok(response.data),
            Ok(Err(err)) => match err.forward_to_leader().map(|f| f.leader_id) {
                Some(Some(leader)) => self.forward(via, leader, request).await,
                Some(None) => Outcome::Fail,
                None => Outcome::Unknown,
            },
            Err(_) => Outcome::Unknown,
        }
    }

    async fn forward(
        &self,
        from: NodeId,
        to: NodeId,
        mut request: RequestWithContext,
    ) -> Outcome<Response> {
        if !self.deliver(from, to).await {
            return Outcome::Fail;
        }
        let Some(leader) = self.running(to) else {
            return Outcome::Fail;
        };
        // stamped by the leader, as `handle_forwarded_write` does
        request.timestamp = leader.time.update_now().into();
        let result = timeout(CLIENT_TIMEOUT, leader.raft.client_write(Arc::new(request))).await;
        let answered = self.deliver(to, from).await;
        match result {
            Ok(Ok(response)) if answered => Outcome::Ok(response.data),
            Ok(Err(err)) if err.forward_to_leader().is_some() => Outcome::Fail,
            _ => Outcome::Unknown,
        }
    }

    /// Wait until node `via` can serve a linearizable read, as `RaftState::wait_linearizable`
    /// does. The leader confirms its leadership, and a follower asks the leader for a read index
    /// and waits until it applied that far.
    async fn wait_linearizable(&self, via: NodeId, node: &Running) -> Option<()> {
        let leader = node.raft.current_leader().await?;
        if leader == via {
            timeout(
                CLIENT_TIMEOUT,
                node.raft.ensure_linearizable(ReadPolicy::LeaseRead),
            )
            .await
            .ok()?
            .ok()?;
            return Some(());
        }
        if !self.deliver(via, leader).await {
            return None;
        }
        let leader_node = self.running(leader)?;
        let read_log_id = timeout(
            CLIENT_TIMEOUT,
            leader_node.raft.ensure_linearizable(ReadPolicy::LeaseRead),
        )
        .await
        .ok()?
        .ok()?;
        if !self.deliver(leader, via).await {
            return None;
        }
        node.raft
            .wait(Some(Duration::from_secs(1)))
            .applied_index_at_least(Some(read_log_id.log_id().index), "dst read")
            .await
            .ok()?;
        Some(())
    }
}

/// The registers' namespace, as the node knows it. A node that has not caught up with the setup
/// yet answers that it does not exist, as the HTTP handlers do, which look namespaces up before
/// anything else.
fn kv_namespace(node: &Running) -> Option<KvNamespace> {
    node.app
        .namespace_state
        .fetch_namespace(Some(&NamespaceName(NAMESPACES[0].to_owned())))
        .unwrap()
}

fn register_key(i: usize) -> String {
    format!("register-{i}")
}

/// Whether a kv set was applied, or refused because the version did not match.
#[allow(clippy::disallowed_types)]
fn kv_set_succeeded(response: &Response) -> bool {
    let json = serde_json::to_value(response).expect("responses serialize");
    let result = &json["Kv"]["Set"];
    if result.get("Ok").is_some() {
        return true;
    }
    let code = &result["Err"]["error_code"];
    assert_eq!(code, "conflict", "unexpected kv set failure: {json}");
    false
}

#[derive(Default)]
struct History {
    registers: BTreeMap<usize, Vec<Entry>>,
    writes: usize,
    unknown: usize,
}

struct Client {
    sim: Sim,
    process: usize,
    rng: StdRng,
    runner: TestRunner,
    tracker: WorkloadTracker,
    history: Arc<Mutex<History>>,
}

impl Client {
    fn new(sim: &Sim, process: usize, history: Arc<Mutex<History>>) -> Self {
        let seed: [u8; 32] = sim.rng(|r| r.random());
        Self {
            sim: sim.clone(),
            process,
            rng: StdRng::seed_from_u64(sim.fork_seed()),
            runner: TestRunner::new_with_rng(
                ProptestConfig::default(),
                TestRng::from_seed(RngAlgorithm::ChaCha, &seed),
            ),
            tracker: WorkloadTracker::default(),
            history,
        }
    }

    fn record(&self, key: usize, entry: Entry) {
        self.history
            .lock()
            .registers
            .entry(key)
            .or_default()
            .push(entry);
    }

    async fn run(mut self, until: Instant) {
        while Instant::now() < until {
            let via = *self.sim.ids.choose(&mut self.rng).unwrap();
            if self.rng.random_bool(0.5) {
                self.register_op(via).await;
            } else {
                self.module_op(via).await;
            }
            let think = self.rng.random_range(0..30);
            sleep(Duration::from_millis(think)).await;
        }
    }

    /// Something random from the workload the determinism tests use, over every module.
    async fn module_op(&mut self, via: NodeId) {
        let Some(node) = self.sim.running(via) else {
            return;
        };
        let action = action()
            .new_tree(&mut self.runner)
            .expect("generate action")
            .current();
        let now = node.time.now_utm();
        let Some((request, origin)) = self.tracker.materialize(&action, &node, now) else {
            return;
        };
        drop(node);
        let outcome = self.sim.write(via, request).await;
        let mut history = self.history.lock();
        history.writes += 1;
        match outcome {
            Outcome::Ok(response) => {
                drop(history);
                self.tracker.observe(&origin, &response);
            }
            Outcome::Fail => {}
            Outcome::Unknown => history.unknown += 1,
        }
    }

    async fn read(&self, via: NodeId, key: usize) -> Option<(linearizable::Value, u64)> {
        let node = self.sim.running(via)?;
        let invoke = self.sim.tick();
        let namespace = kv_namespace(&node)?;
        self.sim.wait_linearizable(via, &node).await?;
        let model = node
            .store
            .kv_store()
            .await
            .controller()
            .fetch(namespace.id, register_key(key), node.time.now())
            .await
            .expect("kv read");
        let value = model.as_ref().map(|m| {
            std::str::from_utf8(&m.value)
                .ok()
                .and_then(|s| s.parse().ok())
                .expect("only registers are written to these keys")
        });
        self.record(
            key,
            Entry {
                invoke,
                complete: Some(self.sim.tick()),
                op: Op::Read(value),
                process: self.process,
            },
        );
        Some((value, model.map_or(0, |m| m.version)))
    }

    async fn register_op(&mut self, via: NodeId) {
        let key = self.rng.random_range(0..REGISTERS);
        // values only need to be unique, and zero stands for "never read" in the checker
        let new = self.rng.random_range(1..u64::MAX);
        let (expected, version) = match self.rng.random_range(0..4) {
            0 | 1 => {
                self.read(via, key).await;
                return;
            }
            2 => (None, None),
            _ => {
                let Some((value, version)) = self.read(via, key).await else {
                    return;
                };
                (Some(value), Some(version))
            }
        };
        let Some(namespace) = self.sim.running(via).as_ref().and_then(kv_namespace) else {
            return;
        };
        let request = Request::Kv(KvOperation::Set(diom_kv::operations::SetOperation::new(
            namespace,
            diom_core::types::EntityKey(register_key(key)),
            ByteString::from(new.to_string().into_bytes()),
            None,
            diom_kv::kvcontroller::OperationBehavior::Upsert,
            version,
        )));
        let invoke = self.sim.tick();
        let outcome = self.sim.write(via, request).await;
        let complete = Some(self.sim.tick());
        let (complete, op) = match (outcome, expected) {
            (Outcome::Fail, _) => return,
            (Outcome::Unknown, expected) => (None, Op::MaybeWrite { expected, new }),
            (Outcome::Ok(_), None) => (complete, Op::Write(new)),
            (Outcome::Ok(response), Some(expected)) => {
                if kv_set_succeeded(&response) {
                    (complete, Op::CasOk { expected, new })
                } else {
                    (complete, Op::CasFail { expected })
                }
            }
        };
        self.record(
            key,
            Entry {
                invoke,
                complete,
                op,
                process: self.process,
            },
        );
    }
}

// Faults and background work.

#[derive(Debug, Clone, Copy)]
enum Fault {
    PartitionHalves,
    IsolateLeader,
    CrashMinority,
    CrashLeader,
    LossyNetwork,
    SlowNetwork,
}

const FAULTS: [Fault; 6] = [
    Fault::PartitionHalves,
    Fault::IsolateLeader,
    Fault::CrashMinority,
    Fault::CrashLeader,
    Fault::LossyNetwork,
    Fault::SlowNetwork,
];

const CALM_LATENCY_MS: (u64, u64) = (1, 10);

impl Sim {
    fn cut_off(&self, side: &[NodeId]) {
        let mut w = self.world.lock();
        for a in side {
            for b in self.ids.iter().filter(|b| !side.contains(b)) {
                w.cut.insert((*a, *b));
                w.cut.insert((*b, *a));
            }
        }
    }

    async fn inject(&self, fault: Fault, slots: &mut [NodeSlot]) {
        let minority = (self.ids.len() - 1) / 2;
        match fault {
            Fault::PartitionHalves => {
                let mut ids = self.ids.clone();
                self.rng(|r| rand::seq::SliceRandom::shuffle(&mut ids[..], r));
                self.cut_off(&ids[..minority]);
            }
            Fault::IsolateLeader => {
                if let Some(leader) = self.leader().await {
                    self.cut_off(&[leader]);
                }
            }
            Fault::CrashMinority => {
                let count = self.rng(|r| r.random_range(1..=minority));
                let mut picked: Vec<usize> = (0..slots.len()).collect();
                self.rng(|r| rand::seq::SliceRandom::shuffle(&mut picked[..], r));
                for i in picked.into_iter().take(count) {
                    self.crash(&mut slots[i]).await;
                }
            }
            Fault::CrashLeader => {
                if let Some(leader) = self.leader().await {
                    let slot = slots.iter_mut().find(|s| s.id == leader).unwrap();
                    self.crash(slot).await;
                }
            }
            Fault::LossyNetwork => {
                let rate = self.rng(|r| r.random_range(0.1..0.5));
                self.world.lock().drop_rate = rate;
            }
            Fault::SlowNetwork => self.world.lock().latency_ms = (20, 400),
        }
    }

    async fn heal(&self, slots: &mut [NodeSlot]) {
        {
            let mut w = self.world.lock();
            w.cut.clear();
            w.drop_rate = 0.0;
            w.latency_ms = CALM_LATENCY_MS;
        }
        for slot in slots.iter_mut() {
            if self.running(slot.id).is_none() {
                self.start(slot).await;
                self.trace(format!("restarted {}", slot.id));
            }
        }
    }

    async fn nemesis(&self, slots: &mut [NodeSlot], until: Instant) {
        while Instant::now() < until {
            let calm = self.rng(|r| r.random_range(500..2500));
            sleep(Duration::from_millis(calm)).await;
            let fault = *self.rng(|r| FAULTS.choose(r).copied()).as_ref().unwrap();
            self.inject(fault, slots).await;
            self.trace(format!("fault {fault:?}"));
            let length = self.rng(|r| r.random_range(500..5000));
            sleep(Duration::from_millis(length)).await;
            self.heal(slots).await;
            self.trace("healed");
        }
    }

    /// Snapshot nodes now and then and purge their logs up to the previous snapshot, as the
    /// all nodes background job does after enough writes, so that lagging and restarted nodes
    /// catch up from snapshots as well as from the log.
    async fn snapshotter(self, until: Instant) {
        let mut last_snapshot: BTreeMap<NodeId, u64> = BTreeMap::new();
        while Instant::now() < until {
            let pause = self.rng(|r| r.random_range(300..1500));
            sleep(Duration::from_millis(pause)).await;
            let id = *self.rng(|r| self.ids.choose(r).copied()).as_ref().unwrap();
            let Some(node) = self.running(id) else {
                continue;
            };
            let metrics = node.raft.metrics().borrow_watched().clone();
            let Some(applied) = metrics.last_applied else {
                continue;
            };
            if metrics.state.is_learner() || node.store.is_loading_snapshot() {
                continue;
            }
            if node.raft.trigger().snapshot().await.is_err() {
                continue;
            }
            if let Some(previous) = last_snapshot.insert(id, applied.index) {
                node.raft.trigger().purge_log(previous).await.ok();
            }
        }
    }
}

// A run.

struct RunReport {
    trace: Vec<String>,
    final_state: Dump,
}

async fn run(seed: u64, duration: Duration, root: &Path) -> RunReport {
    let ids: Vec<NodeId> = (1..=NODES).map(NodeId::from).collect();
    let sim = Sim {
        world: Arc::new(Mutex::new(World {
            rng: StdRng::seed_from_u64(seed),
            running: BTreeMap::new(),
            cut: BTreeSet::new(),
            drop_rate: 0.0,
            latency_ms: CALM_LATENCY_MS,
            ticks: 0,
            trace: vec![],
        })),
        ids: ids.clone(),
        started: Instant::now(),
    };
    let mut slots: Vec<NodeSlot> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| NodeSlot {
            id: *id,
            dir: root.join(format!("n{i}")),
            token: None,
            last_run: None,
        })
        .collect();
    for slot in &mut slots {
        sim.start(slot).await;
    }

    let members: BTreeMap<NodeId, Node> = ids.iter().map(|id| (*id, Node::default())).collect();
    sim.running(ids[0])
        .unwrap()
        .raft
        .initialize(members)
        .await
        .expect("initialize cluster");
    setup(&sim).await;
    sim.trace("set up");

    let until = Instant::now() + duration;
    let history = Arc::new(Mutex::new(History::default()));
    let mut tasks = vec![];
    for process in 0..CLIENTS {
        let client = Client::new(&sim, process, history.clone());
        tasks.push(spawn(sim.fork_seed(), client.run(until)));
    }
    tasks.push(spawn(sim.fork_seed(), sim.clone().snapshotter(until)));
    sim.nemesis(&mut slots, until).await;
    for task in tasks {
        task.await.expect("simulation task panicked");
    }
    sim.heal(&mut slots).await;

    let applied = wait_until_converged(&sim).await;
    sim.trace(format!("converged at {applied}"));

    let history = Arc::into_inner(history).unwrap().into_inner();
    check_registers(&sim, history);
    let final_state = check_replicas_agree(&sim).await;
    check_logs_agree(&sim, applied);

    for slot in &mut slots {
        sim.crash(slot).await;
    }
    let trace = std::mem::take(&mut sim.world.lock().trace);
    RunReport { trace, final_state }
}

/// Spawn a simulation task with its own seed for openraft's randomness.
fn spawn<F>(seed: u64, task: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(Rt::scope(seed, task))
}

async fn setup(sim: &Sim) {
    for request in setup_requests() {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "the cluster never set up");
            if let Some(leader) = sim.leader().await
                && let Outcome::Ok(_) = sim.write(leader, request.clone()).await
            {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    }
}

fn applied_index(node: &Running) -> u64 {
    node.raft
        .metrics()
        .borrow_watched()
        .last_applied
        .map_or(0, |l| l.index)
}

/// Wait until every node applied everything the leader committed, with nothing else writing.
/// Returns the index they all applied.
async fn wait_until_converged(sim: &Sim) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(
            Instant::now() < deadline,
            "the cluster did not converge after healing: {:?}",
            sim.ids
                .iter()
                .map(|id| sim.running(*id).as_ref().map(applied_index))
                .collect::<Vec<_>>()
        );
        sleep(Duration::from_millis(200)).await;
        let Some(leader) = sim.leader().await else {
            continue;
        };
        // a write in the leader's term makes it commit everything before it
        let Outcome::Ok(_) = sim.write(leader, setup_requests()[0].clone()).await else {
            continue;
        };
        let Some(target) = sim.running(leader).as_ref().map(applied_index) else {
            continue;
        };
        let caught_up = Instant::now() + Duration::from_secs(10);
        while Instant::now() < caught_up {
            let applied: Vec<_> = sim
                .ids
                .iter()
                .map(|id| sim.running(*id).as_ref().map(applied_index))
                .collect();
            if applied.iter().all(|a| *a == Some(target)) {
                return target;
            }
            sleep(Duration::from_millis(50)).await;
        }
    }
}

fn check_registers(sim: &Sim, history: History) {
    let mut lines = vec![];
    for (key, entries) in history.registers {
        let ops = entries.len();
        let unknown = entries.iter().filter(|e| e.complete.is_none()).count();
        match linearizable::check(entries) {
            Verdict::Linearizable => {}
            Verdict::Unknown => lines.push(format!("register {key}: checker ran out of budget")),
            Verdict::NotLinearizable(explanation) => {
                panic!("register {key} is not linearizable ({ops} ops)\n{explanation}")
            }
        }
        sim.trace(format!("register {key}: {ops} ops, {unknown} unknown"));
    }
    sim.trace(format!(
        "{} module writes, {} unknown",
        history.writes, history.unknown
    ));
    for line in lines {
        eprintln!("{line}");
    }
}

async fn check_replicas_agree(sim: &Sim) -> Dump {
    let mut dumps = vec![];
    for id in &sim.ids {
        let databases: Databases = sim.running(*id).unwrap().store.databases().await;
        let mut dump = dump_databases(&databases);
        // raft's own bookkeeping, like where this node keeps its last snapshot, is not replicated
        dump.retain(|(_, keyspace), _| keyspace != METADATA_KEYSPACE);
        dumps.push((*id, dump));
    }
    let (first_id, first) = &dumps[0];
    for (id, dump) in &dumps[1..] {
        if let Err(err) = assert_same_state(&format!("{first_id} vs {id}"), first, dump) {
            for line in &sim.world.lock().trace {
                eprintln!("  {line}");
            }
            for (id, dump) in &dumps {
                eprintln!("{id}:");
                for (keyspace, rows) in dump {
                    eprintln!("  {keyspace:?}: {} rows", rows.len());
                }
            }
            panic!("replicas diverged: {err}");
        }
    }
    dumps.swap_remove(0).1
}

/// Every node stores each committed log entry as the same bytes. Nodes purge at different
/// points, so each entry is compared across the nodes that still hold it.
fn check_logs_agree(sim: &Sim, committed: u64) {
    let mut by_index: BTreeMap<u64, Vec<(NodeId, Vec<u8>)>> = BTreeMap::new();
    for id in &sim.ids {
        let rows = sim.running(*id).unwrap().logs.stored_log_rows();
        for (index, row) in rows.into_iter().filter(|(index, _)| *index <= committed) {
            by_index.entry(index).or_default().push((*id, row));
        }
    }
    let mut compared = 0;
    for (index, holders) in &by_index {
        let (first_id, first) = &holders[0];
        for (id, row) in &holders[1..] {
            assert!(
                first == row,
                "log entry {index} is stored differently on {first_id} and {id}\n  {first_id}: {}\n  {id}: {}",
                hex(first),
                hex(row),
            );
            compared += 1;
        }
    }
    assert!(compared > 0, "no log entry held by two nodes to compare");
}

// Entry points.

fn simulate(seed: u64, duration: Duration) -> RunReport {
    let root = tempfile::tempdir().expect("tempdir");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let start = jiff::Timestamp::from_millisecond(START_MS).unwrap();
        let _sim = diom_core::sim::enter(start, seed);
        Rt::scope(seed, run(seed, duration, root.path())).await
    })
}

/// Run a simulation, and if it fails, say how to replay it.
fn simulate_or_explain(seed: u64, duration: Duration) -> RunReport {
    let result = std::panic::catch_unwind(|| simulate(seed, duration));
    match result {
        Ok(report) => report,
        Err(panic) => {
            eprintln!(
                "simulation failed with seed {seed}; replay it with\n  DST_SEED={seed} DST_SECS={} cargo test -p diom-backend --lib dst_tests::simulated_cluster_stays_consistent -- --nocapture",
                duration.as_secs()
            );
            std::panic::resume_unwind(panic)
        }
    }
}

fn seeds() -> Vec<u64> {
    if let Some(seed) = env_u64("DST_SEED") {
        return vec![seed];
    }
    let count = env_u64("DST_SEEDS").unwrap_or(3);
    // new seeds every run, printed so that a failure can be replayed
    let base: u64 = rand::random();
    (0..count).map(|i| base.wrapping_add(i)).collect()
}

#[test]
fn simulated_cluster_stays_consistent() {
    let duration = Duration::from_secs(env_u64("DST_SECS").unwrap_or(20));
    for seed in seeds() {
        let started = std::time::Instant::now();
        let report = simulate_or_explain(seed, duration);
        eprintln!(
            "seed {seed}: {:?} simulated in {:?}",
            duration,
            started.elapsed()
        );
        if std::env::var_os("DST_TRACE").is_some() {
            for line in &report.trace {
                eprintln!("  {line}");
            }
        }
    }
}

#[test]
fn simulation_is_deterministic() {
    let seed = env_u64("DST_SEED").unwrap_or(7);
    let duration = Duration::from_secs(5);
    let first = simulate_or_explain(seed, duration);
    let second = simulate_or_explain(seed, duration);
    for (i, (a, b)) in first.trace.iter().zip(&second.trace).enumerate() {
        if a != b {
            for line in &first.trace[i.saturating_sub(15)..(i + 5).min(first.trace.len())] {
                eprintln!("first:  {line}");
            }
            for line in &second.trace[i.saturating_sub(15)..(i + 5).min(second.trace.len())] {
                eprintln!("second: {line}");
            }
        }
        assert_eq!(a, b, "runs of seed {seed} diverged at event {i}");
    }
    assert_eq!(first.trace.len(), second.trace.len());
    if let Err(err) = assert_same_state("first vs second", &first.final_state, &second.final_state)
    {
        panic!("runs of seed {seed} ended in different states: {err}");
    }
}
