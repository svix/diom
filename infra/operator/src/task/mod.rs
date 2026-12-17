use std::{sync::Arc, time::Duration};

use futures_util::StreamExt;
use kube::{
    Api,
    runtime::{Controller, controller::Error as ControllerError, watcher},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{context::OperatorCtx, task::crd::DiomTask};
use reconciler::{error_policy, reconcile};

pub mod context;
pub mod crd;
mod reconciler;

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum TaskCommand {
    RecreatePod { pod_name: String },
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum DiomTaskStatus {
    Completed,
    Failed,
    Retrying,
}

pub(crate) async fn run(ctx: Arc<OperatorCtx>) {
    let tasks: Api<DiomTask> = Api::all(ctx.client.clone());
    Controller::new(tasks, watcher::Config::default())
        // .owns(statefulsets, watcher::Config::default())
        .shutdown_on_signal()
        .run(reconcile, error_policy, ctx)
        .for_each(|res| async move {
            match res {
                Ok(obj) => tracing::info!(
                    "Completed DiomTask {}/{}",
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
                Err(err) => tracing::error!("DiomTask failure: {err:?}"),
            }
        })
        .await;
}
