//! The workloads, meaning what clients do during the test, what they record, and what must hold.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use test_utils::linearizable::{self, Entry, Op, Verdict};

use serde_json::{Value, json};

use crate::{
    client::{Reply, bytes, call, from_bytes, now_us},
    cluster::Cluster,
};

pub(crate) const MSGS_NS: &str = "jepsen";

static UNIQUE: AtomicU64 = AtomicU64::new(1);

fn unique() -> u64 {
    UNIQUE.fetch_add(1, Ordering::Relaxed)
}

fn pick<T: Copy>(items: &[T]) -> T {
    items[rand::random_range(0..items.len())]
}

/// Checker results, with everything that went wrong plus a few counts for the report.
#[derive(Default)]
pub(crate) struct Report {
    pub(crate) errors: Vec<String>,
    pub(crate) stats: Vec<String>,
}

// KV, where every key is a linearizable register

pub(crate) struct KvRegister {
    keys: Vec<String>,
    history: Mutex<BTreeMap<String, Vec<Entry>>>,
}

impl KvRegister {
    pub(crate) fn new() -> Self {
        Self {
            keys: (0..6).map(|i| format!("jepsen-reg-{i}")).collect(),
            history: Mutex::default(),
        }
    }

    fn record(&self, key: &str, entry: Entry) {
        self.history
            .lock()
            .unwrap()
            .entry(key.to_owned())
            .or_default()
            .push(entry);
    }

    async fn read(
        &self,
        http: &reqwest::Client,
        node: SocketAddr,
        process: usize,
        key: &str,
        consistency: &str,
    ) -> Option<(linearizable::Value, u64)> {
        let invoke = now_us();
        let reply = call(
            http,
            node,
            "v1.kv.get",
            json!({ "key": key, "consistency": consistency }),
        )
        .await;
        let Reply::Ok(body) = reply else { return None };
        let value = (!body["value"].is_null()).then(|| {
            from_bytes(&body["value"])
                .and_then(|s| s.parse().ok())
                .expect("only this workload writes these keys")
        });
        if consistency == "strong" {
            self.record(
                key,
                Entry {
                    invoke,
                    complete: Some(now_us()),
                    op: Op::Read(value),
                    process,
                },
            );
        }
        Some((value, body["version"].as_u64().unwrap_or(0)))
    }

    pub(crate) async fn op(&self, http: &reqwest::Client, node: SocketAddr, process: usize) {
        let key = pick(&self.keys.iter().map(String::as_str).collect::<Vec<_>>());
        let new = unique();
        match rand::random_range(0..4) {
            0 | 1 => {
                self.read(http, node, process, key, "strong").await;
            }
            2 => {
                let invoke = now_us();
                let reply = call(
                    http,
                    node,
                    "v1.kv.set",
                    json!({ "key": key, "value": bytes(&new.to_string()) }),
                )
                .await;
                let (complete, op) = match reply {
                    Reply::Ok(_) => (Some(now_us()), Op::Write(new)),
                    Reply::Fail(..) => return,
                    Reply::Unknown(_) => (
                        None,
                        Op::MaybeWrite {
                            expected: None,
                            new,
                        },
                    ),
                };
                self.record(
                    key,
                    Entry {
                        invoke,
                        complete,
                        op,
                        process,
                    },
                );
            }
            _ => {
                // compare and set against the version a fresh read returned
                let Some((expected, version)) = self.read(http, node, process, key, "strong").await
                else {
                    return;
                };
                let invoke = now_us();
                let reply = call(
                    http,
                    node,
                    "v1.kv.set",
                    json!({ "key": key, "value": bytes(&new.to_string()), "version": version }),
                )
                .await;
                let (complete, op) = match reply {
                    Reply::Ok(_) => (Some(now_us()), Op::CasOk { expected, new }),
                    Reply::Fail(409, _) => (Some(now_us()), Op::CasFail { expected }),
                    Reply::Fail(..) => return,
                    Reply::Unknown(_) => (
                        None,
                        Op::MaybeWrite {
                            expected: Some(expected),
                            new,
                        },
                    ),
                };
                self.record(
                    key,
                    Entry {
                        invoke,
                        complete,
                        op,
                        process,
                    },
                );
            }
        }
    }

