//! TCP proxies in front of every node's cluster port, used to partition the network.
//!
//! A proxy only sees a connection's source port, so it finds the node that opened the connection
//! by looking the socket up in `/proc`. That makes it possible to cut individual node pairs, in
//! one or both directions, which is what partitions like a "majority ring" need.
//!
//! A cut pair behaves like dropped packets. Open connections are torn down and new ones are
//! accepted but never forwarded, so the client side sees timeouts rather than refusals.

use std::{
    collections::{BTreeSet, HashMap},
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    task::AbortHandle,
};

pub(crate) struct Network {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    pids: Vec<Option<u32>>,
    /// (from, to) pairs whose traffic is dropped
    cut: BTreeSet<(usize, usize)>,
    /// open forwarders by (from, to), where `from` is None when the source is not a node
    forwarders: HashMap<(Option<usize>, usize), Vec<AbortHandle>>,
    /// accepted connections on cut links, held open without forwarding until the link heals
    held: Vec<((Option<usize>, usize), TcpStream)>,
}

impl Network {
    pub(crate) fn start(proxies: Vec<(std::net::TcpListener, SocketAddr)>) -> Arc<Self> {
        let net = Arc::new(Self {
            state: Mutex::new(State {
                pids: vec![None; proxies.len()],
                ..Default::default()
            }),
        });
        for (to, (listener, target)) in proxies.into_iter().enumerate() {
            listener.set_nonblocking(true).unwrap();
            let listener = TcpListener::from_std(listener).unwrap();
            tokio::spawn(net.clone().accept_loop(to, listener, target));
        }
        net
    }

    pub(crate) fn set_pid(&self, node: usize, pid: Option<u32>) {
        self.state.lock().unwrap().pids[node] = pid;
    }

    /// Replace the set of cut (from, to) links.
    pub(crate) fn set_cut(&self, cut: BTreeSet<(usize, usize)>) {
        let mut state = self.state.lock().unwrap();
        for (&(from, to), handles) in &state.forwarders {
            if from.is_some_and(|from| cut.contains(&(from, to))) {
                handles.iter().for_each(AbortHandle::abort);
            }
        }
        state
            .forwarders
            .retain(|&(from, to), _| !from.is_some_and(|from| cut.contains(&(from, to))));
        // held connections were accepted while their link was cut, so drop the ones that healed so
        // the client reconnects
        state
            .held
            .retain(|((from, to), _)| from.is_some_and(|from| cut.contains(&(from, *to))));
        state.cut = cut;
    }

    pub(crate) fn heal(&self) {
        self.set_cut(BTreeSet::new());
    }

    async fn accept_loop(self: Arc<Self>, to: usize, listener: TcpListener, target: SocketAddr) {
        loop {
            let Ok((inbound, peer)) = listener.accept().await else {
                continue;
            };
            let pids = self.state.lock().unwrap().pids.clone();
            let from = source_node(peer.port(), &pids);
            let mut state = self.state.lock().unwrap();
            if from.is_some_and(|from| state.cut.contains(&(from, to))) {
                state.held.push(((from, to), inbound));
                continue;
            }
            let task = tokio::spawn(async move {
                let Ok(mut outbound) = TcpStream::connect(target).await else {
                    return;
                };
                let mut inbound = inbound;
                let _ = copy_bidirectional(&mut inbound, &mut outbound).await;
            });
            let handles = state.forwarders.entry((from, to)).or_default();
            handles.retain(|h| !h.is_finished());
            handles.push(task.abort_handle());
        }
    }
}

/// Which node owns the client socket bound to `port` on 127.0.0.1.
fn source_node(port: u16, pids: &[Option<u32>]) -> Option<usize> {
    let inode = socket_inode(port)?;
    let needle = format!("socket:[{inode}]");
    pids.iter().position(|pid| {
        let Some(pid) = pid else { return false };
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            return false;
        };
        fds.flatten().any(|fd| {
            std::fs::read_link(fd.path()).is_ok_and(|link| link.to_string_lossy() == needle)
        })
    })
}

/// The inode of the IPv4 socket bound to `port` on the loopback address.
fn socket_inode(port: u16) -> Option<String> {
    let table = std::fs::read_to_string("/proc/net/tcp").ok()?;
    let local = format!("0100007F:{port:04X}");
    table.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        (fields.get(1) == Some(&local.as_str()))
            .then(|| fields.get(9).map(|s| s.to_string()))
            .flatten()
    })
}
