//! Replica determinism. Every replica that applies the same raft log must end up byte for byte
//! identical, and a replica that installs a snapshot part way through and then replays the rest
//! of the log must end up identical to one that replayed everything.
//!
//! Each test builds independent replicas (separate fjall databases and module states, exactly as
//! `Store::new` wires them) and drives them through [`apply_module_request`], which is the same dispatch the
//! real state machine uses. Every request takes a round trip through the raft log encoding
//! separately for each replica, so anything that depends on in memory ordering after
//! deserialization (for example `HashMap` iteration order) shows up as divergence.
//!
//! The raft log itself must agree too. Each node encodes the entries it appends, a follower from
//! the copy it decoded off the network, so a request that encodes differently once decoded again
//! gives each node a different log.

use std::{collections::BTreeMap, io::Cursor, sync::Arc};

use diom_core::{Monotime, types::UnixTimestampMs};
use diom_operations::OpContext;
use fjall::{Database, Readable};
use fjall_utils::{Databases, SchemaManifest, StorageType};
use openraft::{
    RaftTypeConfig,
    entry::RaftEntry,
    type_config::alias::{LeaderIdOf, LogIdOf},
    vote::RaftLeaderId,
};
use proptest::prelude::*;
use tempfile::TempDir;

use super::{
    NodeId,
    applier::apply_module_request,
    handle::{Request, RequestWithContext, Response},
    logs::log_row_bytes,
    network::over_the_wire,
    raft::TypeConfig,
    serialized_state_machine::serialize_to_file,
    state_machine::Stores,
    test_workload::{Action, NamespaceLookup, WorkloadTracker, setup_requests, workload},
};
use crate::cfg::{DatabaseConfig, MemorySize};

const START_MS: i64 = 1_700_000_000_000;

type LogEntry = <TypeConfig as RaftTypeConfig>::Entry;

/// Every row of every keyspace of a replica, keyed by database and keyspace name.
pub(crate) type Dump = BTreeMap<(StorageType, String), Vec<(Vec<u8>, Vec<u8>)>>;

pub(crate) struct Replica {
    _dir: TempDir,
    pub(crate) stores: Stores,
    pub(crate) namespace_state: diom_namespace::State,
}

impl NamespaceLookup for Replica {
    fn namespace_state(&self) -> &diom_namespace::State {
        &self.namespace_state
    }
}

fn open_db(dir: &TempDir, filename: &str, time: &Monotime) -> Database {
    DatabaseConfig {
        path: dir.path().to_path_buf(),
        filename: filename.into(),
        cache_size: MemorySize::fjall_default_cache(),
        worker_threads: Some(1.try_into().unwrap()),
    }
    .database(time.clone(), "test")
    .expect("open database")
}

impl Replica {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let time = Monotime::initial();
        let persistent = open_db(&dir, "persistent", &time);
        let ephemeral = open_db(&dir, "ephemeral", &time);
        let databases = Databases::new(persistent.clone(), ephemeral);
        let meter = opentelemetry::global::meter("determinism-test");
        let stores = Stores {
            databases: databases.clone(),
            msgs_state: diom_msgs::State::init(
                persistent,
                diom_msgs::TopicPublishNotifier::new(),
                &meter,
            )
            .unwrap(),
            kv_state: diom_kv::State::init(databases.clone()).unwrap(),
            cache_state: diom_cache::State::init(databases.clone()).unwrap(),
            idempotency_state: diom_idempotency::State::init(databases.clone()).unwrap(),
            rate_limit_state: diom_rate_limit::State::init(databases.clone()).unwrap(),
            auth_token_state: diom_auth_token::State::init(databases.clone()).unwrap(),
            admin_auth_state: diom_admin_auth::State::init(databases.clone()).unwrap(),
        };
        let namespace_state = diom_namespace::State::init(databases).unwrap();
        Self {
            _dir: dir,
            stores,
            namespace_state,
        }
    }

    /// Apply a request as a follower would, decoding it from its log encoding first.
    pub(crate) async fn apply(&self, encoded: &[u8], ctx: &OpContext) -> Response {
        let request: Request = postcard::from_bytes(encoded).expect("decode request");
        apply_module_request(&self.stores, &self.namespace_state, ctx, request).await
    }

    /// Take a snapshot the way `Store` does, and return its serialized bytes.
    fn snapshot(&self) -> Vec<u8> {
        let dbs = &self.stores.databases;
        let target = |storage_type, db: &Database| {
            let keyspaces = db
                .list_keyspace_names()
                .into_iter()
                .map(|s| s.to_string())
                .collect();
            (storage_type, db.clone(), db.snapshot(), keyspaces)
        };
        let targets = vec![
            target(StorageType::Persistent, &dbs.persistent),
            target(StorageType::Ephemeral, &dbs.ephemeral),
        ];
        let mut out = Cursor::new(vec![]);
        serialize_to_file(targets, None, 0, &mut out).expect("serialize snapshot");
        out.into_inner()
    }

    /// Install a snapshot into this replica, as `Store::install_snapshot` does.
    fn install_snapshot(&self, bytes: Vec<u8>) {
        self.stores
            .load_snapshot(&mut Cursor::new(bytes), true)
            .expect("load snapshot");
    }

    /// Every key and value in every keyspace of both databases.
    pub(crate) fn dump(&self) -> Dump {
        dump_databases(&self.stores.databases)
    }
}

