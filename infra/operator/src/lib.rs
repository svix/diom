use std::{sync::Arc, time::Duration};

use futures_util::StreamExt;
use k8s_openapi::api::apps::v1::StatefulSet;
use kube::{
    Api, Client,
    runtime::{Controller, controller::Error as ControllerError, watcher},
};

pub mod context;
pub mod crd;
pub mod error;
pub mod labels;
pub mod reconciler;
pub mod resources;

use crd::DiomCluster;
use reconciler::{Context, STALL_THRESHOLD, error_policy, reconcile};

pub async fn run(client: Client) -> anyhow::Result<()> {
    run_with_requeue(client, Duration::from_secs(60)).await
}

pub async fn run_with_requeue(client: Client, requeue_interval: Duration) -> anyhow::Result<()> {
    run_with_config(client, requeue_interval, STALL_THRESHOLD).await
}

pub async fn run_with_config(
    client: Client,
    requeue_interval: Duration,
    stall_threshold: Duration,
) -> anyhow::Result<()> {
    let clusters: Api<DiomCluster> = Api::all(client.clone());
    let statefulsets: Api<StatefulSet> = Api::all(client.clone());

    tracing::info!("Starting diom-operator");

    let ctx = Arc::new(Context {
        client,
        requeue_interval,
        stall_threshold,
    });

    Controller::new(clusters, watcher::Config::default())
        .owns(statefulsets, watcher::Config::default())
        .shutdown_on_signal()
        .run(reconcile, error_policy, ctx)
        .for_each(|res| async move {
            match res {
                Ok(obj) => tracing::info!(
                    "Reconciled {}/{}",
                    obj.0.namespace.as_deref().unwrap_or(""),
                    obj.0.name
                ),
                Err(ControllerError::QueueError(watcher::Error::WatchError(status)))
                    if status.code == 429 =>
                {
                    let tick = status.details.map(|d| d.retry_after_seconds).unwrap_or(5);
                    tracing::info!(sleep = tick, "429 from API, sleeping and retrying");
                    tokio::time::sleep(Duration::from_secs(tick as _)).await;
                }
                Err(ControllerError::QueueError(watcher::Error::WatchError(status))) => {
                    let status_code = status.code;
                    let tick = status.details.map(|d| d.retry_after_seconds).unwrap_or(5);
                    tracing::warn!(
                        sleep = tick,
                        status_code,
                        "Watch error, sleeping and retrying"
                    );
                    tokio::time::sleep(Duration::from_secs(tick as _)).await;
                }
                Err(err) => tracing::error!("Reconcile error: {err:?}"),
            }
        })
        .await;

    Ok(())
}
