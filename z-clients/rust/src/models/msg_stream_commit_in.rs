// this file is @generated
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize)]
pub struct MsgStreamCommitIn {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,

    pub offset: u64,

    /// Consumer instance committing the offset. When set, the commit is rejected if the partition
    /// has since been reassigned to a different live instance. Required for sticky consumers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer_instance: Option<String>,
}

impl MsgStreamCommitIn {
    pub fn new(offset: u64) -> Self {
        Self {
            namespace: None,
            offset,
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
pub(crate) struct MsgStreamCommitIn_ {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,

    pub topic: String,

    pub consumer_group: String,

    pub offset: u64,

    /// Consumer instance committing the offset. When set, the commit is rejected if the partition
    /// has since been reassigned to a different live instance. Required for sticky consumers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer_instance: Option<String>,
}
