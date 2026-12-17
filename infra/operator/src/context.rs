use std::time::Duration;

use kube::Client;

pub(crate) const FIELD_MANAGER: &str = "diom-operator";

#[derive(Clone, Debug, Default)]
pub struct DiomConnection {
    pub admin_token: Option<String>,
    pub server_url: Option<String>,
}

impl DiomConnection {
    pub fn from_env() -> Self {
        Self {
            admin_token: std::env::var("DIOM_ADMIN_TOKEN").ok(),
            server_url: None,
        }
    }
}

pub struct OperatorCtx {
    pub client: Client,
    pub requeue_interval: Duration,
    pub stall_threshold: Duration,
    pub diom: DiomConnection,
}
