use std::{sync::Arc, time::Duration};

use futures_util::StreamExt;
use k8s_openapi::api::apps::v1::StatefulSet;
use kube::{
    Api, Client,
    runtime::{Controller, controller::Error as ControllerError, watcher},
};

pub mod context;
pub mod crd;
pub mod reconciler;
pub mod resources;

use crate::context::OperatorCtx;
use crd::DiomCluster;
use reconciler::{error_policy, reconcile};

pub(crate) async fn run(client: Client, ctx: Arc<OperatorCtx>) {
    let clusters: Api<DiomCluster> = Api::all(client.clone());
    let statefulsets: Api<StatefulSet> = Api::all(client);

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
                Err(ControllerError::QueueError(watcher::Error::WatchError(status)))
                    if status.code == 410 =>
                {
                    tracing::warn!("Watch expired, relisting: {status:?}");
                }
                Err(err) => tracing::error!("Reconcile error: {err:?}"),
            }
        })
        .await;
}
