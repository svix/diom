use std::sync::Arc;

use diom::{DiomClient, models::ClusterRemoveNodeIn};
use k8s_openapi::api::core::v1::Pod;
use kube::{
    Client,
    api::{DeleteParams, Patch, PatchParams},
    runtime::controller::Action,
};

use crate::{
    cluster::{context::diom_client, crd::DiomCluster},
    context::{FIELD_MANAGER, OperatorCtx},
    error::{Error, Result},
    task::{DiomTaskStatus, TaskCommand, context::TaskCtx, crd::DiomTask},
};

fn pod_unhealthy(pod: &Pod) -> bool {
    let Some(status) = &pod.status else {
        return true;
    };
    if status.phase.as_deref() != Some("Running") {
        return true;
    }
    status.container_statuses.iter().flatten().any(|c| {
        !c.ready
            || c.state
                .as_ref()
                .and_then(|s| s.waiting.as_ref())
                .and_then(|w| w.reason.as_deref())
                == Some("CrashLoopBackOff")
    })
}

async fn remove_diom_node(diom_client: Arc<DiomClient>) -> Result<()> {
    diom_client
        .cluster_admin()
        .remove_node(ClusterRemoveNodeIn { node_id: todo!() })
        .await?;
    Ok(())
}

struct Reconciler {
    ctx: TaskCtx,
    task: Arc<DiomTask>,
}

impl Reconciler {
    fn new(task: Arc<DiomTask>, client: Client) -> Result<Self> {
        Ok(Self {
            ctx: TaskCtx::new(&task, client)?,
            task,
        })
    }

    async fn run(&self) -> Result<Action> {
        let Some(cluster) = self.find_diom_cluster().await? else {
            tracing::info!(task = self.ctx.name, "Cluster not found. Failing task");
            self.apply_status(DiomTaskStatus::Failed).await?;
            return Ok(Action::await_change());
        };

        let diom_client = diom_client(&cluster)?;

        match &self.task.spec.command {
            TaskCommand::RecreatePod { pod_name } => {
                self.recreate_pod(pod_name, diom_client).await?
            }
        }

        Ok(Action::await_change())
    }

    async fn recreate_pod(
        &self,
        pod_name: &str,
        diom_client: Option<Arc<DiomClient>>,
    ) -> Result<()> {
        ///
        // TODO: Make sure the pod is actually part of the cluster
        ///
        let Some(pod) = self.find_pod(pod_name).await? else {
            tracing::warn!(
                name = %self.ctx.name,
                ns = %self.ctx.ns,
                pod = pod_name,
                "Pod not found, failing task"
            );
            return self.apply_status(DiomTaskStatus::Failed).await;
        };

        if !pod_unhealthy(&pod) {
            // TODO: If pod is leader -- either fail or make it not the leader
            // TODO: If pod is healthy, tell it to shut down or whatever
            let Some(diom_client) = diom_client else {
                todo!()
            };
            remove_diom_node(diom_client).await?;
        }

        let pvc_api = self.ctx.pvc_api();
        for claim in pvc_claim_names(&pod) {
            match pvc_api.delete(&claim, &DeleteParams::default()).await {
                Ok(_) => {
                    tracing::info!(pod = pod_name, claim, "Deleted pvc");
                }
                Err(kube::Error::Api(e)) if e.code == 404 => {
                    tracing::warn!(pod = pod_name, claim, "pvc not found, skipping deletion");
                }
                Err(e) => return Err(e.into()),
            }
        }

        match self
            .ctx
            .pod_api()
            .delete(pod_name, &DeleteParams::default())
            .await
        {
            Ok(_) => {
                tracing::info!(pod = pod_name, "Deleted pod");
            }
            Err(kube::Error::Api(e)) if e.code == 404 => {
                tracing::warn!(pod = pod_name, "pod not found, skipping deletion");
            }
            Err(e) => return Err(e.into()),
        }

        self.apply_status(DiomTaskStatus::Completed).await
    }

    async fn find_diom_cluster(&self) -> Result<Option<DiomCluster>> {
        match self
            .ctx
            .diom_cluster_api()
            .get(&self.task.spec.diom_cluster.name)
            .await
        {
            Ok(cluster) => Ok(Some(cluster)),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn find_pod(&self, pod_name: &str) -> Result<Option<Pod>> {
        match self.ctx.pod_api().get(pod_name).await {
            Ok(pod) => Ok(Some(pod)),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn apply_status(&self, status: DiomTaskStatus) -> Result<()> {
        let status_patch = serde_json::json!({
            "apiVersion": "diom.svix.com/v1alpha1",
            "kind": "DiomTask",
            "status": status,
        });

        self.ctx
            .task_api()
            .patch_status(
                &self.ctx.name,
                &PatchParams::apply(FIELD_MANAGER),
                &Patch::Apply(status_patch),
            )
            .await?;

        Ok(())
    }
}

fn pvc_claim_names(pod: &Pod) -> Vec<String> {
    pod.spec
        .as_ref()
        .and_then(|spec| spec.volumes.as_ref())
        .into_iter()
        .flatten()
        .filter_map(|volume| volume.persistent_volume_claim.as_ref())
        .map(|pvc| pvc.claim_name.clone())
        .collect()
}

pub(crate) async fn reconcile(task: Arc<DiomTask>, ctx: Arc<OperatorCtx>) -> Result<Action> {
    if task.metadata.deletion_timestamp.is_some()
        || matches!(
            task.status,
            Some(DiomTaskStatus::Completed | DiomTaskStatus::Failed)
        )
    {
        return Ok(Action::await_change());
    }

    let r = Reconciler::new(task, ctx.client.clone())?;
    tracing::info!(name = %r.ctx.name, ns = %r.ctx.ns, "Reconciling DiomTask");
    r.run().await
}

pub(crate) fn error_policy(_task: Arc<DiomTask>, err: &Error, ctx: Arc<OperatorCtx>) -> Action {
    tracing::warn!("Reconcile error: {err:?}");
    Action::requeue(ctx.requeue_interval)
}
