use std::{sync::Arc, time::Duration};

use kube::Client;

pub mod cluster;
pub mod context;
pub mod error;
pub mod labels;
pub mod task;

use cluster::reconciler::STALL_THRESHOLD;
use context::{DiomConnection, OperatorCtx};

pub async fn run(client: Client) -> anyhow::Result<()> {
    run_with_requeue(client, Duration::from_secs(60)).await
}

pub async fn run_with_requeue(client: Client, requeue_interval: Duration) -> anyhow::Result<()> {
    run_with_config(
        client,
        requeue_interval,
        STALL_THRESHOLD,
        DiomConnection::from_env(),
    )
    .await
}

pub async fn run_with_config(
    client: Client,
    requeue_interval: Duration,
    stall_threshold: Duration,
    diom: DiomConnection,
) -> anyhow::Result<()> {
    tracing::info!("Starting diom-operator");

    let ctx = Arc::new(OperatorCtx {
        client: client.clone(),
        requeue_interval,
        stall_threshold,
        diom,
    });

    tokio::join!(
        {
            let ctx = ctx.clone();
            async move {
                cluster::run(ctx).await;
            }
        },
        async move {
            task::run(ctx).await;
        }
    );

    Ok(())
}
