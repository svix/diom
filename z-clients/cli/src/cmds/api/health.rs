// this file is @generated
use clap::{Args, Subcommand};
use diom::DiomClient;

#[allow(unused)]
use crate::prelude::*;

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, flatten_help = true)]
pub(crate) struct HealthArgs {
    #[command(subcommand)]
    pub command: HealthCommands,
}

#[allow(clippy::enum_variant_names)]
#[derive(Subcommand)]
pub(crate) enum HealthCommands {
    /// Verify the server is up and running.
    ///
    /// This endpoint only checks the server itself, not the cluster mechanism, and should not be used
    /// as a readiness gate.
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom health ping\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example response:
{
  \"ok\": true
}\n")]
    Ping {},
    /// Verify that this server is ready to serve customer traffic.
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom health ready\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example response:
{
  \"ok\": true,
  \"message\": \"...\"
}\n")]
    Ready {},
    /// Intentionally return an error
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom health error\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    Error {},
}

impl HealthCommands {
    pub(crate) async fn exec(self, client: &DiomClient, ctx: &CliContext) -> anyhow::Result<()> {
        match self {
            Self::Ping {} => {
                let resp = client.health().ping().await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Ready {} => {
                let resp = client.health().ready().await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Error {} => {
                client.health().error().await?;
            }
        }

        Ok(())
    }
}
