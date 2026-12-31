use std::{collections::BTreeMap, num::NonZeroU16};

use diom_core::{
    PersistableValue,
    task::spawn_blocking_in_current_span,
    types::{ByteString, DurationMs, UnixTimestampMs},
};
use diom_error::{Error, Result};
use diom_id::{NamespaceId, UuidV7RandomBytes};
use diom_operations::STREAM_STICKINESS_FEATURE_VERSION;
use fjall_utils::{TableRow, WriteBatchExt};
use serde::{Deserialize, Serialize};
use tracing::Span;

use crate::{
    State,
    entities::{
        ConsumerGroup, ConsumerInstanceId, Offset, Partition, SeekPosition, TopicIn, TopicName,
        TopicPartition,
    },
    storage::{MsgRow, StreamLeaseKey, StreamLeaseRow, TopicRow},
};

use super::super::{MsgsRaftState, MsgsRequest, StreamReceiveResponse};

#[derive(Debug, Clone, Serialize, Deserialize, PersistableValue)]
pub struct StreamReceiveOperation {
    namespace_id: NamespaceId,
    pub(crate) topic: TopicName,
    partition: Option<Partition>,
    consumer_group: ConsumerGroup,
    batch_size: NonZeroU16,
    #[serde(rename = "lease_duration_ms")]
    lease_duration: DurationMs,
    default_starting_position: SeekPosition,
    topic_id_random_bytes: UuidV7RandomBytes,
    retention_period: Option<DurationMs>,
    /// An optional consumer. If specified, partitions will be locked to that consumer for as long as the
    /// `held_by_consumer_ttl_ms` specifies.
    #[serde(default)]
    consumer: Option<ConsumerInstanceId>,
    /// How long a sticky consumer keeps owning a partition after a poll. Clamped to at least
    /// `lease_duration` so ownership cannot lapse while an in-flight batch is still uncommitted.
    #[serde(rename = "held_by_consumer_ttl_ms")]
    held_by_consumer_ttl: DurationMs,
}

/// One partition's lease, gathered in the sticky receive's first pass so ownership can be decided
/// across all partitions at once.
struct PartitionView {
    partition: Partition,
    lease: StreamLeaseRow,
}