/// Every key and value in every keyspace of both databases.
pub(crate) fn dump_databases(dbs: &Databases) -> Dump {
    let mut out = BTreeMap::new();
    for (storage_type, db) in [
        (StorageType::Persistent, &dbs.persistent),
        (StorageType::Ephemeral, &dbs.ephemeral),
    ] {
        let schemas = SchemaManifest::load_from_db(db).expect("schema manifest");
        let snapshot = db.snapshot();
        for name in db.list_keyspace_names() {
            let name = name.to_string();
            let options = schemas.options_for_keyspace(&name);
            let keyspace = db.keyspace(&name, || options).expect("open keyspace");
            let rows = snapshot
                .iter(&keyspace)
                .map(|guard| {
                    let (k, v) = guard.into_inner().expect("read row");
                    (k.to_vec(), v.to_vec())
                })
                .collect::<Vec<_>>();
            // An empty keyspace and a missing one are the same state.
            if !rows.is_empty() {
                out.insert((storage_type, name), rows);
            }
        }
    }
    out
}

/// A raft log, holding requests in their encoded form with the context the leader assigned them.
pub(crate) struct Log {
    pub entries: Vec<(Vec<u8>, OpContext)>,
}

fn ctx(index: u64, now: UnixTimestampMs) -> OpContext {
    OpContext {
        timestamp: now,
        log_index: index,
        term: 1,
        feature_version: 0,
    }
}

/// Run `actions` against `leader`, recording the log it produces along with its responses.
///
/// Requests are materialized against the leader's state, like HTTP handlers do.
pub(crate) async fn record_log(leader: &Replica, actions: &[Action]) -> (Log, Vec<Response>) {
    let mut entries = vec![];
    let mut responses = vec![];
    let mut tracker = WorkloadTracker::default();
    let mut now = UnixTimestampMs::try_from_millisecond(START_MS).unwrap();

    let push = async |request: Request, now, entries: &mut Vec<_>| {
        let encoded = postcard::to_allocvec(&request).expect("encode request");
        let ctx = ctx(entries.len() as u64 + 1, now);
        let response = leader.apply(&encoded, &ctx).await;
        entries.push((encoded, ctx));
        response
    };

    for request in setup_requests() {
        responses.push(push(request, now, &mut entries).await);
    }

    for action in actions {
        if let Action::Tick { ms } = action {
            now += diom_core::types::DurationMs::from(*ms);
            continue;
        }
        let Some((request, origin)) = tracker.materialize(action, leader, now) else {
            continue;
        };
        let response = push(request, now, &mut entries).await;
        tracker.observe(&origin, &response);
        responses.push(response);
    }
    (Log { entries }, responses)
}