    pub(crate) async fn finish(&self, cluster: &Cluster, report: &mut Report) {
        for key in &self.keys {
            // every node must hold the same value once the cluster converged
            let mut seen = BTreeSet::new();
            for node in &cluster.nodes {
                for consistency in ["weak", "strong"] {
                    let body = cluster
                        .must(
                            node.idx,
                            "v1.kv.get",
                            json!({ "key": key, "consistency": consistency }),
                        )
                        .await;
                    seen.insert((from_bytes(&body["value"]), body["version"].as_u64()));
                }
            }
            if seen.len() != 1 {
                report
                    .errors
                    .push(format!("{key}: nodes disagree after healing: {seen:?}"));
            }
            // and the final value is part of the history
            self.read(
                &cluster.http,
                cluster.nodes[0].api,
                usize::MAX,
                key,
                "strong",
            )
            .await;
        }

        let history = std::mem::take(&mut *self.history.lock().unwrap());
        for (key, entries) in history {
            let ops = entries.len();
            let unknown = entries.iter().filter(|e| e.complete.is_none()).count();
            let started = std::time::Instant::now();
            let verdict = linearizable::check(entries);
            let took = started.elapsed();
            match verdict {
                Verdict::Linearizable => {
                    report.stats.push(format!(
                        "{key}: {ops} ops ({unknown} unknown), linearizable, checked in {took:.1?}"
                    ));
                }
                Verdict::NotLinearizable(why) => {
                    report
                        .errors
                        .push(format!("{key} is not linearizable\n{why}"));
                }
                Verdict::Unknown => report.stats.push(format!(
                    "{key}: {ops} ops ({unknown} unknown), search budget exhausted"
                )),
            }
        }
    }
}

// Idempotency, where at most one client ever wins a key, and everyone sees the winner's response

pub(crate) struct Idempotency {
    keys: Vec<String>,
    state: Mutex<IdemHistory>,
}

#[derive(Default)]
struct IdemHistory {
    /// definite `started` answers, by key
    started: BTreeMap<String, Vec<usize>>,
    /// responses sent with complete, by key
    completed_with: BTreeMap<String, BTreeSet<String>>,
    /// responses observed through `completed` answers, by key
    observed: BTreeMap<String, BTreeSet<String>>,
    unknown: usize,
}

const LOCK_PERIOD_MS: u64 = 3_600_000;

impl Idempotency {
    pub(crate) fn new() -> Self {
        Self {
            keys: (0..12).map(|i| format!("jepsen-idem-{i}")).collect(),
            state: Mutex::default(),
        }
    }

    pub(crate) async fn op(&self, http: &reqwest::Client, node: SocketAddr, process: usize) {
        let key = pick(&self.keys.iter().map(String::as_str).collect::<Vec<_>>());
        let reply = call(
            http,
            node,
            "v1.idempotency.start",
            json!({ "key": key, "lock_period_ms": LOCK_PERIOD_MS }),
        )
        .await;
        let body = match reply {
            Reply::Ok(body) => body,
            Reply::Fail(..) => return,
            Reply::Unknown(_) => {
                self.state.lock().unwrap().unknown += 1;
                return;
            }
        };
        match body["status"].as_str() {
            Some("started") => {
                self.state
                    .lock()
                    .unwrap()
                    .started
                    .entry(key.to_owned())
                    .or_default()
                    .push(process);
                let response = format!("p{process}-{}", unique());
                self.state
                    .lock()
                    .unwrap()
                    .completed_with
                    .entry(key.to_owned())
                    .or_default()
                    .insert(response.clone());
                // the outcome does not matter, as the checks only use what start answers
                call(
                    http,
                    node,
                    "v1.idempotency.complete",
                    json!({ "key": key, "response": bytes(&response) }),
                )
                .await;
            }
            Some("completed") => {
                let response = from_bytes(&body["data"]["response"]).unwrap_or_default();
                self.state
                    .lock()
                    .unwrap()
                    .observed
                    .entry(key.to_owned())
                    .or_default()
                    .insert(response);
            }
            Some("locked") => {}
            other => panic!("unexpected idempotency answer {other:?}: {body}"),
        }
    }

