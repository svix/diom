// this file is @generated
use clap::{Args, Subcommand};
use diom::DiomClient;

#[allow(unused)]
use crate::prelude::*;

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, flatten_help = true)]
pub(crate) struct KvNamespaceArgs {
    #[command(subcommand)]
    pub command: KvNamespaceCommands,
}

#[allow(clippy::enum_variant_names)]
#[derive(Subcommand)]
pub(crate) enum KvNamespaceCommands {
    /// Configure KV namespace
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom kv namespace configure {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"name\": \"some_namespace\"
}\n\nExample response:
{
  \"name\": \"some_namespace\",
  \"created\": 1234567890123,
  \"updated\": 1234567890123
}\n")]
    Configure {
        kv_configure_namespace_in: crate::json::JsonOf<diom::models::KvConfigureNamespaceIn>,
    },
    /// Get KV namespace
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom kv namespace get {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"name\": \"some_namespace\"
}\n\nExample response:
{
  \"name\": \"some_namespace\",
  \"created\": 1234567890123,
  \"updated\": 1234567890123
}\n")]
    Get {
        kv_get_namespace_in: crate::json::JsonOf<diom::models::KvGetNamespaceIn>,
    },
}

impl KvNamespaceCommands {
    pub(crate) async fn exec(self, client: &DiomClient, ctx: &CliContext) -> anyhow::Result<()> {
        match self {
            Self::Configure {
                kv_configure_namespace_in,
            } => {
                let resp = client
                    .kv()
                    .namespace()
                    .configure(kv_configure_namespace_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Get {
                kv_get_namespace_in,
            } => {
                let resp = client
                    .kv()
                    .namespace()
                    .get(kv_get_namespace_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
        }

        Ok(())
    }
}