impl StreamReceiveOperation {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        namespace_id: NamespaceId,
        topic: TopicIn,
        consumer_group: ConsumerGroup,
        batch_size: NonZeroU16,
        lease_duration: DurationMs,
        default_starting_position: SeekPosition,
        retention_period: Option<DurationMs>,
        consumer: Option<ConsumerInstanceId>,
        held_by_consumer_ttl: Option<DurationMs>,
    ) -> Result<Self> {
        let (topic, partition) = match topic {
            TopicIn::TopicPartition(tp) => (tp.topic, Some(tp.partition)),
            TopicIn::TopicName(tn) => (tn, None),
        };
        // Ownership must outlive an in-flight batch, so the hold is never shorter than the lease
        // duration. When absent it defaults to the lease duration.
        let held_by_consumer_ttl = held_by_consumer_ttl
            .unwrap_or(lease_duration)
            .max(lease_duration);
        Ok(Self {
            namespace_id,
            topic,
            partition,
            consumer_group,
            batch_size,
            lease_duration,
            default_starting_position,
            topic_id_random_bytes: UuidV7RandomBytes::new_random(),
            retention_period,
            consumer,
            held_by_consumer_ttl,
        })
    }

    /// Fetches the lease for a partition, or builds a fresh one positioned at the group's default
    /// starting offset. The bool is true when the lease did not yet exist.
    fn fetch_or_init_lease(
        &self,
        state: &State,
        topic_row: &TopicRow,
        partition: Partition,
    ) -> Result<(StreamLeaseRow, bool)> {
        let key = StreamLeaseKey::build_key(&topic_row.id, &partition, &self.consumer_group);
        match StreamLeaseRow::fetch(&state.metadata_tables, key)? {
            Some(lease) => Ok((lease, false)),
            None => {
                let mut lease = StreamLeaseRow::new()?;
                lease.offset = match self.default_starting_position {
                    SeekPosition::Earliest => 0,
                    SeekPosition::Latest => state.next_offset(topic_row.id, partition)?,
                };
                Ok((lease, true))
            }
        }
    }

    /// Reads up to `remaining` messages for one partition starting at the lease offset, appends
    /// them to `all_msgs`, advances the in-flight `expiry`/`end_offset`, shrinks `remaining`, and
    /// writes the lease. On an empty read the lease is written only when `persist_when_empty` is
    /// set.
    #[allow(clippy::too_many_arguments)]
    fn serve_partition(
        &self,
        state: &State,
        batch: &mut fjall::OwnedWriteBatch,
        topic_row: &TopicRow,
        partition: Partition,
        lease: &mut StreamLeaseRow,
        remaining: &mut u16,
        all_msgs: &mut Vec<StreamReceiveMsg>,
        expiry: UnixTimestampMs,
        expiry_cutoff: UnixTimestampMs,
        persist_when_empty: bool,
    ) -> Result<()> {
        let key = StreamLeaseKey::build_key(&topic_row.id, &partition, &self.consumer_group);

        let msgs = MsgRow::fetch_range(
            &state.msg_table,
            topic_row.id,
            partition,
            lease.offset,
            *remaining,
            expiry_cutoff,
        )?;

        if msgs.is_empty() {
            if persist_when_empty {
                batch.insert_row(&state.metadata_tables, key, lease)?;
            }
            return Ok(());
        }

        lease.expiry = expiry;
        lease.end_offset = msgs.last().expect("non-empty").0;
        *remaining -= msgs.len() as u16;

        let topic = TopicPartition::new(self.topic.clone(), partition);
        all_msgs.extend(msgs.into_iter().map(|(offset, msg)| StreamReceiveMsg {
            value: msg.value,
            timestamp: msg.timestamp,
            headers: msg.headers,
            offset,
            topic: topic.clone(),
            scheduled_at: msg.scheduled_at,
        }));

        batch.insert_row(&state.metadata_tables, key, lease)?;
        Ok(())
    }

    /// Reads from each partition whose previous batch has expired, leasing it for this batch. Any
    /// consumer in the group may take any free partition. Returns whether nothing was available to
    /// read, along with the messages read.
    #[allow(clippy::too_many_arguments)]
    fn read_available_partitions(
        &self,
        state: &State,
        batch: &mut fjall::OwnedWriteBatch,
        topic_row: &TopicRow,
        partitions: Vec<Partition>,
        now: UnixTimestampMs,
        expiry: UnixTimestampMs,
        expiry_cutoff: UnixTimestampMs,
    ) -> Result<(bool, Vec<StreamReceiveMsg>)> {
        let mut remaining = self.batch_size.get();
        let mut all_msgs = Vec::with_capacity(remaining as usize);
        let mut no_lease_available = true;

        for partition in partitions {
            let (mut lease, is_new) = self.fetch_or_init_lease(state, topic_row, partition)?;

            // A live sticky owner keeps the partition locked. A non-sticky consumer in the same
            // group skips it instead of stealing a read it could never commit (commit fencing
            // would reject it anyway). Once the owner lapses, owner(now) is None and it is free
            // again.
            if lease.owner(now).is_some() {
                continue;
            }
            if lease.expiry > now {
                continue;
            }
            no_lease_available = false;

            self.serve_partition(
                state,
                batch,
                topic_row,
                partition,
                &mut lease,
                &mut remaining,
                &mut all_msgs,
                expiry,
                expiry_cutoff,
                is_new,
            )?;

            if remaining == 0 {
                break;
            }
        }

        Ok((no_lease_available, all_msgs))
    }

    /// Reads the lease of every partition up front, so sticky ownership can be decided across all
    /// partitions at once.
    fn gather_partition_views(
        &self,
        state: &State,
        topic_row: &TopicRow,
        partitions: Vec<Partition>,
    ) -> Result<Vec<PartitionView>> {
        partitions
            .into_iter()
            .map(|partition| {
                let (lease, _is_new) = self.fetch_or_init_lease(state, topic_row, partition)?;
                Ok(PartitionView { partition, lease })
            })
            .collect()
    }

    /// Counts how many partitions each instance owns right now, skipping ownership that has lapsed.
    fn count_live_owners(
        views: &[PartitionView],
        now: UnixTimestampMs,
    ) -> BTreeMap<ConsumerInstanceId, u32> {
        let mut counts = BTreeMap::new();
        for view in views {
            if let Some(owner) = view.lease.owner(now) {
                *counts.entry(owner.clone()).or_default() += 1;
            }
        }
        counts
    }

    /// Grants a partition to this instance and reads a batch from it. Ownership is renewed even
    /// when no messages are waiting, so it survives idle polls.
    #[allow(clippy::too_many_arguments)]
    fn take_partition(
        &self,
        state: &State,
        batch: &mut fjall::OwnedWriteBatch,
        topic_row: &TopicRow,
        view: &mut PartitionView,
        me: &ConsumerInstanceId,
        held_until: UnixTimestampMs,
        remaining: &mut u16,
        all_msgs: &mut Vec<StreamReceiveMsg>,
        expiry: UnixTimestampMs,
        expiry_cutoff: UnixTimestampMs,
    ) -> Result<()> {
        view.lease.consumer = Some(me.clone());
        view.lease.held_by_consumer_until = held_until;
        self.serve_partition(
            state,
            batch,
            topic_row,
            view.partition,
            &mut view.lease,
            remaining,
            all_msgs,
            expiry,
            expiry_cutoff,
            true,
        )
    }

    /// Picks one idle partition to take over from an overloaded owner, to balance load across
    /// instances. Chooses the owner holding the most partitions, as long as it holds at least two
    /// more than this instance, breaking ties by instance id.
    ///
    /// The partition with the largest backlog of unread messages is chosen.
    ///
    /// Returns `None` when stealing a partition would not make sense.
    fn partition_to_take_over<'v>(
        state: &State,
        topic_row: &TopicRow,
        views: &'v mut [PartitionView],
        owner_counts: &BTreeMap<ConsumerInstanceId, u32>,
        me: &ConsumerInstanceId,
        my_count: u32,
        now: UnixTimestampMs,
    ) -> Result<Option<&'v mut PartitionView>> {
        // owner_counts iterates in instance-id order, so the first owner reaching the max count
        // wins the tie. Clone it to release the borrow on owner_counts before touching views.
        let Some(target) = owner_counts
            .iter()
            .filter(|(owner, count)| *owner != me && count.saturating_sub(my_count) >= 2)
            .max_by_key(|(_, count)| **count)
            .map(|(owner, _)| owner.clone())
        else {
            return Ok(None);
        };

        let mut best: Option<(usize, u64)> = None;
        for (index, view) in views.iter().enumerate() {
            if view.lease.owner(now) != Some(&target) || view.lease.expiry > now {
                continue;
            }
            let backlog = state
                .next_offset(topic_row.id, view.partition)?
                .saturating_sub(view.lease.offset);
            let better = match best {
                Some((best_index, best_backlog)) => {
                    backlog > best_backlog
                        || (backlog == best_backlog && view.partition < views[best_index].partition)
                }
                None => true,
            };
            if better {
                best = Some((index, backlog));
            }
        }

        Ok(best.map(|(index, _)| &mut views[index]))
    }

    /// Reads as a sticky consumer. A partition stays locked to one instance while that instance
    /// keeps polling. Each poll serves the partitions this instance already owns, claims free
    /// partitions up to its fair share, and takes over at most one idle partition from an
    /// overloaded owner so ownership stays balanced. Returns whether nothing was available to this
    /// instance, along with the messages read.
    #[allow(clippy::too_many_arguments)]
    fn read_sticky_partitions(
        &self,
        state: &State,
        batch: &mut fjall::OwnedWriteBatch,
        topic_row: &TopicRow,
        partitions: Vec<Partition>,
        now: UnixTimestampMs,
        expiry: UnixTimestampMs,
        expiry_cutoff: UnixTimestampMs,
        me: &ConsumerInstanceId,
    ) -> Result<(bool, Vec<StreamReceiveMsg>)> {
        let held_until = now + self.held_by_consumer_ttl;
        let mut remaining = self.batch_size.get();
        let mut all_msgs = Vec::with_capacity(remaining as usize);
        let mut no_lease_available = true;

        let mut views = self.gather_partition_views(state, topic_row, partitions)?;
        let owner_counts = Self::count_live_owners(&views, now);
        let mut my_count = owner_counts.get(me).copied().unwrap_or(0);

        // Fair share = what the partitions per # of consumers would be, in an ideal world.
        let member_count = owner_counts.len() + usize::from(!owner_counts.contains_key(me));
        let fair_share = views.len().div_ceil(member_count.max(1)) as u32;

        // Serve partitions I may read, claiming free ones up to my fair share.
        for view in &mut views {
            let owner = view.lease.owner(now);
            let owned_by_me = owner == Some(me);

            // A live owner other than me keeps the partition locked.
            if owner.is_some() && !owned_by_me {
                continue;
            }
            // An uncommitted in-flight batch is left alone until it commits or lapses.
            if view.lease.expiry > now {
                // My own in-flight batch still makes me an owner, not a standby.
                no_lease_available &= !owned_by_me;
                continue;
            }
            // The partition is idle and either already mine or free. Claim a free partition only
            // while I am under my fair share and still need to fill this batch, so I never lock a
            // partition I would not read from. Partitions I already own skip this gate and are
            // renewed below even on an empty read, so a held lock never lapses while I keep
            // polling.
            if !owned_by_me {
                if my_count >= fair_share || remaining == 0 {
                    continue;
                }
                my_count += 1;
            }

            no_lease_available = false;
            self.take_partition(
                state,
                batch,
                topic_row,
                view,
                me,
                held_until,
                &mut remaining,
                &mut all_msgs,
                expiry,
                expiry_cutoff,
            )?;
        }

        // If still under my fair share, take over one idle partition from an overloaded owner. A
        // pinned receive chose its partition explicitly, so it never rebalances.
        if self.partition.is_none()
            && my_count < fair_share
            && let Some(view) = Self::partition_to_take_over(
                state,
                topic_row,
                &mut views,
                &owner_counts,
                me,
                my_count,
                now,
            )?
        {
            no_lease_available = false;
            self.take_partition(
                state,
                batch,
                topic_row,
                view,
                me,
                held_until,
                &mut remaining,
                &mut all_msgs,
                expiry,
                expiry_cutoff,
            )?;
        }

        Ok((no_lease_available, all_msgs))
    }

    #[tracing::instrument(skip_all, level = "debug", fields(batch_size = self.batch_size))]
    async fn apply_real(
        self,
        state: &State,
        now: UnixTimestampMs,
        feature_version: diom_operations::FeatureVersion,
    ) -> Result<StreamReceiveResponseData> {
        let state = state.clone();

        spawn_blocking_in_current_span(move || {
            let expiry = now + self.lease_duration;
            let expiry_cutoff = self
                .retention_period
                .map(|rp| now.saturating_sub(rp))
                .unwrap_or(UnixTimestampMs::UNIX_EPOCH);

            let mut batch = state.db.batch();

            let topic_row = TopicRow::fetch_or_create(
                &state.metadata_tables,
                &mut batch,
                self.namespace_id,
                &self.topic,
                now,
                self.topic_id_random_bytes,
            )?;

            Span::current().record("partition_count", topic_row.partitions);

            let partitions = match self.partition {
                Some(p) => vec![p],
                None => topic_row.partitions_shuffled(now.as_millisecond())?,
            };

            // Stickiness is only active once the whole cluster supports it. Until then, and for
            // callers that send no consumer instance, fall back to the competing-consumer path.
            let sticky = feature_version >= STREAM_STICKINESS_FEATURE_VERSION;
            let (no_lease_available, all_msgs) = match self.consumer.as_ref() {
                Some(me) if sticky => self.read_sticky_partitions(
                    &state,
                    &mut batch,
                    &topic_row,
                    partitions,
                    now,
                    expiry,
                    expiry_cutoff,
                    me,
                )?,
                _ => self.read_available_partitions(
                    &state,
                    &mut batch,
                    &topic_row,
                    partitions,
                    now,
                    expiry,
                    expiry_cutoff,
                )?,
            };

            if no_lease_available {
                state
                    .metrics
                    .record_stream_no_lease(&self.topic, &self.consumer_group);
                return Err(Error::bad_request(
                    "no-available-leases",
                    "no available leases",
                ));
            }

            batch.commit().map_err(Error::from)?;

            Span::current().record("msgs_returned", all_msgs.len());
            state.metrics.record_stream_received(
                &self.topic,
                &self.consumer_group,
                all_msgs.len() as u64,
            );
            Ok(StreamReceiveResponseData { msgs: all_msgs })
        })
        .await?
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamReceiveMsg {
    pub offset: Offset,
    pub topic: TopicPartition,
    pub value: ByteString,
    pub headers: BTreeMap<String, String>,
    pub timestamp: UnixTimestampMs,
    pub scheduled_at: Option<UnixTimestampMs>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamReceiveResponseData {
    pub msgs: Vec<StreamReceiveMsg>,
}

impl MsgsRequest for StreamReceiveOperation {
    async fn apply(
        self,
        state: MsgsRaftState<'_>,
        ctx: &diom_operations::OpContext,
    ) -> StreamReceiveResponse {
        StreamReceiveResponse::new(
            self.apply_real(state.msgs, ctx.timestamp, ctx.feature_version)
                .await,
        )
    }
}