    pub(crate) async fn finish(&self, cluster: &Cluster, report: &mut Report) {
        // after healing, nobody else may start any key that was won
        for key in &self.keys {
            for node in &cluster.nodes {
                let body = cluster
                    .must(
                        node.idx,
                        "v1.idempotency.start",
                        json!({ "key": key, "lock_period_ms": LOCK_PERIOD_MS }),
                    )
                    .await;
                let mut state = self.state.lock().unwrap();
                match body["status"].as_str() {
                    Some("started") => state
                        .started
                        .entry(key.clone())
                        .or_default()
                        .push(usize::MAX),
                    Some("completed") => {
                        let response = from_bytes(&body["data"]["response"]).unwrap_or_default();
                        state
                            .observed
                            .entry(key.clone())
                            .or_default()
                            .insert(response);
                    }
                    _ => {}
                }
            }
        }

        let state = self.state.lock().unwrap();
        let mut winners = 0;
        for key in &self.keys {
            let started = state.started.get(key).cloned().unwrap_or_default();
            let observed = state.observed.get(key).cloned().unwrap_or_default();
            let sent = state.completed_with.get(key).cloned().unwrap_or_default();
            winners += started.len().min(1);
            if started.len() > 1 {
                report.errors.push(format!(
                    "{key}: started by more than one client (processes {started:?}, MAX is the \
                     final check)"
                ));
            }
            if observed.len() > 1 {
                report.errors.push(format!(
                    "{key}: different completed responses seen: {observed:?}"
                ));
            }
            for response in observed.difference(&sent) {
                report.errors.push(format!(
                    "{key}: completed with {response:?}, which no started client sent"
                ));
            }
        }
        report.stats.push(format!(
            "idempotency: {winners}/{} keys won, {} unknown starts",
            self.keys.len(),
            state.unknown
        ));
    }
}

// Rate limiting, which must never grant more tokens than the bucket holds

pub(crate) struct RateLimit {
    keys: Vec<String>,
    /// per key, (definitely granted, unknown outcomes)
    counts: Mutex<BTreeMap<String, (u64, u64)>>,
}

const CAPACITY: u64 = 60;

fn rl_config() -> Value {
    // refills once an hour, so within a test the bucket only drains
    json!({ "capacity": CAPACITY, "refill_amount": 1, "refill_interval_ms": 3_600_000 })
}

impl RateLimit {
    pub(crate) fn new() -> Self {
        Self {
            keys: (0..4).map(|i| format!("jepsen-rl-{i}")).collect(),
            counts: Mutex::default(),
        }
    }

    pub(crate) async fn op(&self, http: &reqwest::Client, node: SocketAddr, _process: usize) {
        let key = pick(&self.keys.iter().map(String::as_str).collect::<Vec<_>>());
        let reply = call(
            http,
            node,
            "v1.rate-limit.limit",
            json!({ "key": key, "tokens": 1, "config": rl_config() }),
        )
        .await;
        let mut counts = self.counts.lock().unwrap();
        let entry = counts.entry(key.to_owned()).or_default();
        match reply {
            Reply::Ok(body) if body["allowed"] == true => entry.0 += 1,
            Reply::Ok(_) | Reply::Fail(..) => {}
            Reply::Unknown(_) => entry.1 += 1,
        }
    }

