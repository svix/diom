// this file is @generated
use crate::{Configuration, error::Result, models::*};

pub struct MsgsStream<'a> {
    cfg: &'a Configuration,
}

impl<'a> MsgsStream<'a> {
    pub(super) fn new(cfg: &'a Configuration) -> Self {
        Self { cfg }
    }

    /// Receives messages from a topic using a consumer group.
    ///
    /// Each consumer in the group reads from all partitions. Messages are locked by leases for the
    /// specified duration to prevent duplicate delivery within the same consumer group.
    pub async fn receive(
        &self,
        topic: String,
        consumer_group: String,
        msg_stream_receive_in: MsgStreamReceiveIn,
    ) -> Result<MsgStreamReceiveOut> {
        let msg_stream_receive_in = MsgStreamReceiveIn_ {
            namespace: msg_stream_receive_in.namespace,
            topic,
            consumer_group,
            batch_size: msg_stream_receive_in.batch_size,
            lease_duration: msg_stream_receive_in.lease_duration,
            default_starting_position: msg_stream_receive_in.default_starting_position,
            batch_wait: msg_stream_receive_in.batch_wait,
            consumer_instance: msg_stream_receive_in.consumer_instance,
            held_by_consumer_ttl: msg_stream_receive_in.held_by_consumer_ttl,
        };

        crate::request::Request::new(http::Method::POST, "/api/v1.msgs.stream.receive")
            .with_body(msg_stream_receive_in)
            .execute(self.cfg)
            .await
    }

    /// Commits an offset for a consumer group on a specific partition.
    ///
    /// The topic must be a partition-level topic (e.g. `ns:my-topic~3`). The offset is the last
    /// successfully processed offset; future receives will start after it.
    pub async fn commit(
        &self,
        topic: String,
        consumer_group: String,
        msg_stream_commit_in: MsgStreamCommitIn,
    ) -> Result<MsgStreamCommitOut> {
        let msg_stream_commit_in = MsgStreamCommitIn_ {
            namespace: msg_stream_commit_in.namespace,
            topic,
            consumer_group,
            offset: msg_stream_commit_in.offset,
            consumer_instance: msg_stream_commit_in.consumer_instance,
        };

        crate::request::Request::new(http::Method::POST, "/api/v1.msgs.stream.commit")
            .with_body(msg_stream_commit_in)
            .execute(self.cfg)
            .await
    }

    /// Repositions a consumer group's read cursor on a topic.
    ///
    /// Provide exactly one of `offset`, `position`, or `timestamp`. When using `offset`, the topic
    /// must include a partition suffix (e.g. `ns:my-topic~0`). The `position` field accepts
    /// `"earliest"` or `"latest"` and may be used with or without a partition suffix. The `timestamp`
    /// field accepts a Unix timestamp in milliseconds and seeks to the first message at or after that
    /// time.
    pub async fn seek(
        &self,
        topic: String,
        consumer_group: String,
        msg_stream_seek_in: MsgStreamSeekIn,
    ) -> Result<MsgStreamSeekOut> {
        let msg_stream_seek_in = MsgStreamSeekIn_ {
            namespace: msg_stream_seek_in.namespace,
            topic,
            consumer_group,
            offset: msg_stream_seek_in.offset,
            position: msg_stream_seek_in.position,
            timestamp: msg_stream_seek_in.timestamp,
        };

        crate::request::Request::new(http::Method::POST, "/api/v1.msgs.stream.seek")
            .with_body(msg_stream_seek_in)
            .execute(self.cfg)
            .await
    }

    /// Cancels a current stream lease.
    ///
    /// Used when a consumer cannot process a batch and wants to release it immediately rather than
    /// wait for lease expiration.
    pub async fn cancel_lease(
        &self,
        topic: String,
        consumer_group: String,
        msg_stream_cancel_lease_in: MsgStreamCancelLeaseIn,
    ) -> Result<MsgStreamCancelLeaseOut> {
        let msg_stream_cancel_lease_in = MsgStreamCancelLeaseIn_ {
            namespace: msg_stream_cancel_lease_in.namespace,
            topic,
            consumer_group,
            consumer_instance: msg_stream_cancel_lease_in.consumer_instance,
        };

        crate::request::Request::new(http::Method::POST, "/api/v1.msgs.stream.cancel-lease")
            .with_body(msg_stream_cancel_lease_in)
            .execute(self.cfg)
            .await
    }
}
