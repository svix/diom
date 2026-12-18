//! Jepsen style tests, running a real cluster of `diom-server` processes under concurrent
//! clients while a nemesis partitions the network, kills and pauses nodes. Every client operation
//! is recorded with its invocation and completion time and its outcome (ok, failed, or unknown),
//! and once the faults stop and the cluster heals, checkers verify the history against what each
//! module promises.
//!
//! These are slow, so they are ignored by default. Run them with
//!
//! ```sh
//! cargo test -p diom-server --test jepsen -- --ignored --test-threads 1 --nocapture
//! ```
//!
//! `JEPSEN_SECS` sets how long faults are injected for (default 30), `JEPSEN_FAULTS` limits the
//! nemesis to some faults (see `nemesis::Fault`), and `JEPSEN_KEEP=1` keeps the nodes' data and
//! logs around.

// The harness speaks JSON to the API on purpose, so `serde_json::Value` is fine here.
#![allow(clippy::disallowed_types)]

mod client;
mod cluster;
mod linearizable;
mod nemesis;
mod proxy;
mod workloads;

use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use cluster::Cluster;
use tokio::sync::Mutex;
use workloads::Report;

const NODES: usize = 5;
const CLIENTS: usize = 10;

fn test_duration() -> Duration {
    let secs = std::env::var("JEPSEN_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    Duration::from_secs(secs)
}

type BoxFut<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// What clients do, plus the checks once the cluster healed.
trait Workload: Send + Sync + 'static {
    fn setup<'a>(&'a self, _cluster: &'a Cluster) -> BoxFut<'a> {
        Box::pin(async {})
    }
    fn op<'a>(&'a self, http: &'a reqwest::Client, node: SocketAddr, process: usize) -> BoxFut<'a>;
    fn finish<'a>(&'a self, cluster: &'a Cluster, report: &'a mut Report) -> BoxFut<'a>;
}

macro_rules! impl_workload {
    ($ty:ty $(, $setup:ident)?) => {
        impl Workload for $ty {
            $(
                fn $setup<'a>(&'a self, cluster: &'a Cluster) -> BoxFut<'a> {
                    Box::pin(<$ty>::setup(self, cluster))
                }
            )?
            fn op<'a>(
                &'a self,
                http: &'a reqwest::Client,
                node: SocketAddr,
                process: usize,
            ) -> BoxFut<'a> {
                Box::pin(<$ty>::op(self, http, node, process))
            }
            fn finish<'a>(&'a self, cluster: &'a Cluster, report: &'a mut Report) -> BoxFut<'a> {
                Box::pin(<$ty>::finish(self, cluster, report))
            }
        }
    };
}

impl_workload!(workloads::KvRegister);
impl_workload!(workloads::Idempotency);
impl_workload!(workloads::RateLimit);
impl_workload!(workloads::Queue, setup);

/// Start a cluster, run the workload from `CLIENTS` concurrent clients while the nemesis
/// injects faults, heal, then run the workload's final reads and checks.
async fn run(name: &str, workload: impl Workload) {
    let workload = Arc::new(workload);
    let cluster = Cluster::start(NODES).await;
    workload.setup(&cluster).await;
    let apis: Vec<SocketAddr> = cluster.nodes.iter().map(|n| n.api).collect();
    let http = cluster.http.clone();
    let cluster = Arc::new(Mutex::new(cluster));
    let until = Instant::now() + test_duration();
    let nemesis_log = Arc::new(std::sync::Mutex::new(vec![]));
    let nemesis = tokio::spawn(nemesis::run(cluster.clone(), until, nemesis_log.clone()));

    let clients: Vec<_> = (0..CLIENTS)
        .map(|process| {
            let (workload, http, apis) = (workload.clone(), http.clone(), apis.clone());
            tokio::spawn(async move {
                while Instant::now() < until {
                    let node = apis[rand::random_range(0..apis.len())];
                    workload.op(&http, node, process).await;
                }
            })
        })
        .collect();
    for client in clients {
        client.await.unwrap();
    }
    nemesis.await.unwrap();

    let mut cluster = Arc::into_inner(cluster).unwrap().into_inner();
    // a node that crashed by itself (rather than through the nemesis) is a finding too
    cluster.assert_running();
    cluster.wait_until_converged().await;
    let mut report = Report::default();
    workload.finish(&cluster, &mut report).await;

    eprintln!("jepsen {name}: {}", cluster.summary());
    for line in nemesis_log.lock().unwrap().iter() {
        eprintln!("  nemesis {line}");
    }
    for line in &report.stats {
        eprintln!("  {line}");
    }
    assert!(
        report.errors.is_empty(),
        "jepsen {name} found {} problems:\n{}",
        report.errors.len(),
        report.errors.join("\n")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: runs a 5 node cluster under faults"]
async fn kv_is_linearizable() {
    run("kv", workloads::KvRegister::new()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: runs a 5 node cluster under faults"]
async fn idempotency_has_a_single_winner() {
    run("idempotency", workloads::Idempotency::new()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: runs a 5 node cluster under faults"]
async fn rate_limit_never_over_grants() {
    run("rate-limit", workloads::RateLimit::new()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: runs a 5 node cluster under faults"]
async fn queue_loses_nothing_and_leases_are_exclusive() {
    run("queue", workloads::Queue::new()).await;
}
