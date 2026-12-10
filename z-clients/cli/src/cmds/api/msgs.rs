// this file is @generated
use clap::{Args, Subcommand};
use diom::DiomClient;

#[allow(unused)]
use crate::prelude::*;

use super::{
    MsgsNamespaceArgs, MsgsQueueArgs, MsgsSinkArgs, MsgsStreamArgs, MsgsSvixPollerArgs,
    MsgsTopicArgs,
};
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, flatten_help = true)]
pub(crate) struct MsgsArgs {
    #[command(subcommand)]
    pub command: MsgsCommands,
}

#[allow(clippy::enum_variant_names)]
#[derive(Subcommand)]
pub(crate) enum MsgsCommands {
    Namespace(MsgsNamespaceArgs),
    Queue(MsgsQueueArgs),
    Sink(MsgsSinkArgs),
    Stream(MsgsStreamArgs),
    SvixPoller(MsgsSvixPollerArgs),
    Topic(MsgsTopicArgs),
    /// Publishes messages to a topic within a namespace.
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom msgs publish TOPIC {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"namespace\": \"some_namespace\",
  \"msgs\": [{\"value\": \"...\", \"headers\": {\"key\": \"...\"}, \"key\": \"...\", \"delay_ms\": 60000}],
  \"idempotency_key\": \"my_idempotency_key\"
}\n\nExample response:
{
  \"topics\": [{\"topic\": \"some_topic_name~0\", \"start_offset\": 123, \"offset\": 123}]
}\n")]
    Publish {
        topic: String,
        msg_publish_in: crate::json::JsonOf<diom::models::MsgPublishIn>,
    },
}

impl MsgsCommands {
    pub(crate) async fn exec(self, client: &DiomClient, ctx: &CliContext) -> anyhow::Result<()> {
        match self {
            Self::Namespace(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::Queue(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::Sink(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::Stream(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::SvixPoller(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::Topic(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::Publish {
                topic,
                msg_publish_in,
            } => {
                let resp = client
                    .msgs()
                    .publish(topic, msg_publish_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
        }

        Ok(())
    }
}
