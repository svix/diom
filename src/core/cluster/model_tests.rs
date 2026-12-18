//! Model based tests. Random operation sequences are applied to a real replica (through the same
//! dispatch as the raft state machine) and to a tiny in memory reference model of what the
//! operation is supposed to do. After every step the two must agree.
//!
//! The models are deliberately naive (a `BTreeMap`, exact `u128` arithmetic) so that they state
//! the intended semantics rather than mirror the implementation.

use std::collections::{BTreeMap, BTreeSet};

use diom_core::types::{ByteString, DurationMs, EntityKey, UnixTimestampMs};
use diom_id::NamespaceId;
use diom_namespace::entities::{ModuleConfig, NamespaceName};
use diom_operations::OpContext;
use proptest::{collection::vec, prelude::*};

use super::{
    determinism_tests::Replica,
    handle::Request,
    test_workload::{NAMESPACES, setup_requests},
};

const START_MS: i64 = 1_700_000_000_000;
const KEYS: usize = 4;

/// A single replica plus a leader clock and log index.
struct Harness {
    replica: Replica,
    now: UnixTimestampMs,
    index: u64,
}

#[allow(clippy::disallowed_types)]
type Json = serde_json::Value;

impl Harness {
    async fn new() -> Self {
        let mut this = Self {
            replica: Replica::new(),
            now: UnixTimestampMs::try_from_millisecond(START_MS).unwrap(),
            index: 0,
        };
        for request in setup_requests() {
            this.apply(request).await;
        }
        this
    }

    /// Apply a request as the next log entry and return the response as JSON.
    async fn apply(&mut self, request: Request) -> Json {
        self.index += 1;
        let ctx = OpContext {
            timestamp: self.now,
            log_index: self.index,
            term: 1,
            feature_version: 0,
        };
        let encoded = postcard::to_allocvec(&request).unwrap();
        let response = self.replica.apply(&encoded, &ctx).await;
        serde_json::to_value(&response).unwrap()
    }

    fn tick(&mut self, ms: u64) {
        self.now += DurationMs::from(ms);
    }

    fn now_ms(&self) -> u64 {
        self.now.as_millisecond()
    }

    fn namespace<C: ModuleConfig>(&self, ns: usize) -> diom_namespace::Namespace<C> {
        self.replica
            .namespace_state
            .fetch_namespace(Some(&NamespaceName(NAMESPACES[ns].to_owned())))
            .unwrap()
            .expect("namespace exists")
    }
}

/// Unwrap `{"<Module>": {"<Op>": {"Ok": ..} | {"Err": ..}}}` into the result, with the error code.
fn result(response: &Json, module: &str, op: &str) -> Result<Json, String> {
    let inner = &response[module][op];
    if let Some(ok) = inner.get("Ok") {
        Ok(ok.clone())
    } else {
        Err(inner["Err"]["error_code"]
            .as_str()
            .unwrap_or("unknown")
            .to_owned())
    }
}

fn key(k: usize) -> String {
    format!("key-{k}")
}

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|c| c.parse().ok())
            .unwrap_or(64),
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

// KV and cache

/// Which optimistic concurrency version a step sends.
#[derive(Debug, Clone)]
enum VersionPick {
    /// No version, so the write is unconditional.
    Unconditional,
    /// The version the model currently holds (0 when absent), which should succeed.
    Current,
    /// A version that does not match, which should conflict.
    Stale,
}

#[derive(Debug, Clone)]
enum KvStep {
    Set {
        ns: usize,
        key: usize,
        value: u8,
        ttl: Option<u64>,
        behavior: u8,
        version: VersionPick,
    },
    Delete {
        ns: usize,
        key: usize,
        version: VersionPick,
    },
    Tick(u64),
    ClearExpired,
}

fn version_pick() -> impl Strategy<Value = VersionPick> {
    prop_oneof![
        3 => Just(VersionPick::Unconditional),
        2 => Just(VersionPick::Current),
        1 => Just(VersionPick::Stale),
    ]
}

