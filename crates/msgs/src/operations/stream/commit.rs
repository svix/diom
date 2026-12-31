use diom_core::{PersistableValue, task::spawn_blocking_in_current_span, types::UnixTimestampMs};
use diom_error::{Error, OptionExt as _, Result};
use diom_id::NamespaceId;
use fjall_utils::{TableRow, WriteBatchExt};
use serde::{Deserialize, Serialize};

use diom_operations::STREAM_STICKINESS_FEATURE_VERSION;

use crate::{
    State,
    entities::{ConsumerGroup, ConsumerInstanceId, Offset, TopicPartition},
    storage::{StreamLeaseKey, StreamLeaseRow, TopicKey, TopicRow},
};

use super::super::{MsgsRaftState, MsgsRequest, StreamCommitResponse};

#[derive(Debug, Clone, Serialize, Deserialize, PersistableValue)]
pub struct StreamCommitOperation {
    namespace_id: NamespaceId,
    pub(crate) topic: TopicPartition,
    consumer_group: ConsumerGroup,
    offset: Offset,
    #[serde(default)]
    consumer: Option<ConsumerInstanceId>,
}

impl StreamCommitOperation {
    pub fn new(
        namespace_id: NamespaceId,
        topic: TopicPartition,
        consumer_group: ConsumerGroup,
        offset: Offset,
        consumer: Option<ConsumerInstanceId>,
    ) -> Self {
        Self {
            namespace_id,
            topic,
            consumer_group,
            offset,
            consumer,
        }
    }

    #[tracing::instrument(skip_all, level = "debug")]
    async fn apply_real(
        self,
        state: &State,
        now: UnixTimestampMs,
        feature_version: diom_operations::FeatureVersion,
    ) -> Result<StreamCommitResponseData> {
        let state = state.clone();

        spawn_blocking_in_current_span(move || {
            let mut batch = state.db.batch();
            let topic = self.topic;

            let topic_row = TopicRow::fetch(
                &state.metadata_tables,
                TopicKey::build_key(&self.namespace_id, &topic.topic),
            )?
            .ok_or_not_found("partition")?;

            let mut lease = StreamLeaseRow::fetch(
                &state.metadata_tables,
                StreamLeaseKey::build_key(&topic_row.id, &topic.partition, &self.consumer_group),
            )?
            .ok_or_else(|| Error::bad_request("behavior-error", "message has no active lease"))?;

            // Commit fencing. Once the cluster supports stickiness, a commit from an instance that
            // no longer owns the partition is rejected, so a de-owned instance cannot advance the
            // cursor or release the new owner's lease after a handoff.
            if feature_version >= STREAM_STICKINESS_FEATURE_VERSION
                && let Some(owner) = lease.owner(now)
                && self.consumer.as_ref() != Some(owner)
            {
                return Err(Error::bad_request(
                    "lease-reassigned",
                    "partition has been reassigned to another consumer instance",
                ));
            }

            // Only the in-flight batch deadline is cleared on a full commit. Sticky ownership
            // (consumer and held_by_consumer_until) is preserved so the instance keeps the
            // partition between batches.
            lease.offset = self.offset + 1;
            if self.offset >= lease.end_offset {
                lease.expiry = UnixTimestampMs::UNIX_EPOCH;
            }

            batch.insert_row(
                &state.metadata_tables,
                StreamLeaseKey::build_key(&topic_row.id, &topic.partition, &self.consumer_group),
                &lease,
            )?;

            batch.commit().map_err(Error::from)?;

            state
                .metrics
                .record_stream_committed(&topic.topic, &self.consumer_group);
            Ok(StreamCommitResponseData {})
        })
        .await?
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamCommitResponseData {}

impl MsgsRequest for StreamCommitOperation {
    async fn apply(
        self,
        state: MsgsRaftState<'_>,
        ctx: &diom_operations::OpContext,
    ) -> StreamCommitResponse {
        StreamCommitResponse::new(
            self.apply_real(state.msgs, ctx.timestamp, ctx.feature_version)
                .await,
        )
    }
}
