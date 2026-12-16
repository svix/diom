use std::time::Duration;

use kube::Client;

pub(crate) struct OperatorCtx {
    pub client: Client,
    pub requeue_interval: Duration,
    pub stall_threshold: Duration,
}
