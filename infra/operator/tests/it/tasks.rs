use diom_operator::task::crd::DiomTask;
use kube::api::PostParams;
use std::time::Duration;
use test_utils::{TestResult, retry::run_with_timeout};

use crate::common::{E2E_IMAGE, TestContext, TestContextBuilder};

fn recreate_pod_task(name: &str, cluster: &str, pod: &str) -> DiomTask {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "diom.svix.com/v1alpha1",
        "kind": "DiomTask",
        "metadata": { "name": name },
        "spec": {
            "diomCluster": { "name": cluster },
            "command": { "recreatePod": { "podName": pod } }
        }
    }))
    .unwrap()
}

async fn wait_for_task_status(
    env: &TestContext,
    name: &str,
    expected: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    run_with_timeout(
        async || {
            let task = env.task_api().get(name).await?;
            let task_json = serde_json::to_value(&task).unwrap();
            anyhow::ensure!(
                task_json["status"] == expected,
                "status is {}",
                task_json["status"]
            );
            Ok(())
        },
        timeout,
    )
    .await
}

async fn pod_uid(env: &TestContext, name: &str) -> anyhow::Result<String> {
    env.pod_api()
        .get(name)
        .await?
        .metadata
        .uid
        .ok_or_else(|| anyhow::anyhow!("pod has no uid"))
}

async fn pvc_uid(env: &TestContext, name: &str) -> anyhow::Result<String> {
    env.pvc_api()
        .get(name)
        .await?
        .metadata
        .uid
        .ok_or_else(|| anyhow::anyhow!("pvc has no uid"))
}

async fn wait_for_new_uid(
    current: impl AsyncFn() -> anyhow::Result<String>,
    old_uid: &str,
    timeout: Duration,
) -> anyhow::Result<String> {
    run_with_timeout(
        async || {
            let uid = current().await?;
            anyhow::ensure!(uid != old_uid);
            Ok(uid)
        },
        timeout,
    )
    .await
}

#[tokio::test]
async fn test_task_fails_for_missing_cluster_or_pod() -> TestResult {
    let env = TestContextBuilder::new().build().await;
    env.wait_for_cluster_ready().await?;

    env.task_api()
        .create(
            &PostParams::default(),
            &recreate_pod_task("missing-cluster", "does-not-exist", "test-cluster-0"),
        )
        .await?;
    env.task_api()
        .create(
            &PostParams::default(),
            &recreate_pod_task("missing-pod", env.name(), "test-cluster-99"),
        )
        .await?;

    wait_for_task_status(&env, "missing-cluster", "failed", Duration::from_secs(60)).await?;
    wait_for_task_status(&env, "missing-pod", "failed", Duration::from_secs(60)).await?;

    Ok(())
}

#[tokio::test]
async fn test_recreate_unhealthy_pod_replaces_pod_and_pvc() -> TestResult {
    let env = TestContextBuilder::new().build().await;
    let mut cluster = env
        .wait_for_cluster_ready_timeout(Duration::from_secs(180))
        .await?;

    let pod_name = "test-cluster-0";
    let pvc_name = "persistent-test-cluster-0";
    let original_pod_uid = pod_uid(&env, pod_name).await?;
    let original_pvc_uid = pvc_uid(&env, pvc_name).await?;

    // Give cluster a broken image to simulate a broken pod:
    cluster.spec.image = format!("{E2E_IMAGE}:nonexistent");
    env.cluster_api()
        .replace(env.name(), &PostParams::default(), &cluster)
        .await?;

    let broken_pod_uid = wait_for_new_uid(
        async || pod_uid(&env, pod_name).await,
        &original_pod_uid,
        Duration::from_secs(120),
    )
    .await?;
    assert_eq!(pvc_uid(&env, pvc_name).await?, original_pvc_uid);

    env.task_api()
        .create(
            &PostParams::default(),
            &recreate_pod_task("recreate", env.name(), pod_name),
        )
        .await?;
    wait_for_task_status(&env, "recreate", "completed", Duration::from_secs(120)).await?;

    wait_for_new_uid(
        async || pod_uid(&env, pod_name).await,
        &broken_pod_uid,
        Duration::from_secs(120),
    )
    .await?;
    wait_for_new_uid(
        async || pvc_uid(&env, pvc_name).await,
        &original_pvc_uid,
        Duration::from_secs(120),
    )
    .await?;

    Ok(())
}

#[tokio::test]
async fn test_recreate_healthy_pod_replaces_pod_and_pvc() -> TestResult {
    let env = TestContextBuilder::new()
        .replicas(3)
        .diom_access()
        .build()
        .await;
    env.wait_for_cluster_ready_timeout(Duration::from_secs(180))
        .await?;

    let ordinal = rand::random_range(0..3);
    println!("recreating test-cluster-{ordinal}");
    let pod_name = format!("test-cluster-{ordinal}");
    let pvc_name = format!("persistent-test-cluster-{ordinal}");
    let original_pod_uid = pod_uid(&env, &pod_name).await?;
    let original_pvc_uid = pvc_uid(&env, &pvc_name).await?;

    env.task_api()
        .create(
            &PostParams::default(),
            &recreate_pod_task("recreate", env.name(), &pod_name),
        )
        .await?;
    wait_for_task_status(&env, "recreate", "completed", Duration::from_secs(180)).await?;

    wait_for_new_uid(
        async || pod_uid(&env, &pod_name).await,
        &original_pod_uid,
        Duration::from_secs(120),
    )
    .await?;
    wait_for_new_uid(
        async || pvc_uid(&env, &pvc_name).await,
        &original_pvc_uid,
        Duration::from_secs(120),
    )
    .await?;
    env.wait_for_cluster_ready_timeout(Duration::from_secs(180))
        .await?;

    Ok(())
}
