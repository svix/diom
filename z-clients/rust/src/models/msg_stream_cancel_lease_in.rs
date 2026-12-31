// this file is @generated
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize)]
pub struct MsgStreamCancelLeaseIn {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,

    /// Consumer instance releasing the lease. When it matches the current sticky owner, ownership
    /// is dropped too, so another instance can take the partition immediately on clean shutdown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer_instance: Option<String>,
}

impl MsgStreamCancelLeaseIn {
    pub fn new() -> Self {
        Self {
            namespace: None,
            consumer_instance: None,
        }
    }

    pub fn with_namespace(mut self, value: impl Into<Option<String>>) -> Self {
        self.namespace = value.into();
        self
    }

    pub fn with_consumer_instance(mut self, value: impl Into<Option<String>>) -> Self {
        self.consumer_instance = value.into();
        self
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct MsgStreamCancelLeaseIn_ {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,

    pub topic: String,

    pub consumer_group: String,

    /// Consumer instance releasing the lease. When it matches the current sticky owner, ownership
    /// is dropped too, so another instance can take the partition immediately on clean shutdown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer_instance: Option<String>,
}
