//! Fault injection with partitions, crashes and pauses, one fault at a time with calm periods in
//! between so the cluster gets a chance to make progress.

use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use rand::seq::SliceRandom;
use tokio::sync::Mutex;

use crate::cluster::Cluster;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Fault {
    /// Split the nodes into a random minority and majority.
    RandomHalves,
    /// Cut the current leader off from everyone else.
    IsolateLeader,
    /// Cut the current leader and one follower off from the rest, so the old leader keeps a
    /// follower that still believes in it.
    LeaderMinority,
    /// Every node can reach its two ring neighbours, so every node sees a majority, but no two
    /// nodes see the same majority.
    MajoritiesRing,
    /// Two halves that can only talk through a single bridge node.
    Bridge,
    /// Cut traffic in one direction only, so the leader can send but nothing reaches it.
    LeaderInboundOnly,
    /// SIGKILL a random minority, restart them when the fault ends.
    KillMinority,
    /// SIGKILL the leader, restart it when the fault ends.
    KillLeader,
    /// SIGSTOP the leader. When resumed it may still believe it leads.
    PauseLeader,
    /// SIGSTOP a random minority.
    PauseMinority,
}

pub(crate) const ALL_FAULTS: &[Fault] = &[
    Fault::RandomHalves,
    Fault::IsolateLeader,
    Fault::LeaderMinority,
    Fault::MajoritiesRing,
    Fault::Bridge,
    Fault::LeaderInboundOnly,
    Fault::KillMinority,
    Fault::KillLeader,
    Fault::PauseLeader,
    Fault::PauseMinority,
];

/// The faults to pick from. `JEPSEN_FAULTS` narrows them down to a comma separated list of
/// names, such as `LeaderMinority,KillLeader`.
fn enabled_faults() -> Vec<Fault> {
    let Ok(names) = std::env::var("JEPSEN_FAULTS") else {
        return ALL_FAULTS.to_vec();
    };
    let names: Vec<&str> = names.split(',').map(str::trim).collect();
    let faults: Vec<Fault> = ALL_FAULTS
        .iter()
        .copied()
        .filter(|f| names.contains(&format!("{f:?}").as_str()))
        .collect();
    assert!(
        !faults.is_empty(),
        "JEPSEN_FAULTS matched no faults: {names:?}"
    );
    faults
}

/// Inject faults until `until`, then heal everything.
pub(crate) async fn run(
    cluster: Arc<Mutex<Cluster>>,
    until: Instant,
    log: Arc<std::sync::Mutex<Vec<String>>>,
) {
    let start = Instant::now();
    let fault_secs = 2..=6;
    let calm_ms = 1000..=3000;
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(rand::random_range(calm_ms.clone()))).await;
        if Instant::now() >= until {
            break;
        }
        let faults = enabled_faults();
        let fault = faults[rand::random_range(0..faults.len())];
        let description = {
            let mut cluster = cluster.lock().await;
            inject(&mut cluster, fault).await
        };
        log.lock().unwrap().push(format!(
            "{:>6.1}s {fault:?}: {description}",
            start.elapsed().as_secs_f64()
        ));
        let remaining = until.saturating_duration_since(Instant::now());
        let duration = Duration::from_secs(rand::random_range(fault_secs.clone())).min(remaining);
        tokio::time::sleep(duration).await;
        cluster.lock().await.heal();
        log.lock()
            .unwrap()
            .push(format!("{:>6.1}s healed", start.elapsed().as_secs_f64()));
    }
    cluster.lock().await.heal();
}

async fn inject(cluster: &mut Cluster, fault: Fault) -> String {
    let n = cluster.nodes.len();
    let mut nodes: Vec<usize> = (0..n).collect();
    nodes.shuffle(&mut rand::rng());
    let minority = &nodes[..rand::random_range(1..=(n - 1) / 2)];
    let leader = cluster.leader().await.unwrap_or(nodes[0]);
    match fault {
        Fault::RandomHalves => {
            cluster.net.set_cut(split(n, minority));
            format!("{minority:?} | rest")
        }
        Fault::IsolateLeader => {
            cluster.net.set_cut(split(n, &[leader]));
            format!("n{leader} isolated")
        }
        Fault::LeaderMinority => {
            let follower = *nodes.iter().find(|&&i| i != leader).unwrap();
            cluster.net.set_cut(split(n, &[leader, follower]));
            format!("[n{leader}, n{follower}] | rest")
        }
        Fault::MajoritiesRing => {
            // each node only talks to its two neighbours in `nodes`
            let cut = (0..n)
                .flat_map(|i| (0..n).map(move |j| (i, j)))
                .filter(|&(i, j)| {
                    let distance = (i + n - j) % n;
                    i != j && distance != 1 && distance != n - 1
                })
                .map(|(i, j)| (nodes[i], nodes[j]))
                .collect();
            cluster.net.set_cut(cut);
            format!("ring {nodes:?}")
        }
        Fault::Bridge => {
            let (left, rest) = nodes.split_at(n / 2);
            let (bridge, right) = rest.split_first().unwrap();
            let cut = left
                .iter()
                .flat_map(|&l| right.iter().flat_map(move |&r| [(l, r), (r, l)]))
                .collect();
            cluster.net.set_cut(cut);
            format!("{left:?} - n{bridge} - {right:?}")
        }
        Fault::LeaderInboundOnly => {
            let cut = (0..n)
                .filter(|&i| i != leader)
                .map(|i| (i, leader))
                .collect();
            cluster.net.set_cut(cut);
            format!("nothing reaches n{leader}")
        }
        Fault::KillMinority => {
            minority.iter().for_each(|&i| cluster.kill(i));
            format!("killed {minority:?}")
        }
        Fault::KillLeader => {
            cluster.kill(leader);
            format!("killed n{leader}")
        }
        Fault::PauseLeader => {
            cluster.pause(leader);
            format!("paused n{leader}")
        }
        Fault::PauseMinority => {
            minority.iter().for_each(|&i| cluster.pause(i));
            format!("paused {minority:?}")
        }
    }
}

/// Cut every link between `side` and the other nodes, both ways.
fn split(n: usize, side: &[usize]) -> BTreeSet<(usize, usize)> {
    let other: Vec<usize> = (0..n).filter(|i| !side.contains(i)).collect();
    side.iter()
        .flat_map(|&a| other.iter().flat_map(move |&b| [(a, b), (b, a)]))
        .collect()
}
