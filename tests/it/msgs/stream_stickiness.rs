use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use diom_backend::core::cluster::latest_supported_feature_version;
use diom_msgs::entities::partition_for_key;
use rand::{SeedableRng, rngs::SmallRng};
use serde_json::{Value, json};
use test_utils::{
    JsonFastAndLoose as _, StatusCode, TestClient, TestResult,
    server::{TEST_ADMIN_TOKEN, TestContext, TestServerBuilder},
};

/// Finds a message key that hashes to `target_partition` for a topic with `partition_count`
/// partitions, so tests can place messages on a specific partition deterministically.
fn key_for_partition(partition_count: u16, target_partition: u16) -> String {
    let mut rng = SmallRng::seed_from_u64(0);
    (0..)
        .map(|i| format!("k{i}"))
        .find(|key| {
            partition_for_key(Some(key), partition_count, &mut rng).get() == target_partition
        })
        .expect("a key hashing to the target partition exists")
}

/// Commits the highest offset seen for each partition in a received batch, as `instance`.
#[allow(clippy::disallowed_types)] // serde_json::Value okay for tests
async fn commit_batch(
    client: &TestClient,
    namespace: &str,
    consumer_group: &str,
    instance: &str,
    msgs: &[Value],
) {
    let mut last_offset: BTreeMap<String, u64> = BTreeMap::new();
    for m in msgs {
        let topic = m["topic"].assert_str().to_owned();
        let offset = m["offset"].assert_u64();
        last_offset
            .entry(topic)
            .and_modify(|o| *o = (*o).max(offset))
            .or_insert(offset);
    }
    for (topic, offset) in last_offset {
        client
            .post("v1.msgs.stream.commit")
            .json(json!({
                "namespace": namespace,
                "topic": topic,
                "consumer_group": consumer_group,
                "offset": offset,
                "consumer_instance": instance,
            }))
            .await
            .expect("commit request")
            .expect(StatusCode::OK);
    }
}

/// The distinct partition suffixes (`~n`) across a received batch.
#[allow(clippy::disallowed_types)] // serde_json::Value okay for tests
fn partitions_of(msgs: &[Value]) -> BTreeSet<&str> {
    msgs.iter().map(|m| m["topic"].assert_str()).collect()
}

/// A single-node server with stream stickiness active (the build's latest feature version).
async fn sticky_server() -> TestContext {
    TestServerBuilder::with_default_config()
        .token(TEST_ADMIN_TOKEN.to_owned())
        .set_feature_version(latest_supported_feature_version())
        .build()
        .await
}

/// Publishes `count` messages to a topic, all under the same key so they land on one partition.
async fn publish(client: &TestClient, namespace: &str, topic: &str, key: &str, count: usize) {
    let msgs: Vec<_> = (0..count)
        .map(|i| json!({ "value": format!("m{i}").as_bytes(), "key": key }))
        .collect();
    client
        .post("v1.msgs.publish")
        .json(json!({ "namespace": namespace, "topic": topic, "msgs": msgs }))
        .await
        .expect("publish request")
        .expect(StatusCode::OK);
}

#[tokio::test]
async fn sticky_owner_keeps_partition_across_commit_until_hold_lapses() -> TestResult {
    let ctx = sticky_server().await;
    let client = &ctx.client;

    client
        .post("v1.msgs.namespace.configure")
        .json(json!({ "name": "ns" }))
        .await?
        .expect(StatusCode::OK);

    publish(client, "ns", "t1", "k", 5).await;

    // Instance "a" receives and owns the single partition for a minute.
    let r_a = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 5,
            "lease_duration_ms": 60_000,
            "held_by_consumer_ttl_ms": 60_000,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs = r_a["msgs"].assert_array();
    assert_eq!(msgs.len(), 5);
    let partition_topic = msgs[0]["topic"].assert_str().to_owned();
    let last_offset = msgs[4]["offset"].assert_u64();

    // Committing the whole batch must preserve ownership, not release the partition.
    client
        .post("v1.msgs.stream.commit")
        .json(json!({
            "namespace": "ns",
            "topic": partition_topic,
            "consumer_group": "cg",
            "offset": last_offset,
            "consumer_instance": "a",
        }))
        .await?
        .expect(StatusCode::OK);

    // More messages arrive that a non-owner could read if exclusivity were broken.
    publish(client, "ns", "t1", "k", 3).await;

    // Instance "b" is shut out while "a" still owns the partition, even though it is now idle.
    client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "b",
            "batch_size": 5,
        }))
        .await?
        .expect(StatusCode::BAD_REQUEST);

    // Once the hold lapses, "b" may take the partition and read the pending messages.
    ctx.time.fast_forward(Duration::from_millis(61_000));
    let r_b = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "b",
            "batch_size": 5,
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    assert_eq!(r_b["msgs"].assert_array().len(), 3);

    Ok(())
}

