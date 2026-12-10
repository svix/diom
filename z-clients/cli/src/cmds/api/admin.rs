// this file is @generated
use clap::{Args, Subcommand};
use diom::DiomClient;

#[allow(unused)]
use crate::prelude::*;

use super::{AdminAuthPolicyArgs, AdminAuthRoleArgs, AdminAuthTokenArgs, AdminMetricsArgs};
#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, flatten_help = true)]
pub(crate) struct AdminArgs {
    #[command(subcommand)]
    pub command: AdminCommands,
}

#[allow(clippy::enum_variant_names)]
#[derive(Subcommand)]
pub(crate) enum AdminCommands {
    AuthPolicy(AdminAuthPolicyArgs),
    AuthRole(AdminAuthRoleArgs),
    AuthToken(AdminAuthTokenArgs),
    Metrics(AdminMetricsArgs),
}

impl AdminCommands {
    pub(crate) async fn exec(self, client: &DiomClient, ctx: &CliContext) -> anyhow::Result<()> {
        match self {
            Self::AuthPolicy(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::AuthRole(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::AuthToken(args) => {
                args.command.exec(client, ctx).await?;
            }
            Self::Metrics(args) => {
                args.command.exec(client, ctx).await?;
            }
        }

        Ok(())
    }
}
