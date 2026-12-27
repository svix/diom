// this file is @generated
use clap::{Args, Subcommand};
use diom::DiomClient;

#[allow(unused)]
use crate::prelude::*;

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, flatten_help = true)]
pub(crate) struct MsgsStreamArgs {
    #[command(subcommand)]
    pub command: MsgsStreamCommands,
}

#[allow(clippy::enum_variant_names)]
#[derive(Subcommand)]
pub(crate) enum MsgsStreamCommands {
    /// Receives messages from a topic using a consumer group.
    ///
    /// Each consumer in the group reads from all partitions. Messages are locked by leases for the
    /// specified duration to prevent duplicate delivery within the same consumer group.
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom msgs stream receive TOPIC CONSUMER_GROUP {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"namespace\": \"some_namespace\",
  \"batch_size\": 123,
  \"lease_duration_ms\": 60000,
  \"default_starting_position\": \"earliest\",
  \"batch_wait_ms\": 60000, // Maximum time (in milliseconds) to wait for messages before returning.
  \"consumer_instance\": \"consumer-instance-0\", // Optional stable identifier for this consumer instance. When set, the partitions it reads stay locked to it while it keeps polling (sticky consumption). When absent, consumers in the group compete for partitions as before.
  \"held_by_consumer_ttl_ms\": 60000 // How long a sticky consumer keeps owning its partitions after a poll. Only meaningful alongside `consumer_instance`. Defaults to the lease duration, and is never shorter than it.
}\n\nExample response:
{
  \"msgs\": [{\"offset\": 123, \"topic\": \"some_topic_name~0\", \"value\": \"...\", \"headers\": {\"key\": \"...\"}, \"timestamp\": 1234567890123, \"scheduled_at\": 1234567890123}]
}\n")]
    Receive {
        topic: String,
        consumer_group: String,
        msg_stream_receive_in: Option<crate::json::JsonOf<diom::models::MsgStreamReceiveIn>>,
    },
    /// Commits an offset for a consumer group on a specific partition.
    ///
    /// The topic must be a partition-level topic (e.g. `ns:my-topic~3`). The offset is the last
    /// successfully processed offset; future receives will start after it.
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom msgs stream commit TOPIC CONSUMER_GROUP {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"namespace\": \"some_namespace\",
  \"offset\": 123,
  \"consumer_instance\": \"consumer-instance-0\" // Consumer instance committing the offset. When set, the commit is rejected if the partition has since been reassigned to a different live instance. Required for sticky consumers.
}\n\nExample response:
{
}\n")]
    Commit {
        topic: String,
        consumer_group: String,
        msg_stream_commit_in: crate::json::JsonOf<diom::models::MsgStreamCommitIn>,
    },
    /// Repositions a consumer group's read cursor on a topic.
    ///
    /// Provide exactly one of `offset`, `position`, or `timestamp`. When using `offset`, the topic
    /// must include a partition suffix (e.g. `ns:my-topic~0`). The `position` field accepts
    /// `"earliest"` or `"latest"` and may be used with or without a partition suffix. The `timestamp`
    /// field accepts a Unix timestamp in milliseconds and seeks to the first message at or after that
    /// time.
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom msgs stream seek TOPIC CONSUMER_GROUP {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"namespace\": \"some_namespace\",
  \"offset\": 123,
  \"position\": \"earliest\",
  \"timestamp\": 1234567890123
}\n\nExample response:
{
}\n")]
    Seek {
        topic: String,
        consumer_group: String,
        msg_stream_seek_in: Option<crate::json::JsonOf<diom::models::MsgStreamSeekIn>>,
    },
    /// Cancels a current stream lease.
    ///
    /// Used when a consumer cannot process a batch and wants to release it immediately rather than
    /// wait for lease expiration.
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom msgs stream cancel-lease TOPIC CONSUMER_GROUP {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"namespace\": \"some_namespace\",
  \"consumer_instance\": \"consumer-instance-0\" // Consumer instance releasing the lease. When it matches the current sticky owner, ownership is dropped too, so another instance can take the partition immediately on clean shutdown.
}\n\nExample response:
{
}\n")]
    CancelLease {
        topic: String,
        consumer_group: String,
        msg_stream_cancel_lease_in:
            Option<crate::json::JsonOf<diom::models::MsgStreamCancelLeaseIn>>,
    },
}

impl MsgsStreamCommands {
    pub(crate) async fn exec(self, client: &DiomClient, ctx: &CliContext) -> anyhow::Result<()> {
        match self {
            Self::Receive {
                topic,
                consumer_group,
                msg_stream_receive_in,
            } => {
                let resp = client
                    .msgs()
                    .stream()
                    .receive(
                        topic,
                        consumer_group,
                        msg_stream_receive_in.unwrap_or_default().into_inner(),
                    )
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Commit {
                topic,
                consumer_group,
                msg_stream_commit_in,
            } => {
                let resp = client
                    .msgs()
                    .stream()
                    .commit(topic, consumer_group, msg_stream_commit_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Seek {
                topic,
                consumer_group,
                msg_stream_seek_in,
            } => {
                let resp = client
                    .msgs()
                    .stream()
                    .seek(
                        topic,
                        consumer_group,
                        msg_stream_seek_in.unwrap_or_default().into_inner(),
                    )
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::CancelLease {
                topic,
                consumer_group,
                msg_stream_cancel_lease_in,
            } => {
                let resp = client
                    .msgs()
                    .stream()
                    .cancel_lease(
                        topic,
                        consumer_group,
                        msg_stream_cancel_lease_in.unwrap_or_default().into_inner(),
                    )
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
        }

        Ok(())
    }
}