#[tokio::test]
async fn late_joiner_rebalances_to_a_disjoint_split() -> TestResult {
    let ctx = sticky_server().await;
    let client = &ctx.client;

    client
        .post("v1.msgs.namespace.configure")
        .json(json!({ "name": "ns" }))
        .await?
        .expect(StatusCode::OK);
    client
        .post("v1.msgs.topic.configure")
        .json(json!({ "namespace": "ns", "topic": "t1", "partitions": 3 }))
        .await?
        .expect(StatusCode::OK);

    let keys: Vec<String> = (0..3).map(|p| key_for_partition(3, p)).collect();

    // One message per partition, drained and committed by the lone consumer "a", which (correctly)
    // owns all three partitions.
    for key in &keys {
        publish(client, "ns", "t1", key, 1).await;
    }
    let r_a = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 10,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs_a = r_a["msgs"].assert_array();
    assert_eq!(
        partitions_of(msgs_a).len(),
        3,
        "lone consumer owns all partitions"
    );
    commit_batch(client, "ns", "cg", "a", msgs_a).await;

    // Fresh messages arrive on every partition.
    for key in &keys {
        publish(client, "ns", "t1", key, 1).await;
    }

    // "b" joins and pulls one idle partition, settling the split to 2-1 (never 3-0).
    let r_b = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "b",
            "batch_size": 10,
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs_b = r_b["msgs"].assert_array();
    let b_partitions = partitions_of(msgs_b);
    assert_eq!(
        b_partitions.len(),
        1,
        "late joiner takes exactly one partition per poll"
    );

    // "a" re-polls and now reads only the two partitions it still owns.
    let r_a2 = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 10,
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs_a2 = r_a2["msgs"].assert_array();
    let a_partitions = partitions_of(msgs_a2);
    assert_eq!(
        a_partitions.len(),
        2,
        "owner keeps the other two partitions"
    );

    assert!(
        a_partitions.is_disjoint(&b_partitions),
        "the two instances own disjoint partitions"
    );
    let all: BTreeSet<&str> = a_partitions.union(&b_partitions).copied().collect();
    assert_eq!(all.len(), 3, "together they cover every partition");

    Ok(())
}

#[tokio::test]
async fn commit_from_a_reassigned_instance_is_fenced() -> TestResult {
    let ctx = sticky_server().await;
    let client = &ctx.client;

    client
        .post("v1.msgs.namespace.configure")
        .json(json!({ "name": "ns" }))
        .await?
        .expect(StatusCode::OK);

    publish(client, "ns", "t1", "k", 3).await;

    // "a" takes the partition with a short hold and leaves the batch uncommitted.
    let r_a = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 3,
            "lease_duration_ms": 1_000,
            "held_by_consumer_ttl_ms": 1_000,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs_a = r_a["msgs"].assert_array();
    assert_eq!(msgs_a.len(), 3);
    let partition_topic = msgs_a[0]["topic"].assert_str().to_owned();
    let last_offset = msgs_a[2]["offset"].assert_u64();

    // The hold and the in-flight batch both lapse, so "b" may take over and gets the uncommitted
    // messages redelivered from the committed cursor.
    ctx.time.fast_forward(Duration::from_millis(2_000));
    let r_b = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "b",
            "batch_size": 3,
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    assert_eq!(r_b["msgs"].assert_array().len(), 3);

    // "a"'s late commit is fenced out because the partition now belongs to "b".
    client
        .post("v1.msgs.stream.commit")
        .json(json!({
            "namespace": "ns",
            "topic": partition_topic,
            "consumer_group": "cg",
            "offset": last_offset,
            "consumer_instance": "a",
        }))
        .await?
        .expect(StatusCode::BAD_REQUEST);

    // "b"'s own commit still succeeds, so its lease was left intact.
    client
        .post("v1.msgs.stream.commit")
        .json(json!({
            "namespace": "ns",
            "topic": partition_topic,
            "consumer_group": "cg",
            "offset": last_offset,
            "consumer_instance": "b",
        }))
        .await?
        .expect(StatusCode::OK);

    Ok(())
}