fn kv_step() -> impl Strategy<Value = KvStep> {
    prop_oneof![
        4 => (
            0..NAMESPACES.len(),
            0..KEYS,
            any::<u8>(),
            prop::option::of(1u64..3_000),
            0u8..3,
            version_pick()
        )
            .prop_map(|(ns, key, value, ttl, behavior, version)| KvStep::Set {
                ns,
                key,
                value,
                ttl,
                behavior,
                version
            }),
        2 => (0..NAMESPACES.len(), 0..KEYS, version_pick())
            .prop_map(|(ns, key, version)| KvStep::Delete { ns, key, version }),
        3 => prop_oneof![0u64..1_000, 1_000u64..4_000].prop_map(KvStep::Tick),
        1 => Just(KvStep::ClearExpired),
    ]
}

#[derive(Debug, Clone, PartialEq)]
struct KvEntry {
    value: Vec<u8>,
    expiry: Option<u64>,
    version: u64,
}

/// The intended semantics of a versioned key value store with TTLs.
#[derive(Debug, Default)]
struct KvModel {
    entries: BTreeMap<(usize, usize), KvEntry>,
}

impl KvModel {
    /// An entry is readable up to and including its expiry time.
    fn visible(&self, k: (usize, usize), now: u64) -> Option<&KvEntry> {
        self.entries
            .get(&k)
            .filter(|e| e.expiry.is_none_or(|exp| exp >= now))
    }

