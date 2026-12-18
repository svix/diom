//! A cluster of real `diom-server` processes.
//!
//! Every node advertises the address of a proxy (see the `proxy` module) instead of its own
//! cluster port, so all node to node traffic goes through proxies that the nemesis can cut.
//! Clients talk to each node's API port directly.

use std::{
    fs::File,
    net::{SocketAddr, TcpListener},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use serde_json::Value;
use tempfile::TempDir;

use crate::{
    client::{Reply, call},
    proxy::Network,
};

pub(crate) const ADMIN_TOKEN: &str = "admin_jepsenjepsenjepsenjepsen123";

pub(crate) struct Cluster {
    pub(crate) nodes: Vec<Node>,
    pub(crate) net: Arc<Network>,
    pub(crate) http: reqwest::Client,
    // kept for its Drop, and None when JEPSEN_KEEP leaves the directory behind for inspection
    _workdir: Option<TempDir>,
}

pub(crate) struct Node {
    pub(crate) idx: usize,
    pub(crate) api: SocketAddr,
    repl: SocketAddr,
    proxy: SocketAddr,
    dir: PathBuf,
    child: Option<Child>,
    paused: bool,
    restarts: usize,
}

fn free_port() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

impl Cluster {
    /// Start `n` nodes, the first of which initializes the cluster, and wait until all of them
    /// are voting members.
    pub(crate) async fn start(n: usize) -> Self {
        let workdir = tempfile::Builder::new()
            .prefix("diom-jepsen-")
            .tempdir()
            .unwrap();
        eprintln!(
            "jepsen: cluster data and logs in {}",
            workdir.path().display()
        );

        let mut proxies = vec![];
        let mut nodes = vec![];
        for idx in 0..n {
            let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
            let dir = workdir.path().join(format!("n{idx}"));
            std::fs::create_dir_all(&dir).unwrap();
            nodes.push(Node {
                idx,
                api: free_port(),
                repl: free_port(),
                proxy: proxy.local_addr().unwrap(),
                dir,
                child: None,
                paused: false,
                restarts: 0,
            });
            proxies.push(proxy);
        }
        let net = Network::start(
            proxies
                .into_iter()
                .zip(&nodes)
                .map(|(listener, node)| (listener, node.repl))
                .collect(),
        );

        let http = reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let workdir = if std::env::var_os("JEPSEN_KEEP").is_some() {
            let _ = workdir.keep();
            None
        } else {
            Some(workdir)
        };
        let mut cluster = Self {
            nodes,
            net,
            http,
            _workdir: workdir,
        };
        for idx in 0..n {
            cluster.spawn(idx);
        }
        cluster.wait_for_members(n).await;
        cluster
    }

    fn spawn(&mut self, idx: usize) {
        let seeds: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| n.idx != idx)
            .map(|n| n.proxy.to_string())
            .collect();
        let node = &mut self.nodes[idx];
        let log = File::options()
            .create(true)
            .append(true)
            .open(node.dir.join("server.log"))
            .unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_diom-server"));
        cmd.arg("--skip-dot-env")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("DIOM_LOG_LEVEL", "info")
            .env("DIOM_ADMIN_TOKEN", ADMIN_TOKEN)
            .env("DIOM_LISTEN_ADDRESS", node.api.to_string())
            .env("DIOM_PERSISTENT_DB_PATH", node.dir.join("db"))
            .env("DIOM_EPHEMERAL_DB_PATH", node.dir.join("edb"))
            .env("DIOM_CLUSTER_LOG_PATH", node.dir.join("raft-log"))
            .env("DIOM_CLUSTER_SNAPSHOT_PATH", node.dir.join("snapshots"))
            .env("DIOM_CLUSTER_LISTEN_ADDRESS", node.repl.to_string())
            .env("DIOM_CLUSTER_ADVERTISED_ADDRESS", node.proxy.to_string())
            .env("DIOM_CLUSTER_SEED_NODES", seeds.join(","))
            .env("DIOM_CLUSTER_AUTO_INITIALIZE", (idx == 0).to_string())
            .env("DIOM_CLUSTER_SECRET", "jepsen-cluster-secret")
            .env("DIOM_CLUSTER_SHUT_DOWN_ON_GO_AWAY", "false")
            .env("DIOM_CLUSTER_STARTUP_DISCOVERY_DELAY_MS", "0")
            .env("DIOM_CLUSTER_CONNECTION_TIMEOUT_MS", "200")
            .env("DIOM_CLUSTER_HEARTBEAT_INTERVAL_MS", "50")
            .env("DIOM_CLUSTER_ELECTION_TIMEOUT_MIN_MS", "300")
            .env("DIOM_CLUSTER_ELECTION_TIMEOUT_MAX_MS", "600")
            .env("DIOM_CLUSTER_REPLICATION_REQUEST_TIMEOUT_MS", "1000")
            .env("DIOM_CLUSTER_DISCOVERY_REQUEST_TIMEOUT_MS", "500")
            .env("DIOM_CLUSTER_SEND_SNAPSHOT_TIMEOUT_MS", "5000")
            // snapshot and purge logs often, so lagging and restarted nodes catch up through
            // snapshot installation as well as log replay
            .env("DIOM_CLUSTER_SNAPSHOT_AFTER_WRITES", "100")
            .env("DIOM_CLUSTER_MINIMUM_SNAPSHOT_INTERVAL_MS", "1000")
            .env("DIOM_CLUSTER_REPLICATION_LAG_THRESHOLD", "50")
            .env("DIOM_BACKGROUND_CLEANUP_INTERVAL_MS", "500")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        let child = cmd.spawn().expect("spawning diom-server");
        self.net.set_pid(idx, Some(child.id()));
        node.child = Some(child);
        node.paused = false;
    }

    async fn wait_for_members(&mut self, n: usize) {
        for _ in 0..600 {
            self.assert_running();
            for node in &self.nodes {
                if let Some(status) = self.status(node.idx).await {
                    let voters = status["nodes"].as_array().map(Vec::len).unwrap_or(0);
                    if voters == n && self.leader().await.is_some() {
                        return;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("cluster did not form; see the server.log files");
    }

    /// Panic with the end of its log if a node that should be running has exited.
    pub(crate) fn assert_running(&mut self) {
        for node in &mut self.nodes {
            let Some(child) = &mut node.child else {
                continue;
            };
            if let Ok(Some(status)) = child.try_wait() {
                let log = std::fs::read_to_string(node.dir.join("server.log")).unwrap_or_default();
                let tail: String = log.lines().rev().take(30).collect::<Vec<_>>().join("\n");
                panic!(
                    "n{} exited with {status}; last log lines, newest first:\n{tail}",
                    node.idx
                );
            }
        }
    }

    pub(crate) async fn status(&self, idx: usize) -> Option<Value> {
        let url = format!("http://{}/api/v1.cluster-admin.status", self.nodes[idx].api);
        let resp = self
            .http
            .get(url)
            .bearer_auth(ADMIN_TOKEN)
            .timeout(Duration::from_millis(500))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }

    /// The node that believes it is leader. Partitioned old leaders may also believe so for a
    /// while, in which case the one with the highest term wins.
    pub(crate) async fn leader(&self) -> Option<usize> {
        let mut best: Option<(u64, usize)> = None;
        for node in &self.nodes {
            if node.paused || node.child.is_none() {
                continue;
            }
            let Some(status) = self.status(node.idx).await else {
                continue;
            };
            if status["this_node_state"] != "leader" {
                continue;
            }
            let term = status["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n["last_committed_term"].as_u64())
                .max()
                .unwrap_or(0);
            if best.is_none_or(|(t, _)| term >= t) {
                best = Some((term, node.idx));
            }
        }
        best.map(|(_, idx)| idx)
    }

    pub(crate) fn kill(&mut self, idx: usize) {
        let node = &mut self.nodes[idx];
        if let Some(mut child) = node.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        node.paused = false;
        self.net.set_pid(idx, None);
    }

    pub(crate) fn restart(&mut self, idx: usize) {
        if self.nodes[idx].child.is_none() {
            self.nodes[idx].restarts += 1;
            self.spawn(idx);
        }
    }

    pub(crate) fn pause(&mut self, idx: usize) {
        if let Some(child) = &self.nodes[idx].child {
            signal(child.id(), "STOP");
            self.nodes[idx].paused = true;
        }
    }

    pub(crate) fn resume(&mut self, idx: usize) {
        if let Some(child) = &self.nodes[idx].child
            && self.nodes[idx].paused
        {
            signal(child.id(), "CONT");
            self.nodes[idx].paused = false;
        }
    }

    /// Undo every fault by restarting dead nodes, resuming paused ones and reconnecting the network.
    pub(crate) fn heal(&mut self) {
        for idx in 0..self.nodes.len() {
            self.resume(idx);
            self.restart(idx);
        }
        self.net.heal();
    }

    /// Wait until every node has applied the same log index as the leader, so weak reads on
    /// any node see all writes.
    pub(crate) async fn wait_until_converged(&self) {
        for _ in 0..600 {
            let mut indexes = vec![];
            for node in &self.nodes {
                let applied = self.status(node.idx).await.and_then(|s| {
                    s["nodes"].as_array()?.iter().find_map(|n| {
                        (n["node_id"] == s["this_node_id"])
                            .then(|| n["last_committed_log_index"].as_u64())
                            .flatten()
                    })
                });
                indexes.push(applied);
            }
            if indexes.iter().all(|i| i.is_some() && *i == indexes[0]) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the cluster did not converge within 60s after healing");
    }

    /// Run `request` against `idx` until it succeeds. Used for setup and final reads, where
    /// the cluster is healthy and errors only mean "not yet".
    pub(crate) async fn must(&self, idx: usize, endpoint: &str, body: Value) -> Value {
        let mut last = String::new();
        for _ in 0..300 {
            match call(&self.http, self.nodes[idx].api, endpoint, body.clone()).await {
                Reply::Ok(v) => return v,
                other => last = format!("{other:?}"),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{endpoint} {body} on n{idx} kept failing: {last}");
    }

    pub(crate) fn summary(&self) -> String {
        let restarts: Vec<_> = self.nodes.iter().map(|n| n.restarts).collect();
        format!("restarts per node {restarts:?}")
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        for idx in 0..self.nodes.len() {
            self.resume(idx);
            self.kill(idx);
        }
    }
}

fn signal(pid: u32, sig: &str) {
    let status = Command::new("kill")
        .arg(format!("-{sig}"))
        .arg(pid.to_string())
        .status()
        .expect("running kill");
    assert!(status.success(), "kill -{sig} {pid} failed");
}
