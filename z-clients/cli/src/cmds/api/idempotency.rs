// this file is @generated
use clap::{Args, Subcommand};
use diom::DiomClient;

#[allow(unused)]
use crate::prelude::*;

use super::IdempotencyNamespaceArgs;
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, flatten_help = true)]
pub(crate) struct IdempotencyArgs {
    #[command(subcommand)]
    pub command: IdempotencyCommands,
}

#[allow(clippy::enum_variant_names)]
#[derive(Subcommand)]
pub(crate) enum IdempotencyCommands {
    Namespace(IdempotencyNamespaceArgs),
    /// Start an idempotent request
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom idempotency start KEY {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"namespace\": \"some_namespace\",
  \"lock_period_ms\": 60000 // How long to hold the lock on start before releasing it.
}\n\nExample response:
{
}\n")]
    Start {
        key: String,
        idempotency_start_in: crate::json::JsonOf<diom::models::IdempotencyStartIn>,
    },
    /// Complete an idempotent request with a response
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom idempotency complete KEY {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"namespace\": \"some_namespace\",
  \"response\": \"...\", // The response to cache
  \"context\": {\"key\": \"...\"}, // Optional metadata to store alongside the response
  \"ttl_ms\": 60000 // How long to keep the idempotency response for.
}\n\nExample response:
{
}\n")]
    Complete {
        key: String,
        idempotency_complete_in: crate::json::JsonOf<diom::models::IdempotencyCompleteIn>,
    },
    /// Abandon an idempotent request (remove lock without saving response)
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom idempotency abort KEY {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"namespace\": \"some_namespace\"
}\n\nExample response:
{
}\n")]
    Abort {
        key: String,
        idempotency_abort_in: Option<crate::json::JsonOf<diom::models::IdempotencyAbortIn>>,
    },
}

impl IdempotencyCommands {
    pub(crate) async fn exec(self, client: &DiomClient, ctx: &CliContext) -> anyhow::Result<()> {
        match self {
            Self::Namespace(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::Start {
                key,
                idempotency_start_in,
            } => {
                let resp = client
                    .idempotency()
                    .start(key, idempotency_start_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Complete {
                key,
                idempotency_complete_in,
            } => {
                let resp = client
                    .idempotency()
                    .complete(key, idempotency_complete_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Abort {
                key,
                idempotency_abort_in,
            } => {
                let resp = client
                    .idempotency()
                    .abort(key, idempotency_abort_in.unwrap_or_default().into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
        }

        Ok(())
    }
}
