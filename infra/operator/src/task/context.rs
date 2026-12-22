use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
use kube::{Api, Client, ResourceExt};

use crate::{
    cluster::crd::DiomCluster,
    error::{Error, Result},
    task::crd::DiomTask,
};

pub(crate) struct TaskCtx {
    pub client: Client,
    pub ns: String,
    pub name: String,
    pub cluster_ns: String,
}

impl TaskCtx {
    pub(crate) fn new(task: &DiomTask, client: Client) -> Result<Self> {
        let ns = task.namespace().ok_or(Error::MissingField("namespace"))?;
        let name = task.name_any();
        let cluster_ns = task
            .spec
            .diom_cluster
            .namespace
            .clone()
            .unwrap_or_else(|| ns.clone());

        Ok(Self {
            client,
            ns,
            name,
            cluster_ns,
        })
    }

    pub(crate) fn diom_cluster_api(&self) -> Api<DiomCluster> {
        Api::namespaced(self.client.clone(), &self.cluster_ns)
    }

    pub(crate) fn task_api(&self) -> Api<DiomTask> {
        Api::namespaced(self.client.clone(), &self.ns)
    }

    pub(crate) fn pod_api(&self) -> Api<Pod> {
        Api::namespaced(self.client.clone(), &self.cluster_ns)
    }

    pub(crate) fn pvc_api(&self) -> Api<PersistentVolumeClaim> {
        Api::namespaced(self.client.clone(), &self.cluster_ns)
    }
}