#[tokio::test]
async fn receive_without_an_instance_stays_competing_consumer() -> TestResult {
    // Even with stickiness available, a receive that sends no consumer instance records no
    // ownership, so after a commit the partition is immediately free to the next anonymous poll.
    let ctx = sticky_server().await;
    let client = &ctx.client;

    client
        .post("v1.msgs.namespace.configure")
        .json(json!({ "name": "ns" }))
        .await?
        .expect(StatusCode::OK);

    publish(client, "ns", "t1", "k", 3).await;

    let r1 = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "batch_size": 3,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs = r1["msgs"].assert_array();
    assert_eq!(msgs.len(), 3);
    let partition_topic = msgs[0]["topic"].assert_str().to_owned();
    let last_offset = msgs[2]["offset"].assert_u64();

    client
        .post("v1.msgs.stream.commit")
        .json(json!({
            "namespace": "ns",
            "topic": partition_topic,
            "consumer_group": "cg",
            "offset": last_offset,
        }))
        .await?
        .expect(StatusCode::OK);

    publish(client, "ns", "t1", "k", 2).await;

    // No ownership was retained, so a fresh anonymous poll reads the new messages right away.
    let r2 = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "batch_size": 3,
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    assert_eq!(r2["msgs"].assert_array().len(), 2);

    Ok(())
}

#[tokio::test]
async fn cancel_lease_releases_ownership_for_immediate_handoff() -> TestResult {
    let ctx = sticky_server().await;
    let client = &ctx.client;

    client
        .post("v1.msgs.namespace.configure")
        .json(json!({ "name": "ns" }))
        .await?
        .expect(StatusCode::OK);

    publish(client, "ns", "t1", "k", 3).await;

    // "a" takes and fully commits the partition, so it is idle but still owned.
    let r_a = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 3,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs_a = r_a["msgs"].assert_array();
    let partition_topic = msgs_a[0]["topic"].assert_str().to_owned();
    let last_offset = msgs_a[2]["offset"].assert_u64();
    client
        .post("v1.msgs.stream.commit")
        .json(json!({
            "namespace": "ns",
            "topic": partition_topic,
            "consumer_group": "cg",
            "offset": last_offset,
            "consumer_instance": "a",
        }))
        .await?
        .expect(StatusCode::OK);

    publish(client, "ns", "t1", "k", 2).await;

    // While "a" owns it, "b" is shut out.
    client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "b",
            "batch_size": 3,
        }))
        .await?
        .expect(StatusCode::BAD_REQUEST);

    // "a" releases the idle partition on clean shutdown.
    client
        .post("v1.msgs.stream.cancel-lease")
        .json(json!({
            "namespace": "ns",
            "topic": partition_topic,
            "consumer_group": "cg",
            "consumer_instance": "a",
        }))
        .await?
        .expect(StatusCode::OK);

    // "b" can now take it immediately, without waiting for the hold to lapse.
    let r_b = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "b",
            "batch_size": 3,
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    assert_eq!(r_b["msgs"].assert_array().len(), 2);

    Ok(())
}

#[tokio::test]
async fn non_sticky_consumer_does_not_steal_a_sticky_owned_partition() -> TestResult {
    // A non-sticky receive in the same group must respect sticky ownership. While an instance owns
    // a partition and keeps polling, an anonymous consumer is shut out instead of stealing a read
    // it could never commit (commit fencing would reject it).
    let ctx = sticky_server().await;
    let client = &ctx.client;

    client
        .post("v1.msgs.namespace.configure")
        .json(json!({ "name": "ns" }))
        .await?
        .expect(StatusCode::OK);

    publish(client, "ns", "t1", "k", 5).await;

    // "a" takes and fully commits the partition, which it keeps owning while idle.
    let r_a = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 5,
            "lease_duration_ms": 60_000,
            "held_by_consumer_ttl_ms": 60_000,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs_a = r_a["msgs"].assert_array();
    assert_eq!(msgs_a.len(), 5);
    let partition_topic = msgs_a[0]["topic"].assert_str().to_owned();
    let last_offset = msgs_a[4]["offset"].assert_u64();
    client
        .post("v1.msgs.stream.commit")
        .json(json!({
            "namespace": "ns",
            "topic": partition_topic,
            "consumer_group": "cg",
            "offset": last_offset,
            "consumer_instance": "a",
        }))
        .await?
        .expect(StatusCode::OK);

    // New messages arrive on the idle, still-owned partition.
    publish(client, "ns", "t1", "k", 3).await;

    // An anonymous consumer in the same group is shut out, not handed "a"'s partition.
    client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "batch_size": 5,
        }))
        .await?
        .expect(StatusCode::BAD_REQUEST);

    // The messages were never stolen, so "a" still reads them on its next poll.
    let r_a2 = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 5,
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    assert_eq!(r_a2["msgs"].assert_array().len(), 3);

    Ok(())
}

