use k8s_openapi::apimachinery::pkg::{api::resource::Quantity, util::intstr::IntOrString};
use kube::api::PostParams;
use std::time::Duration;
use test_utils::{
    JsonFastAndLoose as _, TestResult,
    retry::{run_with_many_retries, run_with_retries, run_with_timeout},
};

use crate::common::{TestContextBuilder, has_owner};

#[tokio::test]
async fn test_basic_creation() -> TestResult {
    let env = TestContextBuilder::new().build().await;
    let uid = env.cluster.metadata.uid.as_deref().unwrap();

    let sts_json = serde_json::to_value(&env.sts).unwrap();
    assert_eq!(sts_json["spec"]["replicas"].assert_u64(), 1);
    assert_eq!(
        sts_json["spec"]["template"]["spec"]["containers"][0]["image"].assert_str(),
        crate::common::E2E_IMAGE,
    );

    env.svc_api().get(env.name()).await?;
    env.svc_api()
        .get(&format!("{}-headless", env.name()))
        .await?;

    assert!(has_owner(&env.sts.metadata, uid));
    assert!(has_owner(
        &env.svc_api().get(env.name()).await?.metadata,
        uid
    ));
    assert!(has_owner(
        &env.svc_api()
            .get(&format!("{}-headless", env.name()))
            .await?
            .metadata,
        uid
    ));

    env.wait_for_cluster_ready().await?;

    run_with_retries(async || {
        let cluster = env.cluster_api().get(env.name()).await?;
        let cluster_json = serde_json::to_value(&cluster).unwrap();
        let conditions = cluster_json["status"]["conditions"].assert_array();
        let ready = conditions.iter().find(|c| c["type"] == "Ready");
        anyhow::ensure!(ready.is_some_and(|c| c["status"] == "True" && c["reason"] == "Running"));
        Ok(())
    })
    .await?;

    Ok(())
}

#[tokio::test]
async fn test_replica_update() -> TestResult {
    let env = TestContextBuilder::new().build().await;

    // No PDB at 1 replica.
    assert!(env.pdb_api().get(env.name()).await.is_err());

    let initial_generation = env
        .cluster_api()
        .get(env.name())
        .await?
        .metadata
        .generation
        .unwrap();

    let updated_generation = run_with_retries(async || {
        let mut cluster = env.cluster_api().get(env.name()).await?;
        cluster.spec.diom.replicas = 3;
        let cluster = env
            .cluster_api()
            .replace(env.name(), &PostParams::default(), &cluster)
            .await?;
        Ok(cluster.metadata.generation.unwrap())
    })
    .await?;
    assert_eq!(updated_generation, initial_generation + 1);

    run_with_retries(async || {
        let sts = env.sts_api().get(env.name()).await?;
        anyhow::ensure!(sts.spec.as_ref().unwrap().replicas == Some(3));
        Ok(())
    })
    .await?;

    run_with_retries(async || {
        let pdb = env.pdb_api().get(env.name()).await?;
        anyhow::ensure!(pdb.spec.as_ref().unwrap().min_available == Some(IntOrString::Int(2)));
        Ok(())
    })
    .await?;

    run_with_retries(async || {
        let cluster = env.cluster_api().get(env.name()).await?;
        let status = cluster.status.ok_or_else(|| anyhow::anyhow!("no status"))?;
        anyhow::ensure!(status.observed_generation == updated_generation);
        Ok(())
    })
    .await?;

    Ok(())
}

#[tokio::test]
async fn test_degraded_on_bad_image() -> TestResult {
    let env = TestContextBuilder::new().replicas(3).build().await;

    let mut cluster = env
        .wait_for_cluster_ready_timeout(Duration::from_secs(180))
        .await?;
    cluster.spec.image = format!("{}:nonexistent", crate::common::E2E_IMAGE);
    env.cluster_api()
        .replace(env.name(), &PostParams::default(), &cluster)
        .await?;

    run_with_timeout(
        async || {
            let cluster = env.cluster_api().get(env.name()).await?;
            let cluster_json = serde_json::to_value(&cluster).unwrap();
            let conditions = cluster_json["status"]["conditions"].assert_array();
            let ready = conditions.iter().find(|c| c["type"] == "Ready");
            anyhow::ensure!(
                ready.is_some_and(|c| c["status"] == "False" && c["reason"] == "Degraded")
            );
            Ok(())
        },
        Duration::from_secs(60),
    )
    .await?;

    Ok(())
}

