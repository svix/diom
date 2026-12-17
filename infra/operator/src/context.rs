use std::time::Duration;

use kube::Client;

pub(crate) const FIELD_MANAGER: &str = "diom-operator";

pub struct OperatorCtx {
    pub client: Client,
    pub requeue_interval: Duration,
    pub stall_threshold: Duration,
}
