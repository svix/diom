use std::collections::{HashMap, hash_map::Entry};

use diom_core::{
    PersistableValue,
    task::spawn_blocking_in_current_span,
    types::{DurationMs, UnixTimestampMs},
};
use diom_error::{Error, OptionExt, Result};
use diom_id::{NamespaceId, TopicId, UuidV7RandomBytes};
use fjall_utils::{TableRow, WriteBatchExt};
use serde::{Deserialize, Serialize};

use crate::{
    State,
    entities::{ConsumerGroup, MsgId, Offset, Partition, TopicName},
    storage::{
        HighWaterMarkKey, HighWaterMarkRow, MsgKey, MsgRow, QueueConfigKey, QueueConfigRow,
        QueueLeaseKey, QueueLeaseRow, StreamLeaseKey, StreamLeaseRow, TopicKey, TopicRow,
    },
};

use super::super::{MsgsRaftState, MsgsRequest, QueueNackResponse};

#[derive(Debug, Clone, Serialize, Deserialize, PersistableValue)]
pub struct QueueNackOperation {
    namespace_id: NamespaceId,
    pub(crate) topic: TopicName,
    consumer_group: ConsumerGroup,
    msg_ids: Vec<MsgId>,
    dlq_topic_id_random_bytes: UuidV7RandomBytes,
    retention_period: Option<DurationMs>,
}

impl QueueNackOperation {
    pub fn new(
        namespace_id: NamespaceId,
        topic: TopicName,
        consumer_group: ConsumerGroup,
        msg_ids: Vec<MsgId>,
        retention_period: Option<DurationMs>,
    ) -> Self {
        Self {
            namespace_id,
            topic,
            consumer_group,
            msg_ids,
            dlq_topic_id_random_bytes: UuidV7RandomBytes::new_random(),
            retention_period,
        }
    }

    #[tracing::instrument(skip_all, level = "debug")]
    async fn apply_real(
        self,
        state: &State,
        now: UnixTimestampMs,
    ) -> Result<QueueNackResponseData> {
        let state = state.clone();

        spawn_blocking_in_current_span(move || {
            let expiry_cutoff = self
                .retention_period
                .map(|rp| now.saturating_sub(rp))
                .unwrap_or(UnixTimestampMs::UNIX_EPOCH);

            let nack_count = self.msg_ids.len() as u64;
            let topic_row = TopicRow::fetch(
                &state.metadata_tables,
                TopicKey::build_key(&self.namespace_id, &self.topic),
            )?
            .ok_or_not_found("topic")?;

            let config = QueueConfigRow::fetch(
                &state.metadata_tables,
                QueueConfigKey::build_key(&topic_row.id, &self.consumer_group),
            )?;

            let retry_schedule = config
                .as_ref()
                .map(|c| c.retry_schedule.as_slice())
                .unwrap_or_default();

            let mut batch = state.db.batch();
            let mut retried_count: u64 = 0;
            let mut dlq_count: u64 = 0;
            let mut dlq_hwm = None;
            let mut cursor_cache: HashMap<Partition, Offset> = HashMap::new();

            for msg_id in &self.msg_ids {
                let cursor_offset = match cursor_cache.entry(msg_id.partition) {
                    Entry::Occupied(e) => *e.get(),
                    Entry::Vacant(e) => *e.insert(queue_cursor_offset(
                        &state,
                        topic_row.id,
                        msg_id.partition,
                        &self.consumer_group,
                    )?),
                };

                let existing = QueueLeaseRow::fetch(
                    &state.metadata_tables,
                    QueueLeaseKey::build_key(
                        &topic_row.id,
                        &msg_id.partition,
                        &msg_id.offset,
                        &self.consumer_group,
                    ),
                )?;

                // A nack must not resurrect a message that was already acked or dead lettered, nor
                // one whose ack was already compacted into the cursor (its lease row is gone and
                // its offset sits below the cursor). Skipping rather than failing keeps one stale
                // id from failing the whole batch.
                let already_resolved = msg_id.offset < cursor_offset
                    || existing
                        .as_ref()
                        .is_some_and(|r| r.is_acked() || r.is_dlq());
                if already_resolved {
                    tracing::debug!(
                        topic_id = ?topic_row.id,
                        partition = ?msg_id.partition,
                        offset = %msg_id.offset,
                        consumer_group = %self.consumer_group,
                        cursor_offset = %cursor_offset,
                        acked = existing.as_ref().is_some_and(|r| r.is_acked()),
                        dlq = existing.as_ref().is_some_and(|r| r.is_dlq()),
                        "skipping nack for already resolved message"
                    );
                    continue;
                }

                let attempt_count = existing.map(|r| r.attempt_count).unwrap_or(0);

                if let Some(&delay_ms) = retry_schedule.get(attempt_count as usize) {
                    // Schedule for retry: set expiry to now + delay, message becomes available after
                    let expiry = now + DurationMs::from_millis(delay_ms);
                    batch.insert_row(
                        &state.metadata_tables,
                        QueueLeaseKey::build_key(
                            &topic_row.id,
                            &msg_id.partition,
                            &msg_id.offset,
                            &self.consumer_group,
                        ),
                        &QueueLeaseRow {
                            expiry,
                            dlq: false,
                            attempt_count: attempt_count + 1,
                        },
                    )?;
                    retried_count += 1;
                } else if let Some(dlq_topic) = config.as_ref().and_then(|c| c.dlq_topic.as_ref()) {
                    // Retries exhausted, forward to DLQ topic
                    dlq_hwm = Some(forward_to_dlq(
                        &state,
                        &mut batch,
                        self.namespace_id,
                        topic_row.id,
                        msg_id,
                        dlq_topic,
                        &self.consumer_group,
                        now,
                        self.dlq_topic_id_random_bytes,
                        expiry_cutoff,
                    )?);
                    dlq_count += 1;
                } else {
                    // No config or no DLQ topic — immediate DLQ
                    batch.insert_row(
                        &state.metadata_tables,
                        QueueLeaseKey::build_key(
                            &topic_row.id,
                            &msg_id.partition,
                            &msg_id.offset,
                            &self.consumer_group,
                        ),
                        &QueueLeaseRow::dlq_marker(attempt_count),
                    )?;
                    dlq_count += 1;
                }
            }

            batch.commit().map_err(Error::from)?;

            // Have to do this AFTER the commit(), in case commit() fails, we
            // don't want invalid cache entries.
            if let Some((topic_id, partition, next_offset)) = dlq_hwm {
                state.set_hwm(topic_id, partition, next_offset);
            }

            state.metrics.record_queue_nacked(
                &self.topic,
                &self.consumer_group,
                nack_count,
                retried_count,
                dlq_count,
            );
            Ok(QueueNackResponseData {})
        })
        .await?
    }
}