    pub(crate) async fn finish(&self, cluster: &Cluster, report: &mut Report) {
        let counts = self.counts.lock().unwrap().clone();
        for key in &self.keys {
            let mut remaining = BTreeSet::new();
            for node in &cluster.nodes {
                let body = cluster
                    .must(
                        node.idx,
                        "v1.rate-limit.get-remaining",
                        json!({ "key": key, "config": rl_config() }),
                    )
                    .await;
                remaining.insert(body["remaining"].as_u64().unwrap());
            }
            let (granted, unknown) = counts.get(key).copied().unwrap_or_default();
            if remaining.len() != 1 {
                report.errors.push(format!(
                    "{key}: nodes disagree on remaining tokens: {remaining:?}"
                ));
            }
            let consumed = CAPACITY - remaining.first().copied().unwrap_or(CAPACITY);
            if granted > CAPACITY {
                report.errors.push(format!(
                    "{key}: granted {granted} tokens from a bucket of {CAPACITY}"
                ));
            }
            if consumed < granted || consumed > granted + unknown {
                report.errors.push(format!(
                    "{key}: bucket says {consumed} consumed, clients saw {granted} granted and \
                     {unknown} unknown"
                ));
            }
            report.stats.push(format!(
                "{key}: {granted} granted, {unknown} unknown, {consumed} consumed"
            ));
        }
    }
}

// Queues lose no messages and invent none, leases are exclusive, and acked messages stay acked

pub(crate) struct Queue {
    state: Mutex<QueueHistory>,
}

#[derive(Default)]
struct QueueHistory {
    published: BTreeSet<String>,
    maybe_published: BTreeSet<String>,
    /// by value, (msg id, receive invoke us, receive complete us)
    deliveries: BTreeMap<String, Vec<(String, u64, u64)>>,
    /// by value, the completion time of a definite ack
    acked: BTreeMap<String, u64>,
}

const TOPIC: &str = "jepsen-q";
const GROUP: &str = "jepsen-cg";
const LEASE_MS: u64 = 1500;