/// Assert two response lists are equal, compared structurally (a `HashMap` in a response may
/// serialize in any order), and on failure say which entry first differs.
#[allow(clippy::disallowed_types)]
fn assert_same_responses(
    what: &str,
    log: &Log,
    left: &[Response],
    right: &[Response],
) -> Result<(), TestCaseError> {
    let json = |r: &Response| serde_json::to_value(r).expect("response to json");
    let offset = log.entries.len() - left.len();
    for (i, (l, r)) in left.iter().zip(right).enumerate() {
        let (l, r) = (json(l), json(r));
        if l != r {
            let request: Request = postcard::from_bytes(&log.entries[offset + i].0).unwrap();
            prop_assert!(
                false,
                "{what}: response {i} differs\n  request: {request:?}\n  left:  {l}\n  right: {r}"
            );
        }
    }
    prop_assert_eq!(
        left.len(),
        right.len(),
        "{}: different number of responses",
        what
    );
    Ok(())
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Assert two dumps are equal, and on failure say where they first differ.
pub(crate) fn assert_same_state(
    what: &str,
    left: &Dump,
    right: &Dump,
) -> Result<(), TestCaseError> {
    let left_keys: Vec<_> = left.keys().collect();
    let right_keys: Vec<_> = right.keys().collect();
    prop_assert_eq!(&left_keys, &right_keys, "{}: keyspaces differ", what);
    for (name, l) in left {
        let r = &right[name];
        for (i, (lr, rr)) in l.iter().zip(r.iter()).enumerate() {
            prop_assert!(
                lr == rr,
                "{what}: keyspace {name:?} row {i} differs\n  left:  {} => {}\n  right: {} => {}",
                hex(&lr.0),
                hex(&lr.1),
                hex(&rr.0),
                hex(&rr.1),
            );
        }
        prop_assert_eq!(
            l.len(),
            r.len(),
            "{}: keyspace {:?} has a different number of rows",
            what,
            name
        );
    }
    Ok(())
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

async fn check_replicas_agree(actions: Vec<Action>) -> Result<(), TestCaseError> {
    let leader = Replica::new();
    let (log, leader_responses) = record_log(&leader, &actions).await;

    let follower = Replica::new();
    let mut follower_responses = vec![];
    for (encoded, ctx) in &log.entries {
        follower_responses.push(follower.apply(encoded, ctx).await);
    }

    assert_same_responses(
        "leader vs follower",
        &log,
        &leader_responses,
        &follower_responses,
    )?;
    assert_same_state("leader vs follower", &leader.dump(), &follower.dump())
}

/// The log entry a leader appends for a request, at `ctx`'s index.
fn log_entry(request: Request, ctx: &OpContext) -> LogEntry {
    let leader = LeaderIdOf::<TypeConfig>::new(ctx.term, NodeId::from(1));
    let log_id = LogIdOf::<TypeConfig>::new(leader.to_committed(), ctx.log_index);
    LogEntry::new_normal(
        log_id,
        Arc::new(RequestWithContext {
            inner: request,
            timestamp: ctx.timestamp,
            context: None,
        }),
    )
}

/// Every node writes each log entry itself, the leader from the request it built and a follower
/// from the copy it decoded off the network, and both must store the same bytes.
async fn check_log_rows_agree(actions: Vec<Action>) -> Result<(), TestCaseError> {
    let leader = Replica::new();
    let (log, _) = record_log(&leader, &actions).await;
    for (i, (encoded, ctx)) in log.entries.iter().enumerate() {
        // decoded afresh, like a request the leader's HTTP handler received
        let request: Request = postcard::from_bytes(encoded).expect("decode request");
        let entry = log_entry(request, ctx);
        let leader_row = log_row_bytes(&entry);
        let follower_row = log_row_bytes(&over_the_wire(entry.clone()));
        prop_assert!(
            leader_row == follower_row,
            "log entry {i} is stored differently on the leader and a follower\n  entry:    {entry:?}\n  leader:   {}\n  follower: {}",
            hex(&leader_row),
            hex(&follower_row),
        );
    }
    Ok(())
}

async fn check_snapshot_then_replay(
    actions: Vec<Action>,
    split: prop::sample::Index,
    lag: prop::sample::Index,
) -> Result<(), TestCaseError> {
    let leader = Replica::new();
    let (log, leader_responses) = record_log(&leader, &actions).await;
    let split = split.index(log.entries.len() + 1);

    // A replica that applied the first part of the log, and takes a snapshot.
    let source = Replica::new();
    for (encoded, ctx) in &log.entries[..split] {
        source.apply(encoded, ctx).await;
    }

    // A lagging follower. It applied an earlier part of the same log (so any state it caches in
    // memory refers to the same topics and keys), then installs that snapshot and replays the rest.
    let target = Replica::new();
    for (encoded, ctx) in &log.entries[..lag.index(split + 1)] {
        target.apply(encoded, ctx).await;
    }
    target.install_snapshot(source.snapshot());
    let mut target_responses = vec![];
    for (encoded, ctx) in &log.entries[split..] {
        target_responses.push(target.apply(encoded, ctx).await);
    }

    assert_same_responses(
        &format!("leader vs snapshot+replay (split at {split})"),
        &log,
        &leader_responses[split..],
        &target_responses,
    )?;
    assert_same_state(
        &format!("leader vs snapshot+replay (split at {split})"),
        &leader.dump(),
        &target.dump(),
    )
}

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|c| c.parse().ok())
            .unwrap_or(24),
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    /// Two replicas applying the same log produce the same responses and the same bytes on disk.
    #[test]
    fn replicas_applying_the_same_log_agree(actions in workload(120)) {
        runtime().block_on(check_replicas_agree(actions))?;
    }

    /// The leader and its followers store every log entry as the same bytes.
    #[test]
    fn leader_and_followers_store_the_same_log(actions in workload(120)) {
        runtime().block_on(check_log_rows_agree(actions))?;
    }

    /// Installing a snapshot taken at any point, then replaying the rest of the log, gives the
    /// same state as replaying the whole log, even on a node that had diverged state before.
    #[test]
    fn snapshot_then_replay_matches_full_replay(
        actions in workload(120),
        split in any::<prop::sample::Index>(),
        lag in any::<prop::sample::Index>(),
    ) {
        runtime().block_on(check_snapshot_then_replay(actions, split, lag))?;
    }
}