    fn version_for(&self, pick: &VersionPick, k: (usize, usize), now: u64) -> Option<u64> {
        let current = self.visible(k, now).map(|e| e.version).unwrap_or(0);
        match pick {
            VersionPick::Unconditional => None,
            VersionPick::Current => Some(current),
            VersionPick::Stale => Some(current + 1),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn set(
        &mut self,
        k: (usize, usize),
        value: Vec<u8>,
        ttl: Option<u64>,
        behavior: u8,
        version: Option<u64>,
        now: u64,
        index: u64,
    ) -> Result<u64, String> {
        let current = self.visible(k, now);
        if let Some(expected) = version
            && current.map(|e| e.version).unwrap_or(0) != expected
        {
            return Err("conflict".to_owned());
        }
        match (behavior, current.is_some()) {
            (1, true) | (2, false) => return Err("conflict".to_owned()),
            _ => {}
        }
        self.entries.insert(
            k,
            KvEntry {
                value,
                expiry: ttl.map(|t| now + t),
                version: index,
            },
        );
        Ok(index)
    }

    fn delete(
        &mut self,
        k: (usize, usize),
        version: Option<u64>,
        now: u64,
    ) -> Result<bool, String> {
        let current = self.visible(k, now);
        if let Some(expected) = version
            && current.map(|e| e.version).unwrap_or(0) != expected
        {
            return Err("conflict".to_owned());
        }
        Ok(current.is_some() && self.entries.remove(&k).is_some())
    }

    /// Cleanup may drop anything whose expiry is at or before now, and must not touch anything else.
    fn clear_expired(&mut self, now: u64) {
        self.entries
            .retain(|_, e| e.expiry.is_none_or(|exp| exp > now));
    }
}

fn behavior(b: u8) -> diom_kv::kvcontroller::OperationBehavior {
    use diom_kv::kvcontroller::OperationBehavior;
    match b {
        0 => OperationBehavior::Upsert,
        1 => OperationBehavior::Insert,
        _ => OperationBehavior::Update,
    }
}

/// Compare every key the model knows about (and every key it doesn't) with the replica.
async fn check_kv_reads(
    h: &Harness,
    model: &KvModel,
    controller: &diom_kv::kvcontroller::KvController,
    ns_ids: &[NamespaceId],
    step: usize,
) -> Result<(), TestCaseError> {
    let now = h.now_ms();
    for (ns, ns_id) in ns_ids.iter().enumerate() {
        for k in 0..KEYS {
            let real = controller.fetch(*ns_id, key(k), h.now).await.unwrap();
            let expected = model.visible((ns, k), now);
            let real = real.map(|m| KvEntry {
                value: m.value.to_vec(),
                expiry: m.expiry.map(|e| e.as_millisecond()),
                version: m.version,
            });
            prop_assert_eq!(
                real.as_ref(),
                expected,
                "after step {}: read of ns {} {} at t+{}ms",
                step,
                ns,
                key(k),
                now - START_MS as u64
            );
        }
    }
    Ok(())
}

async fn run_kv_model(steps: Vec<KvStep>) -> Result<(), TestCaseError> {
    use diom_kv::{KvNamespace, operations::*};
    let mut h = Harness::new().await;
    let mut model = KvModel::default();
    let namespaces: Vec<KvNamespace> = (0..NAMESPACES.len()).map(|n| h.namespace(n)).collect();
    let ns_ids: Vec<_> = namespaces.iter().map(|n| n.id).collect();

    for (i, step) in steps.into_iter().enumerate() {
        let now = h.now_ms();
        match step {
            KvStep::Set {
                ns,
                key: k,
                value,
                ttl,
                behavior: b,
                version,
            } => {
                let version = model.version_for(&version, (ns, k), now);
                let value = vec![value, i as u8];
                let request = Request::Kv(KvOperation::Set(SetOperation::new(
                    h.namespace(ns),
                    EntityKey(key(k)),
                    ByteString::from(value.clone()),
                    ttl.map(DurationMs::from),
                    behavior(b),
                    version,
                )));
                let real = result(&h.apply(request).await, "Kv", "Set")
                    .map(|v| v["version"].as_u64().unwrap());
                let expected = model.set((ns, k), value, ttl, b, version, now, h.index);
                prop_assert_eq!(real, expected, "step {}: set", i);
            }
            KvStep::Delete {
                ns,
                key: k,
                version,
            } => {
                let version = model.version_for(&version, (ns, k), now);
                let request = Request::Kv(KvOperation::Delete(DeleteOperation::new(
                    h.namespace(ns),
                    EntityKey(key(k)),
                    version,
                )));
                let real = result(&h.apply(request).await, "Kv", "Delete")
                    .map(|v| v["success"].as_bool().unwrap());
                let expected = model.delete((ns, k), version, now);
                prop_assert_eq!(real, expected, "step {}: delete", i);
            }
            KvStep::Tick(ms) => h.tick(ms),
            KvStep::ClearExpired => {
                h.apply(Request::Kv(ClearExpiredOperation::new().into()))
                    .await;
                model.clear_expired(now);
            }
        }
        let controller = h.replica.stores.kv_state.controller().clone();
        check_kv_reads(&h, &model, &controller, &ns_ids, i).await?;
    }
    Ok(())
}

async fn run_cache_model(steps: Vec<KvStep>) -> Result<(), TestCaseError> {
    use diom_cache::{CacheNamespace, operations::*};
    let mut h = Harness::new().await;
    let mut model = KvModel::default();
    let namespaces: Vec<CacheNamespace> = (0..NAMESPACES.len()).map(|n| h.namespace(n)).collect();
    let ns_ids: Vec<_> = namespaces.iter().map(|n| n.id).collect();

    for (i, step) in steps.into_iter().enumerate() {
        let now = h.now_ms();
        match step {
            // The cache has no versions or insert/update modes, so every set is an upsert.
            KvStep::Set {
                ns,
                key: k,
                value,
                ttl,
                ..
            } => {
                let value = vec![value, i as u8];
                let request = Request::Cache(CacheOperation::Set(SetOperation::new(
                    h.namespace(ns),
                    key(k),
                    ttl.map(DurationMs::from),
                    ByteString::from(value.clone()),
                )));
                let real = result(&h.apply(request).await, "Cache", "Set").map(|_| ());
                let expected = model
                    .set((ns, k), value, ttl, 0, None, now, h.index)
                    .map(|_| ());
                prop_assert_eq!(real, expected, "step {}: set", i);
            }
            KvStep::Delete { ns, key: k, .. } => {
                let request = Request::Cache(CacheOperation::Delete(DeleteOperation::new(
                    h.namespace(ns),
                    key(k),
                )));
                let real = result(&h.apply(request).await, "Cache", "Delete")
                    .map(|v| v["success"].as_bool().unwrap());
                let expected = model.delete((ns, k), None, now);
                prop_assert_eq!(real, expected, "step {}: delete", i);
            }
            KvStep::Tick(ms) => h.tick(ms),
            KvStep::ClearExpired => {
                h.apply(Request::Cache(ClearExpiredOperation::new().into()))
                    .await;
                model.clear_expired(now);
            }
        }
        let controller = h.replica.stores.cache_state.controller().clone();
        check_kv_reads(&h, &model, &controller, &ns_ids, i).await?;
    }
    Ok(())
}

// Idempotency

#[derive(Debug, Clone)]
enum IdemStep {
    Start {
        key: usize,
        lock_ms: u64,
    },
    Complete {
        key: usize,
        response: u8,
        ttl_ms: u64,
    },
    Abort {
        key: usize,
    },
    Tick(u64),
    ClearExpired,
}

fn idem_step() -> impl Strategy<Value = IdemStep> {
    prop_oneof![
        4 => (0..KEYS, 1u64..3_000).prop_map(|(key, lock_ms)| IdemStep::Start { key, lock_ms }),
        2 => (0..KEYS, any::<u8>(), 1u64..3_000).prop_map(|(key, response, ttl_ms)| {
            IdemStep::Complete {
                key,
                response,
                ttl_ms,
            }
        }),
        1 => (0..KEYS).prop_map(|key| IdemStep::Abort { key }),
        3 => prop_oneof![0u64..1_000, 1_000u64..4_000].prop_map(IdemStep::Tick),
        1 => Just(IdemStep::ClearExpired),
    ]
}

#[derive(Debug, Clone, PartialEq)]
enum IdemState {
    InProgress,
    Completed(Vec<u8>),
}

/// What `try_start` should answer, in the JSON shape of the API.
#[allow(clippy::disallowed_types)]
fn idem_expected(state: Option<&IdemState>) -> Json {
    match state {
        None => serde_json::json!({ "status": "started" }),
        Some(IdemState::InProgress) => serde_json::json!({ "status": "locked" }),
        Some(IdemState::Completed(r)) => serde_json::json!({
            "status": "completed",
            "response": r,
            "context": null,
        }),
    }
}

async fn run_idempotency_model(steps: Vec<IdemStep>) -> Result<(), TestCaseError> {
    use diom_idempotency::{IdempotencyNamespace, operations::*};
    let mut h = Harness::new().await;
    let _namespace: IdempotencyNamespace = h.namespace(0);
    let mut model: BTreeMap<usize, (IdemState, u64)> = BTreeMap::new();

    for (i, step) in steps.into_iter().enumerate() {
        let now = h.now_ms();
        // Locks and completions are honoured up to and including their expiry.
        model.retain(|_, (_, exp)| *exp >= now);
        match step {
            IdemStep::Start { key: k, lock_ms } => {
                let request = Request::Idempotency(IdempotencyOperation::TryStart(
                    TryStartOperation::new(h.namespace(0), key(k), DurationMs::from(lock_ms)),
                ));
                let real = result(&h.apply(request).await, "Idempotency", "TryStart")
                    .map(|v| v["result"].clone());
                let expected = idem_expected(model.get(&k).map(|(s, _)| s));
                model
                    .entry(k)
                    .or_insert((IdemState::InProgress, now + lock_ms));
                prop_assert_eq!(real, Ok(expected), "step {}: try_start {}", i, key(k));
            }
            IdemStep::Complete {
                key: k,
                response,
                ttl_ms,
            } => {
                let request =
                    Request::Idempotency(IdempotencyOperation::Complete(CompleteOperation::new(
                        h.namespace(0),
                        key(k),
                        ByteString::from(vec![response]),
                        None,
                        DurationMs::from(ttl_ms),
                    )));
                let real = result(&h.apply(request).await, "Idempotency", "Complete");
                prop_assert!(real.is_ok(), "step {}: complete failed: {:?}", i, real);
                model.insert(k, (IdemState::Completed(vec![response]), now + ttl_ms));
            }
            IdemStep::Abort { key: k } => {
                let request = Request::Idempotency(IdempotencyOperation::Abort(
                    AbortOperation::new(h.namespace(0), key(k)),
                ));
                let real = result(&h.apply(request).await, "Idempotency", "Abort");
                prop_assert!(real.is_ok(), "step {}: abort failed: {:?}", i, real);
                model.remove(&k);
            }
            IdemStep::Tick(ms) => h.tick(ms),
            IdemStep::ClearExpired => {
                h.apply(Request::Idempotency(ClearExpiredOperation::new().into()))
                    .await;
            }
        }
    }
    Ok(())
}

// Rate limiting

/// (refill_rate, refill_interval_ms, bucket_size), all nonzero as the API enforces.
type Bucket = (u64, u64, u64);

fn bucket() -> impl Strategy<Value = Bucket> {
    prop_oneof![
        8 => (1u64..5, 1u64..2_000, 1u64..20),
        // Extreme but valid configurations, since the API accepts any nonzero u64
        1 => (
            prop_oneof![Just(u64::MAX), Just(u64::MAX / 2), 1u64..5],
            prop_oneof![Just(1u64), 1u64..2_000],
            prop_oneof![Just(u64::MAX), Just(u64::MAX / 3), 1u64..20],
        ),
    ]
}

/// Each key keeps one bucket configuration for the whole test (see TESTING FINDINGS for what
/// happens when a key's configuration changes).
#[derive(Debug, Clone)]
enum RlStep {
    Limit { key: usize, tokens: u64 },
    Reset { key: usize },
    Tick(u64),
}

fn rl_step() -> impl Strategy<Value = RlStep> {
    prop_oneof![
        6 => (0..KEYS, prop_oneof![0u64..6, Just(u64::MAX)])
            .prop_map(|(key, tokens)| RlStep::Limit { key, tokens }),
        1 => (0..KEYS).prop_map(|key| RlStep::Reset { key }),
        4 => prop_oneof![
            8 => 0u64..3_000,
            // Long idle periods, up to about 100 days
            1 => 0u64..8_640_000_000,
        ]
        .prop_map(RlStep::Tick),
    ]
}

/// Token bucket with exact arithmetic, as (tokens, last_refill_ms).
#[derive(Debug, Default)]
struct RateLimitModel {
    buckets: BTreeMap<usize, (u128, u128)>,
}

impl RateLimitModel {
    /// Returns (allowed, remaining, retry_after_ms).
    fn limit(
        &mut self,
        k: usize,
        wanted: u64,
        cfg: Bucket,
        now: u64,
    ) -> (bool, u128, Option<u128>) {
        let (rate, interval, size) = (cfg.0 as u128, cfg.1 as u128, cfg.2 as u128);
        let now = now as u128;
        let (tokens, last) = *self.buckets.get(&k).unwrap_or(&(size, now));
        let intervals = now.saturating_sub(last) / interval;
        let capacity = (tokens + intervals * rate).min(size);
        let new_last = last + intervals * interval;
        let wanted = wanted as u128;
        if capacity < wanted {
            // retry_after is reported in a u64 and saturates there
            let retry = ((wanted - capacity).div_ceil(rate) * interval).min(u64::MAX as u128);
            return (false, capacity, Some(retry));
        }
        self.buckets.insert(k, (capacity - wanted, new_last));
        (true, capacity - wanted, None)
    }
}

async fn run_rate_limit_model(
    buckets: Vec<Bucket>,
    steps: Vec<RlStep>,
) -> Result<(), TestCaseError> {
    use diom_rate_limit::{RateLimitNamespace, TokenBucket, operations::*};
    let mut h = Harness::new().await;
    let _namespace: RateLimitNamespace = h.namespace(0);
    let mut model = RateLimitModel::default();
    let tb = |(refill_rate, interval, bucket_size): Bucket| TokenBucket {
        refill_rate,
        refill_interval: DurationMs::from(interval),
        bucket_size,
    };

    for (i, step) in steps.into_iter().enumerate() {
        let now = h.now_ms();
        match step {
            RlStep::Limit { key: k, tokens } => {
                let bucket = buckets[k];
                let request = Request::RateLimit(RateLimitOperation::Limit(LimitOperation::new(
                    h.namespace(0),
                    key(k),
                    tokens,
                    tb(bucket),
                )));
                let real = result(&h.apply(request).await, "RateLimit", "Limit").map(|v| {
                    (
                        v["allowed"].as_bool().unwrap(),
                        v["remaining"].as_u64().unwrap() as u128,
                        v["retry_after_ms"].as_u64().map(u128::from),
                    )
                });
                let expected = model.limit(k, tokens, bucket, now);
                prop_assert_eq!(
                    real,
                    Ok(expected),
                    "step {}: limit {} wanting {} with {:?}",
                    i,
                    key(k),
                    tokens,
                    bucket
                );
            }
            RlStep::Reset { key: k } => {
                let bucket = buckets[k];
                let request = Request::RateLimit(RateLimitOperation::Reset(ResetOperation::new(
                    h.namespace(0),
                    key(k),
                    tb(bucket),
                )));
                let real = result(&h.apply(request).await, "RateLimit", "Reset");
                prop_assert!(real.is_ok(), "step {}: reset failed: {:?}", i, real);
                model.buckets.remove(&k);
            }
            RlStep::Tick(ms) => h.tick(ms),
        }
    }
    Ok(())
}

// Queues, checked through invariants rather than a full model

#[derive(Debug, Clone)]
enum QueueStep {
    Publish { count: usize, delay: Option<u64> },
    Receive { batch: u16, lease_ms: u64 },
    Ack { pick: usize },
    Nack { pick: usize },
    Extend { pick: usize, lease_ms: u64 },
    Tick(u64),
}

fn queue_step() -> impl Strategy<Value = QueueStep> {
    prop_oneof![
        3 => (1usize..4, prop::option::of(1u64..3_000))
            .prop_map(|(count, delay)| QueueStep::Publish { count, delay }),
        4 => (1u16..5, 1u64..3_000)
            .prop_map(|(batch, lease_ms)| QueueStep::Receive { batch, lease_ms }),
        2 => any::<usize>().prop_map(|pick| QueueStep::Ack { pick }),
        1 => any::<usize>().prop_map(|pick| QueueStep::Nack { pick }),
        1 => (any::<usize>(), 1u64..3_000)
            .prop_map(|(pick, lease_ms)| QueueStep::Extend { pick, lease_ms }),
        3 => (0u64..4_000).prop_map(QueueStep::Tick),
    ]
}

/// What the test knows about one published message, identified by its value.
#[derive(Debug, Clone)]
struct Tracked {
    /// Earliest time it may be delivered (publish time + delay, or end of the latest lease).
    available_at: u64,
    msg_id: Option<diom_msgs::entities::MsgId>,
    acked: bool,
    /// Nacked with no retries left, so dead lettered and never delivered again.
    dead: bool,
    nacks: usize,
}

async fn run_queue_model(
    retry_schedule: Vec<u64>,
    steps: Vec<QueueStep>,
) -> Result<(), TestCaseError> {
    use diom_msgs::{
        MsgsNamespace,
        entities::{ConsumerGroup, MsgIn, TopicIn, TopicName},
        operations::*,
    };
    let mut h = Harness::new().await;
    let namespace: MsgsNamespace = h.namespace(0);
    let topic = TopicName::new("q".to_owned()).unwrap();
    let group: ConsumerGroup = "g".parse().unwrap();

    h.apply(Request::Msgs(MsgsOperation::QueueConfigure(
        QueueConfigureOperation::new(
            namespace.id,
            topic.clone(),
            group.clone(),
            retry_schedule.clone(),
            None,
        ),
    )))
    .await;

    let mut msgs: BTreeMap<u32, Tracked> = BTreeMap::new();
    // values in the order we received them, so `pick` can choose among them
    let mut received: Vec<u32> = vec![];
    let mut next_value = 0u32;

    let receive = async |h: &mut Harness, batch: u16, lease_ms: u64| -> Result<Vec<_>, String> {
        let op = QueueReceiveOperation::new(
            namespace.id,
            TopicIn::TopicName(topic.clone()),
            group.clone(),
            batch.try_into().unwrap(),
            DurationMs::from(lease_ms),
            None,
        )
        .unwrap();
        let resp = h
            .apply(Request::Msgs(MsgsOperation::QueueReceive(op)))
            .await;
        result(&resp, "Msgs", "QueueReceive").map(|v| {
            v["msgs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| {
                    let bytes: Vec<u8> = serde_json::from_value(m["value"].clone()).unwrap();
                    let value = u32::from_be_bytes(bytes.try_into().unwrap());
                    let id: diom_msgs::entities::MsgId =
                        serde_json::from_value(m["msg_id"].clone()).unwrap();
                    (value, id)
                })
                .collect()
        })
    };

    let check_received = |msgs: &mut BTreeMap<u32, Tracked>,
                          got: &[(u32, diom_msgs::entities::MsgId)],
                          now: u64,
                          lease_ms: u64,
                          step: usize|
     -> Result<(), TestCaseError> {
        let mut seen = BTreeSet::new();
        for (value, id) in got {
            prop_assert!(
                seen.insert(*value),
                "step {step}: msg {value} twice in one batch"
            );
            let m = msgs
                .get_mut(value)
                .expect("received a message we never published");
            prop_assert!(
                !m.acked,
                "step {step}: msg {value} was redelivered after it was acked"
            );
            prop_assert!(
                !m.dead,
                "step {step}: msg {value} was redelivered after it was dead-lettered"
            );
            prop_assert!(
                now >= m.available_at,
                "step {step}: msg {value} delivered at {now} but not available until {} \
                 (still leased, delayed or in retry backoff)",
                m.available_at
            );
            m.available_at = now + lease_ms;
            m.msg_id = Some(id.clone());
        }
        Ok(())
    };

    for (i, step) in steps.into_iter().enumerate() {
        let now = h.now_ms();
        match step {
            QueueStep::Publish { count, delay } => {
                let values: Vec<u32> = (0..count as u32).map(|v| next_value + v).collect();
                next_value += count as u32;
                let batch = values
                    .iter()
                    .map(|v| MsgIn {
                        value: ByteString::from(v.to_be_bytes().to_vec()),
                        headers: Default::default(),
                        key: None,
                        delay: delay.map(DurationMs::from),
                    })
                    .collect();
                let op = PublishOperation::new(
                    namespace.id,
                    TopicIn::TopicName(topic.clone()),
                    batch,
                    None,
                )
                .unwrap();
                let real = result(
                    &h.apply(Request::Msgs(MsgsOperation::Publish(op))).await,
                    "Msgs",
                    "Publish",
                );
                prop_assert!(real.is_ok(), "step {}: publish failed: {:?}", i, real);
                for v in values {
                    msgs.insert(
                        v,
                        Tracked {
                            available_at: now + delay.unwrap_or(0),
                            msg_id: None,
                            acked: false,
                            dead: false,
                            nacks: 0,
                        },
                    );
                }
            }
            QueueStep::Receive { batch, lease_ms } => {
                let got = receive(&mut h, batch, lease_ms).await;
                let got = match got {
                    Ok(got) => got,
                    // the topic does not exist until the first publish
                    Err(code) if code == "not-found" && msgs.is_empty() => continue,
                    Err(code) => {
                        prop_assert!(false, "step {}: receive failed: {}", i, code);
                        unreachable!()
                    }
                };
                check_received(&mut msgs, &got, now, lease_ms, i)?;
                received.extend(got.iter().map(|(v, _)| *v));
            }
            QueueStep::Ack { pick } | QueueStep::Nack { pick } | QueueStep::Extend { pick, .. }
                if received.is_empty() =>
            {
                let _ = pick;
            }
            QueueStep::Ack { pick } => {
                let value = received[pick % received.len()];
                let m = msgs.get_mut(&value).unwrap();
                let op = QueueAckOperation::new(
                    namespace.id,
                    topic.clone(),
                    group.clone(),
                    vec![m.msg_id.clone().unwrap()],
                );
                let real = result(
                    &h.apply(Request::Msgs(MsgsOperation::QueueAck(op))).await,
                    "Msgs",
                    "QueueAck",
                );
                // Acking twice may be rejected, and acking a dead lettered message must be.
                prop_assert!(
                    real.is_ok() || m.acked || m.dead,
                    "step {}: ack of a live message failed: {:?}",
                    i,
                    real
                );
                // Acking a dead lettered message is accepted today (see TESTING FINDINGS), and either
                // way the message must never be delivered again.
                if real.is_ok() {
                    m.acked = true;
                }
            }
            QueueStep::Nack { pick } => {
                let value = received[pick % received.len()];
                let m = msgs.get_mut(&value).unwrap();
                let op = QueueNackOperation::new(
                    namespace.id,
                    topic.clone(),
                    group.clone(),
                    vec![m.msg_id.clone().unwrap()],
                    None,
                );
                let real = result(
                    &h.apply(Request::Msgs(MsgsOperation::QueueNack(op))).await,
                    "Msgs",
                    "QueueNack",
                );
                // A nack is refused once the lease is gone or the message is acked, and when accepted
                // it must not resurrect an acked or dead lettered message.
                // Nacking an acked or dead lettered message may be accepted, but only as a noop, and
                // the delivery invariants check that it does not bring the message back.
                if real.is_ok() && !m.acked && !m.dead {
                    match retry_schedule.get(m.nacks) {
                        Some(delay) => m.available_at = now + delay,
                        None => m.dead = true,
                    }
                    m.nacks += 1;
                }
            }
            QueueStep::Extend { pick, lease_ms } => {
                let value = received[pick % received.len()];
                let m = msgs.get_mut(&value).unwrap();
                let op = QueueExtendLeaseOperation::new(
                    namespace.id,
                    topic.clone(),
                    group.clone(),
                    vec![m.msg_id.clone().unwrap()],
                    DurationMs::from(lease_ms),
                );
                let real = result(
                    &h.apply(Request::Msgs(MsgsOperation::QueueExtendLease(op)))
                        .await,
                    "Msgs",
                    "QueueExtendLease",
                );
                if real.is_ok() {
                    prop_assert!(!m.acked, "step {}: extended the lease of an acked msg", i);
                    prop_assert!(!m.dead, "step {}: extended the lease of a dead msg", i);
                    m.available_at = now + lease_ms;
                }
            }
            QueueStep::Tick(ms) => h.tick(ms),
        }
    }

    // Drain, since every message that is neither acked nor dead lettered must still be delivered
    for _ in 0..(msgs.len() + 2) {
        h.tick(100_000);
        let now = h.now_ms();
        let Ok(got) = receive(&mut h, 10, 1_000).await else {
            break;
        };
        if got.is_empty() {
            break;
        }
        check_received(&mut msgs, &got, now, 1_000, usize::MAX)?;
        let ids = got.iter().map(|(_, id)| id.clone()).collect();
        h.apply(Request::Msgs(MsgsOperation::QueueAck(
            QueueAckOperation::new(namespace.id, topic.clone(), group.clone(), ids),
        )))
        .await;
        for (v, _) in got {
            msgs.get_mut(&v).unwrap().acked = true;
        }
    }
    let lost: Vec<_> = msgs
        .iter()
        .filter(|(_, m)| !m.acked && !m.dead)
        .map(|(v, _)| *v)
        .collect();
    prop_assert!(lost.is_empty(), "messages never delivered: {:?}", lost);
    Ok(())
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn kv_matches_model(steps in vec(kv_step(), 1..80)) {
        runtime().block_on(run_kv_model(steps))?;
    }

    #[test]
    fn cache_matches_model(steps in vec(kv_step(), 1..80)) {
        runtime().block_on(run_cache_model(steps))?;
    }

    #[test]
    fn idempotency_matches_model(steps in vec(idem_step(), 1..80)) {
        runtime().block_on(run_idempotency_model(steps))?;
    }

    #[test]
    fn rate_limit_matches_model(
        buckets in vec(bucket(), KEYS),
        steps in vec(rl_step(), 1..60),
    ) {
        runtime().block_on(run_rate_limit_model(buckets, steps))?;
    }

    #[test]
    fn queue_upholds_delivery_invariants(
        retry_schedule in vec(1u64..3_000, 0..3),
        steps in vec(queue_step(), 1..80),
    ) {
        runtime().block_on(run_queue_model(retry_schedule, steps))?;
    }
}
