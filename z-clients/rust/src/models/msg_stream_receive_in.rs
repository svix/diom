// this file is @generated
use serde::{Deserialize, Serialize};

use super::seek_position::SeekPosition;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct MsgStreamReceiveIn {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<u16>,

    #[serde(
        rename = "lease_duration_ms",
        skip_serializing_if = "Option::is_none",
        default,
        with = "crate::duration_ms_serde::optional"
    )]
    pub lease_duration: Option<std::time::Duration>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_starting_position: Option<SeekPosition>,

    /// Maximum time (in milliseconds) to wait for messages before returning.
    #[serde(
        rename = "batch_wait_ms",
        skip_serializing_if = "Option::is_none",
        default,
        with = "crate::duration_ms_serde::optional"
    )]
    pub batch_wait: Option<std::time::Duration>,

    /// Optional stable identifier for this consumer instance. When set, the partitions it reads
    /// stay locked to it while it keeps polling (sticky consumption). When absent, consumers in
    /// the group compete for partitions as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer_instance: Option<String>,

    /// How long a sticky consumer keeps owning its partitions after a poll. Only meaningful
    /// alongside `consumer_instance`. Defaults to the lease duration, and is never shorter than it.
    #[serde(
        rename = "held_by_consumer_ttl_ms",
        skip_serializing_if = "Option::is_none",
        default,
        with = "crate::duration_ms_serde::optional"
    )]
    pub held_by_consumer_ttl: Option<std::time::Duration>,
}

impl MsgStreamReceiveIn {
    pub fn new() -> Self {
        Self {
            namespace: None,
            batch_size: None,
            lease_duration: None,
            default_starting_position: None,
            batch_wait: None,
            consumer_instance: None,
            held_by_consumer_ttl: None,
        }
    }

    pub fn with_namespace(mut self, value: impl Into<Option<String>>) -> Self {
        self.namespace = value.into();
        self
    }

    pub fn with_batch_size(mut self, value: impl Into<Option<u16>>) -> Self {
        self.batch_size = value.into();
        self
    }

    pub fn with_lease_duration(mut self, value: impl Into<Option<std::time::Duration>>) -> Self {
        self.lease_duration = value.into();
        self
    }

    pub fn with_default_starting_position(
        mut self,
        value: impl Into<Option<SeekPosition>>,
    ) -> Self {
        self.default_starting_position = value.into();
        self
    }

    pub fn with_batch_wait(mut self, value: impl Into<Option<std::time::Duration>>) -> Self {
        self.batch_wait = value.into();
        self
    }

    pub fn with_consumer_instance(mut self, value: impl Into<Option<String>>) -> Self {
        self.consumer_instance = value.into();
        self
    }

    pub fn with_held_by_consumer_ttl(
        mut self,
        value: impl Into<Option<std::time::Duration>>,
    ) -> Self {
        self.held_by_consumer_ttl = value.into();
        self
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct MsgStreamReceiveIn_ {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,

    pub topic: String,

    pub consumer_group: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<u16>,

    #[serde(
        rename = "lease_duration_ms",
        skip_serializing_if = "Option::is_none",
        default,
        with = "crate::duration_ms_serde::optional"
    )]
    pub lease_duration: Option<std::time::Duration>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_starting_position: Option<SeekPosition>,

    /// Maximum time (in milliseconds) to wait for messages before returning.
    #[serde(
        rename = "batch_wait_ms",
        skip_serializing_if = "Option::is_none",
        default,
        with = "crate::duration_ms_serde::optional"
    )]
    pub batch_wait: Option<std::time::Duration>,

    /// Optional stable identifier for this consumer instance. When set, the partitions it reads
    /// stay locked to it while it keeps polling (sticky consumption). When absent, consumers in
    /// the group compete for partitions as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consumer_instance: Option<String>,

    /// How long a sticky consumer keeps owning its partitions after a poll. Only meaningful
    /// alongside `consumer_instance`. Defaults to the lease duration, and is never shorter than it.
    #[serde(
        rename = "held_by_consumer_ttl_ms",
        skip_serializing_if = "Option::is_none",
        default,
        with = "crate::duration_ms_serde::optional"
    )]
    pub held_by_consumer_ttl: Option<std::time::Duration>,
}
