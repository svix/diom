use diom_core::types::NonZeroDurationMs;
use serde_json::json;
use test_utils::{
    JsonFastAndLoose as _, StatusCode, TestResult,
    retry::run_with_retries,
    server::{TEST_ADMIN_TOKEN, TestServerBuilder},
};

#[tokio::test]
async fn test_cluster_id_roundtrips_log_purge() -> TestResult {
    // start up one server
    let s1_context = TestServerBuilder::with_default_config()
        .token(TEST_ADMIN_TOKEN.to_owned())
        .tap_cfg(|cfg| {
            cfg.cluster.auto_initialize = true;
            cfg.cluster.minimum_snapshot_interval = NonZeroDurationMs::from_secs(3).unwrap();
            cfg.cluster.snapshot_after_writes = 10.into();
        })
        .build()
        .await;

    let client = &s1_context.client;

    // do a bunch of writes to it to force a snapshot
    for i in 0..11u32 {
        client
            .post("v1.kv.set")
            .json(json!({
                "key": format!("key{i}"),
                "value": i.to_be_bytes(),
                "behavior": "upsert"
            }))
            .await?
            .ensure(StatusCode::OK)?;
    }

    // now wait for it to snapshot (and purge)
    run_with_retries(async || {
        let response = client
            .get("v1.cluster-admin.status")
            .await?
            .ensure(StatusCode::OK)?;
        let body = response.json();
        assert_eq!(
            body["cluster_id"].assert_str(),
            s1_context.cluster_id.to_string()
        );
        more_asserts::assert_ge!(
            body["nodes"].assert_array()[0]["last_committed_log_index"].assert_u64(),
            10
        );
        anyhow::ensure!(body["this_node_last_purged_log_index"].is_u64());
        Ok(())
    })
    .await?;

    // now start up another node; it should have to snapshot
    let s2_context = TestServerBuilder::with_default_config()
        .token(TEST_ADMIN_TOKEN.to_owned())
        .tap_cfg(|cfg| {
            cfg.cluster.auto_initialize = true;
            cfg.cluster.minimum_snapshot_interval = NonZeroDurationMs::from_secs(3).unwrap();
            cfg.cluster.snapshot_after_writes = 10.into();
            cfg.cluster.seed_nodes = vec![s1_context.repl_addr.into()]
        })
        .build()
        .await;

    let response = s2_context
        .client
        .get("v1.cluster-admin.status")
        .await?
        .ensure(StatusCode::OK)?;
    let body = response.json();
    assert_eq!(
        body["cluster_id"].assert_str(),
        s1_context.cluster_id.to_string()
    );

    Ok(())
}

/// When a node initializes a cluster together with the peers it discovered, the first election
/// needs their votes, and it is not certain to win. The cluster id used to be written right after
/// initializing, before any leader existed, which failed and left the cluster without an id for
/// good.
#[tokio::test]
async fn cluster_initialized_with_discovered_peers_gets_an_id() -> TestResult {
    let mut repl_listeners = vec![];
    for _ in 0..3 {
        repl_listeners.push(tokio::net::TcpListener::bind("127.0.0.1:0").await?);
    }
    let repl_addrs: Vec<_> = repl_listeners
        .iter()
        .map(|l| l.local_addr().unwrap())
        .collect();

    let mut nodes = vec![];
    for (idx, listener) in repl_listeners.into_iter().enumerate() {
        let seeds = repl_addrs
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != idx)
            .map(|(_, addr)| (*addr).into())
            .collect();
        nodes.push(
            TestServerBuilder::with_default_config()
                .token(TEST_ADMIN_TOKEN.to_owned())
                .repl_listener(listener)
                .tap_cfg(|cfg| {
                    cfg.cluster.auto_initialize = idx == 0;
                    cfg.cluster.seed_nodes = seeds;
                    // give the other nodes time to come up, so the first one finds them
                    cfg.cluster.startup_discovery_delay = 500.into();
                })
                .build_uninitialized()
                .await,
        );
    }

    for node in &nodes {
        run_with_retries(async || {
            let body = node
                .client
                .get("v1.cluster-admin.status")
                .await?
                .ensure(StatusCode::OK)?
                .json();
            anyhow::ensure!(
                body["nodes"].assert_array().len() == 3,
                "not formed: {body}"
            );
            anyhow::ensure!(body["cluster_id"].is_string(), "no cluster id: {body}");
            Ok(())
        })
        .await?;
    }
    Ok(())
}