impl Queue {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::default(),
        }
    }

    pub(crate) async fn setup(&self, cluster: &Cluster) {
        cluster
            .must(0, "v1.msgs.namespace.configure", json!({ "name": MSGS_NS }))
            .await;
        cluster
            .must(
                0,
                "v1.msgs.topic.configure",
                json!({ "namespace": MSGS_NS, "topic": TOPIC, "partitions": 3 }),
            )
            .await;
        cluster
            .must(
                0,
                "v1.msgs.queue.configure",
                json!({ "namespace": MSGS_NS, "topic": TOPIC, "consumer_group": GROUP }),
            )
            .await;
    }

    pub(crate) async fn op(&self, http: &reqwest::Client, node: SocketAddr, process: usize) {
        if process.is_multiple_of(2) {
            self.publish(http, node).await;
        } else {
            self.consume(http, node, LEASE_MS, rand::random_range(0..10) < 8)
                .await;
        }
    }

    async fn publish(&self, http: &reqwest::Client, node: SocketAddr) {
        let value = format!("m{}", unique());
        let reply = call(
            http,
            node,
            "v1.msgs.publish",
            json!({ "namespace": MSGS_NS, "topic": TOPIC, "msgs": [{ "value": bytes(&value) }] }),
        )
        .await;
        let mut state = self.state.lock().unwrap();
        match reply {
            Reply::Ok(_) => state.published.insert(value),
            Reply::Fail(..) => false,
            Reply::Unknown(_) => state.maybe_published.insert(value),
        };
    }

    /// Receive a batch and maybe ack it. Returns how many messages were received.
    async fn consume(
        &self,
        http: &reqwest::Client,
        node: SocketAddr,
        lease_ms: u64,
        ack: bool,
    ) -> usize {
        let invoke = now_us();
        let reply = call(
            http,
            node,
            "v1.msgs.queue.receive",
            json!({
                "namespace": MSGS_NS,
                "topic": TOPIC,
                "consumer_group": GROUP,
                "batch_size": 5,
                "lease_duration_ms": lease_ms,
            }),
        )
        .await;
        let Reply::Ok(body) = reply else { return 0 };
        let complete = now_us();
        let msgs: Vec<(String, String)> = body["msgs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    from_bytes(&m["value"]).unwrap(),
                    m["msg_id"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        {
            let mut state = self.state.lock().unwrap();
            for (value, id) in &msgs {
                state.deliveries.entry(value.clone()).or_default().push((
                    id.clone(),
                    invoke,
                    complete,
                ));
            }
        }
        if ack && !msgs.is_empty() {
            let ids: Vec<&String> = msgs.iter().map(|(_, id)| id).collect();
            let reply = call(
                http,
                node,
                "v1.msgs.queue.ack",
                json!({ "namespace": MSGS_NS, "topic": TOPIC, "consumer_group": GROUP, "msg_ids": ids }),
            )
            .await;
            if let Reply::Ok(_) = reply {
                let done = now_us();
                let mut state = self.state.lock().unwrap();
                for (value, _) in &msgs {
                    state.acked.insert(value.clone(), done);
                }
            }
        }
        msgs.len()
    }

    pub(crate) async fn finish(&self, cluster: &Cluster, report: &mut Report) {
        // drain by waiting out every lease, then receive (and ack) until the queue stays empty
        let node = cluster.nodes[0].api;
        let mut empty_rounds = 0;
        while empty_rounds < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(LEASE_MS + 200)).await;
            let mut got = 0;
            loop {
                let n = self.consume(&cluster.http, node, 60_000, true).await;
                got += n;
                if n == 0 {
                    break;
                }
            }
            empty_rounds = if got == 0 { empty_rounds + 1 } else { 0 };
        }
        self.check(report);
    }

    fn check(&self, report: &mut Report) {
        let state = self.state.lock().unwrap();
        let lease_us = LEASE_MS * 1000;
        let slack_us = 50_000;
        let mut redelivered = 0;
        for (value, deliveries) in &state.deliveries {
            if !state.published.contains(value) && !state.maybe_published.contains(value) {
                report
                    .errors
                    .push(format!("{value} was delivered but never published"));
            }
            let ids: BTreeSet<&String> = deliveries.iter().map(|(id, ..)| id).collect();
            if ids.len() > 1 {
                report
                    .errors
                    .push(format!("{value} was delivered under several ids: {ids:?}"));
            }
            redelivered += deliveries.len() - 1;
            if let Some(&acked) = state.acked.get(value)
                && let Some(late) = deliveries.iter().find(|(_, invoke, _)| *invoke > acked)
            {
                report.errors.push(format!(
                    "{value} was delivered again after its ack completed ({late:?}, ack done at {acked})"
                ));
            }
            for (i, a) in deliveries.iter().enumerate() {
                for b in &deliveries[i + 1..] {
                    // the server stamps a lease somewhere between invoke and complete
                    let b_after_a = b.2 + slack_us >= a.1 + lease_us;
                    let a_after_b = a.2 + slack_us >= b.1 + lease_us;
                    if !b_after_a && !a_after_b {
                        report.errors.push(format!(
                            "{value} was leased to two consumers at once: {a:?} and {b:?}"
                        ));
                    }
                }
            }
        }
        let lost: Vec<&String> = state
            .published
            .iter()
            .filter(|v| !state.deliveries.contains_key(*v))
            .collect();
        if !lost.is_empty() {
            report.errors.push(format!(
                "{} acknowledged publishes were never delivered: {:?}",
                lost.len(),
                lost.iter().take(20).collect::<Vec<_>>()
            ));
        }
        report.stats.push(format!(
            "queue: {} published, {} unknown publishes, {} delivered, {} redeliveries, {} acked",
            state.published.len(),
            state.maybe_published.len(),
            state.deliveries.len(),
            redelivered,
            state.acked.len()
        ));
    }
}