#[tokio::test]
async fn test_spec_env_var_mapping() -> TestResult {
    let env = TestContextBuilder::new()
        .spec_fields(serde_json::json!({
            "logLevel": "debug",
            "logFormat": "json",
            "bootstrap": "some-bootstrap-cfg",
            "opentelemetry": {
                "address": "grpc://otel:4317",
                "metricsAddress": "http://otel:4318/v1/metrics",
                "metricsProtocol": "http",
                "sampleRatio": 0.25,
                "metricsPeriodMs": 5000,
                "serviceName": "my-diom"
            }
        }))
        .build()
        .await;

    let sts_json = serde_json::to_value(&env.sts).unwrap();
    let container_env = sts_json["spec"]["template"]["spec"]["containers"][0]["env"]
        .as_array()
        .unwrap();
    let get_env = |name: &str| {
        container_env
            .iter()
            .find(|e| e["name"] == name)
            .and_then(|e| e["value"].as_str())
            .map(str::to_owned)
    };

    assert_eq!(get_env("DIOM_LOG_LEVEL").as_deref(), Some("debug"));
    assert_eq!(get_env("DIOM_LOG_FORMAT").as_deref(), Some("json"));
    assert_eq!(
        get_env("DIOM_BOOTSTRAP_CFG").as_deref(),
        Some("some-bootstrap-cfg")
    );
    assert_eq!(
        get_env("DIOM_OPENTELEMETRY_ADDRESS").as_deref(),
        Some("grpc://otel:4317")
    );
    assert_eq!(
        get_env("DIOM_OPENTELEMETRY_METRICS_ADDRESS").as_deref(),
        Some("http://otel:4318/v1/metrics")
    );
    assert_eq!(
        get_env("DIOM_OPENTELEMETRY_METRICS_PROTOCOL").as_deref(),
        Some("http")
    );
    assert_eq!(
        get_env("DIOM_OPENTELEMETRY_SAMPLE_RATIO").as_deref(),
        Some("0.25")
    );
    assert_eq!(
        get_env("DIOM_OPENTELEMETRY_METRICS_PERIOD_MS").as_deref(),
        Some("5000")
    );
    assert_eq!(
        get_env("DIOM_OPENTELEMETRY_SERVICE_NAME").as_deref(),
        Some("my-diom")
    );

    Ok(())
}

// TODO: The default storage driver in kind doesn't support
// storage resizing, so we can't currently validate that the PVCs
// themselves have actually been resized.
#[tokio::test]
async fn test_storage_resize() -> TestResult {
    let env = TestContextBuilder::new().build().await;
    env.wait_for_cluster_ready().await?;

    run_with_retries(async || {
        let mut cluster = env.cluster_api().get(env.name()).await?;
        cluster.spec.diom.storage.persistent.size = Quantity("20M".to_string());
        env.cluster_api()
            .replace(env.name(), &PostParams::default(), &cluster)
            .await?;
        Ok(())
    })
    .await?;

    run_with_many_retries(async || {
        let sts = env.sts_api().get(env.name()).await?;
        anyhow::ensure!(sts.metadata.deletion_timestamp.is_none());
        let sts_json = serde_json::to_value(&sts).unwrap();
        let vcts = sts_json["spec"]["volumeClaimTemplates"].assert_array();
        let persistent = vcts
            .iter()
            .find(|t| t["metadata"]["name"] == "persistent")
            .unwrap();
        let size = persistent["spec"]["resources"]["requests"]["storage"].assert_str();
        anyhow::ensure!(size == "20M");
        Ok(())
    })
    .await?;

    Ok(())
}

#[tokio::test]
async fn test_stalled_on_invalid_storage_spec() -> TestResult {
    let env = TestContextBuilder::new()
        .stall_threshold(Duration::from_secs(1))
        .build()
        .await;

    let mut cluster = env.wait_for_cluster_ready().await?;
    cluster.spec.diom.storage.persistent.size = Quantity("not-a-quantity".to_string());
    env.cluster_api()
        .replace(env.name(), &PostParams::default(), &cluster)
        .await?;

    run_with_timeout(
        async || {
            let cluster = env.cluster_api().get(env.name()).await?;
            let cluster_json = serde_json::to_value(&cluster).unwrap();
            let conditions = cluster_json["status"]["conditions"].assert_array();
            let stalled = conditions.iter().find(|c| c["type"] == "Stalled");
            anyhow::ensure!(stalled.is_some_and(|c| c["status"] == "True"));
            let ready = conditions.iter().find(|c| c["type"] == "Ready");
            anyhow::ensure!(
                ready.is_some_and(|c| c["status"] == "False" && c["reason"] == "Failed")
            );
            Ok(())
        },
        Duration::from_secs(30),
    )
    .await?;

    Ok(())
}
