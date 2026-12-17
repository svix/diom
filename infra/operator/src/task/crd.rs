use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::task::{DiomTaskStatus, TaskCommand};

#[derive(Deserialize, Serialize, Clone, Debug, JsonSchema)]
pub struct DiomClusterRef {
    pub name: String,
    pub namespace: Option<String>,
}

/// A Diom Cluster Task
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[kube(
    group = "diom.svix.com",
    version = "v1alpha1",
    kind = "DiomTask",
    namespaced,
    status = "DiomTaskStatus",
    printcolumn = r#"{"name":"Status","type":"string","jsonPath":".status"}"#
)]
pub struct DiomTaskSpec {
    pub diom_cluster: DiomClusterRef,
    pub command: TaskCommand,
}
