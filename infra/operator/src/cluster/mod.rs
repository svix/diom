use std::{sync::Arc, time::Duration};

use diom::models::{ClusterStatusOut, ServerState};
use futures_util::StreamExt;
use k8s_openapi::api::apps::v1::StatefulSet;
use kube::{
    Api,
    runtime::{Controller, controller::Error as ControllerError, watcher},
};

pub mod context;
pub mod crd;
pub mod reconciler;
pub mod resources;

use crate::context::OperatorCtx;
use crd::DiomCluster;
use reconciler::{error_policy, reconcile};

pub(crate) async fn run(ctx: Arc<OperatorCtx>) {
    let clusters: Api<DiomCluster> = Api::all(ctx.client.clone());
    let statefulsets: Api<StatefulSet> = Api::all(ctx.client.clone());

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

fn pod_name_from_node_addr(node_addr: &str) -> Option<&str> {
    node_addr
        .strip_prefix("https://")
        .or_else(|| node_addr.strip_prefix("http://"))
        .and_then(|addr| addr.split('.').next())
}

pub(crate) fn node_id_from_cluster_status(
    status: &ClusterStatusOut,
    pod_name: &str,
) -> Option<String> {
    status
        .nodes
        .iter()
        .find(|node| pod_name_from_node_addr(&node.address) == Some(pod_name))
        .map(|node| node.node_id.clone())
}

pub(crate) fn leader_from_cluster_status(status: &ClusterStatusOut) -> Option<String> {
    status
        .nodes
        .iter()
        .find(|node| matches!(node.state, ServerState::Leader))
        .and_then(|node| pod_name_from_node_addr(&node.address))
        .map(|s| s.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pod_name_from_node_addr() {
        let input = [
            "http://diom-0.diom-headless.diom.svc.cluster.local:8625",
            "https://diom-0.diom-headless.diom.svc.cluster.local:8625",
        ];

        for i in input {
            assert_eq!(pod_name_from_node_addr(i), Some("diom-0"));
        }
    }

    #[test]
    fn test_leader_from_cluster_status_out() {
        let status: ClusterStatusOut = serde_json::from_str(
            r#"{
                "cluster_id": "1851b1591e72454597774b0bd69a2ce8",
                "feature_version": 0,
                "cluster_name": "diom",
                "this_node_id": "c6a61a46be9a480ba8e2985b2882676f",
                "this_node_state": "follower",
                "this_node_last_committed_timestamp": 1789162527823,
                "this_node_last_snapshot_id": "1045-1102-1036408880",
                "this_node_last_purged_log_index": 1036407880,
                "nodes": [
                {
                    "node_id": "c6a61a46be9a480ba8e2985b2882676f",
                    "address": "http://diom-0.diom-headless.diom.svc.cluster.local:8625",
                    "state": "follower",
                    "last_committed_log_index": 1036425138,
                    "last_committed_term": 1102
                },
                {
                    "node_id": "ba9df4a1d5c141f4826203d75c334f5e",
                    "address": "http://diom-1.diom-headless.diom.svc.cluster.local:8625",
                    "state": "leader",
                    "last_committed_log_index": 1036425138,
                    "last_committed_term": 1102
                },
                {
                    "node_id": "e46e9270b6bc4ce289e1060156274bb7",
                    "address": "http://diom-2.diom-headless.diom.svc.cluster.local:8625",
                    "state": "follower",
                    "last_committed_log_index": 1036425138,
                    "last_committed_term": 1102
                }
                ]
            }"#,
        )
        .unwrap();

        assert_eq!(
            leader_from_cluster_status(&status),
            Some("diom-1".to_owned())
        );
        assert_eq!(
            node_id_from_cluster_status(&status, "diom-2"),
            Some("e46e9270b6bc4ce289e1060156274bb7".to_owned())
        );
        assert_eq!(node_id_from_cluster_status(&status, "diom-9"), None);
    }
}
