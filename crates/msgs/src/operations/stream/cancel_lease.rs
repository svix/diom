use diom_core::{PersistableValue, task::spawn_blocking_in_current_span, types::UnixTimestampMs};
use diom_error::{Error, OptionExt as _, Result};
use diom_id::NamespaceId;
use fjall_utils::{TableRow, WriteBatchExt};
use serde::{Deserialize, Serialize};

use diom_operations::STREAM_STICKINESS_FEATURE_VERSION;

use crate::{
    State,
    entities::{ConsumerGroup, ConsumerInstanceId, TopicPartition},
    storage::{StreamLeaseKey, StreamLeaseRow, TopicKey, TopicRow},
};

use super::super::{MsgsRaftState, MsgsRequest, StreamCancelLeaseResponse};

#[derive(Debug, Clone, Serialize, Deserialize, PersistableValue)]
pub struct StreamCancelLeaseOperation {
    namespace_id: NamespaceId,
    pub(crate) topic: TopicPartition,
    consumer_group: ConsumerGroup,
    /// Sticky consumer instance releasing the partition. When it matches the current owner, sticky
    /// ownership is dropped so another instance can take over immediately. `None` is an anonymous
    /// release from the base competing-consumer path.
    #[serde(default)]
    consumer: Option<ConsumerInstanceId>,
}

impl StreamCancelLeaseOperation {
    pub fn new(
        namespace_id: NamespaceId,
        topic: TopicPartition,
        consumer_group: ConsumerGroup,
        consumer: Option<ConsumerInstanceId>,
    ) -> Self {
        Self {
            namespace_id,
            topic,
            consumer_group,
            consumer,
        }
    }

    #[tracing::instrument(skip_all, level = "debug")]
    async fn apply_real(
        self,
        state: &State,
        now: UnixTimestampMs,
        feature_version: diom_operations::FeatureVersion,
    ) -> Result<StreamCancelLeaseResponseData> {
        let state = state.clone();

        spawn_blocking_in_current_span(move || {
            let topic_row = TopicRow::fetch(
                &state.metadata_tables,
                TopicKey::build_key(&self.namespace_id, &self.topic.topic),
            )?
            .ok_or_not_found("topic")?;

            let key = StreamLeaseKey::build_key(
                &topic_row.id,
                &self.topic.partition,
                &self.consumer_group,
            );

            let lease =
                StreamLeaseRow::fetch(&state.metadata_tables, key.clone())?.ok_or_else(|| {
                    Error::bad_request("behavior-error", "no active lease for partition")
                })?;

            let sticky = feature_version >= STREAM_STICKINESS_FEATURE_VERSION;
            let owned_by_me =
                sticky && self.consumer.is_some() && lease.owner(now) == self.consumer.as_ref();

            // Today's rule lets a caller release an active in-flight lease. A sticky owner may also
            // release a partition it owns while idle, to hand off immediately on clean shutdown.
            if lease.expiry <= now && !owned_by_me {
                return Err(Error::bad_request(
                    "behavior-error",
                    "no active lease for partition",
                ));
            }

            let mut updated = lease;
            updated.expiry = UnixTimestampMs::UNIX_EPOCH;
            if owned_by_me {
                updated.consumer = None;
                updated.held_by_consumer_until = UnixTimestampMs::UNIX_EPOCH;
            }

            let mut batch = state.db.batch();
            batch.insert_row(&state.metadata_tables, key, &updated)?;
            batch.commit().map_err(Error::from)?;

            state
                .metrics
                .record_stream_lease_cancelled(&self.topic.topic, &self.consumer_group);
            Ok(StreamCancelLeaseResponseData {})
        })
        .await?
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamCancelLeaseResponseData {}

impl MsgsRequest for StreamCancelLeaseOperation {
    async fn apply(
        self,
        state: MsgsRaftState<'_>,
        ctx: &diom_operations::OpContext,
    ) -> StreamCancelLeaseResponse {
        StreamCancelLeaseResponse::new(
            self.apply_real(state.msgs, ctx.timestamp, ctx.feature_version)
                .await,
        )
    }
}