/// Reads the consumer group's compacted cursor offset for a partition.
///
/// Returns 0 when no cursor row exists yet. Any message offset below this cursor was already
/// acked (and its lease row compacted away) or dead lettered.
fn queue_cursor_offset(
    state: &State,
    topic_id: TopicId,
    partition: Partition,
    consumer_group: &ConsumerGroup,
) -> Result<Offset> {
    Ok(StreamLeaseRow::fetch(
        &state.metadata_tables,
        StreamLeaseKey::build_key(&topic_id, &partition, consumer_group),
    )?
    .map(|c| c.offset)
    .unwrap_or(0))
}

/// Copies a message to the DLQ topic and acks the original.
///
/// Returns the next offset after the DLQ write, for the caller to apply to
/// the HWM cache after the batch is committed.
#[allow(clippy::too_many_arguments)]
fn forward_to_dlq(
    state: &State,
    batch: &mut fjall::OwnedWriteBatch,
    namespace_id: NamespaceId,
    source_topic_id: TopicId,
    msg_id: &MsgId,
    dlq_topic: &TopicName,
    consumer_group: &ConsumerGroup,
    now: UnixTimestampMs,
    dlq_topic_id_random_bytes: UuidV7RandomBytes,
    expiry_cutoff: UnixTimestampMs,
) -> Result<(TopicId, Partition, Offset)> {
    let original = MsgRow::fetch_by_offset(
        &state.msg_table,
        source_topic_id,
        msg_id.partition,
        msg_id.offset,
        expiry_cutoff,
    )?
    .ok_or_else(|| Error::internal("nacked message not found"))?;

    let dlq_topic_row = TopicRow::fetch_or_create(
        &state.metadata_tables,
        batch,
        namespace_id,
        dlq_topic,
        now,
        dlq_topic_id_random_bytes,
    )?;

    // Route deterministically: use source partition clamped to DLQ partition count
    let dlq_partition = msg_id.partition % dlq_topic_row.partitions;
    let dlq_offset = state.next_offset(dlq_topic_row.id, dlq_partition)?;

    batch.insert_row(
        &state.msg_table,
        MsgKey {
            topic_id: dlq_topic_row.id,
            partition: dlq_partition,
            timestamp: now,
            offset: dlq_offset,
        },
        &MsgRow {
            value: original.value,
            headers: original.headers,
            timestamp: original.timestamp,
            scheduled_at: None,
        },
    )?;

    batch.insert_row(
        &state.msg_table,
        HighWaterMarkKey {
            topic_id: dlq_topic_row.id,
            partition: dlq_partition,
        },
        &HighWaterMarkRow {
            next_offset: dlq_offset + 1,
        },
    )?;

    // Ack to prevent re-delivery
    QueueLeaseRow::write_ack(
        batch,
        &state.metadata_tables,
        source_topic_id,
        msg_id,
        consumer_group,
    )?;

    Ok((dlq_topic_row.id, dlq_partition, dlq_offset + 1))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueNackResponseData {}

impl MsgsRequest for QueueNackOperation {
    async fn apply(
        self,
        state: MsgsRaftState<'_>,
        ctx: &diom_operations::OpContext,
    ) -> QueueNackResponse {
        QueueNackResponse::new(self.apply_real(state.msgs, ctx.timestamp).await)
    }
}
