// this file is @generated
use clap::{Args, Subcommand};
use diom::DiomClient;

#[allow(unused)]
use crate::prelude::*;

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, flatten_help = true)]
pub(crate) struct CacheNamespaceArgs {
    #[command(subcommand)]
    pub command: CacheNamespaceCommands,
}

#[allow(clippy::enum_variant_names)]
#[derive(Subcommand)]
pub(crate) enum CacheNamespaceCommands {
    /// Configure cache namespace
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom cache namespace configure {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"name\": \"some_namespace\",
  \"eviction_policy\": \"no-eviction\"
}\n\nExample response:
{
  \"name\": \"some_namespace\",
  \"eviction_policy\": \"no-eviction\",
  \"created\": 1234567890123,
  \"updated\": 1234567890123
}\n")]
    Configure {
        cache_configure_namespace_in: crate::json::JsonOf<diom::models::CacheConfigureNamespaceIn>,
    },
    /// Get cache namespace
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom cache namespace get {...}\n",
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
  \"eviction_policy\": \"no-eviction\",
  \"created\": 1234567890123,
  \"updated\": 1234567890123
}\n")]
    Get {
        cache_get_namespace_in: crate::json::JsonOf<diom::models::CacheGetNamespaceIn>,
    },
}

impl CacheNamespaceCommands {
    pub(crate) async fn exec(self, client: &DiomClient, ctx: &CliContext) -> anyhow::Result<()> {
        match self {
            Self::Configure {
                cache_configure_namespace_in,
            } => {
                let resp = client
                    .cache()
                    .namespace()
                    .configure(cache_configure_namespace_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Get {
                cache_get_namespace_in,
            } => {
                let resp = client
                    .cache()
                    .namespace()
                    .get(cache_get_namespace_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
        }

        Ok(())
    }
}