#[tokio::test]
async fn sticky_consumer_locks_one_partition_then_expands_on_the_next_poll() -> TestResult {
    // A sticky consumer only locks what it reads to fill a batch. With two partitions of five
    // messages each and a batch size of five, the first poll fills from one partition and locks
    // only that one. The next poll, needing more, reads and locks the second.
    let ctx = sticky_server().await;
    let client = &ctx.client;

    client
        .post("v1.msgs.namespace.configure")
        .json(json!({ "name": "ns" }))
        .await?
        .expect(StatusCode::OK);
    client
        .post("v1.msgs.topic.configure")
        .json(json!({ "namespace": "ns", "topic": "t1", "partitions": 2 }))
        .await?
        .expect(StatusCode::OK);

    let k0 = key_for_partition(2, 0);
    let k1 = key_for_partition(2, 1);
    publish(client, "ns", "t1", &k0, 5).await;
    publish(client, "ns", "t1", &k1, 5).await;

    // First poll fills the batch from a single partition, so only that one is locked.
    let r1 = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 5,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs1 = r1["msgs"].assert_array();
    assert_eq!(msgs1.len(), 5);
    let first = partitions_of(msgs1);
    assert_eq!(
        first.len(),
        1,
        "a single batch is filled from one partition"
    );
    commit_batch(client, "ns", "cg", "a", msgs1).await;

    // Second poll needs more, so it reads and locks the other partition.
    let r2 = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 5,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs2 = r2["msgs"].assert_array();
    assert_eq!(msgs2.len(), 5);
    let second = partitions_of(msgs2);
    assert_eq!(second.len(), 1);
    assert!(
        first.is_disjoint(&second),
        "the second poll reads the partition the first did not"
    );

    Ok(())
}

#[tokio::test]
async fn non_sticky_consumer_reads_the_partition_a_sticky_consumer_left_free() -> TestResult {
    // Because a sticky consumer locks only the partition it filled its batch from, the other
    // partition stays free, so a non-sticky consumer in the same group reads it.
    let ctx = sticky_server().await;
    let client = &ctx.client;

    client
        .post("v1.msgs.namespace.configure")
        .json(json!({ "name": "ns" }))
        .await?
        .expect(StatusCode::OK);
    client
        .post("v1.msgs.topic.configure")
        .json(json!({ "namespace": "ns", "topic": "t1", "partitions": 2 }))
        .await?
        .expect(StatusCode::OK);

    let k0 = key_for_partition(2, 0);
    let k1 = key_for_partition(2, 1);
    publish(client, "ns", "t1", &k0, 5).await;
    publish(client, "ns", "t1", &k1, 5).await;

    // Sticky "a" fills its batch from one partition and locks only that one.
    let r_a = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "consumer_instance": "a",
            "batch_size": 5,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs_a = r_a["msgs"].assert_array();
    assert_eq!(msgs_a.len(), 5);
    let sticky_partition = partitions_of(msgs_a);
    assert_eq!(sticky_partition.len(), 1);

    // The non-sticky consumer reads the partition "a" left free.
    let r_anon = client
        .post("v1.msgs.stream.receive")
        .json(json!({
            "namespace": "ns",
            "topic": "t1",
            "consumer_group": "cg",
            "batch_size": 5,
            "default_starting_position": "earliest",
        }))
        .await?
        .expect(StatusCode::OK)
        .json();
    let msgs_anon = r_anon["msgs"].assert_array();
    assert_eq!(msgs_anon.len(), 5);
    let anon_partition = partitions_of(msgs_anon);
    assert!(
        sticky_partition.is_disjoint(&anon_partition),
        "the non-sticky consumer reads the free partition, not the sticky-locked one"
    );

    Ok(())
}
