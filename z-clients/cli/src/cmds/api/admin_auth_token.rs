// this file is @generated
use clap::{Args, Subcommand};
use diom::DiomClient;

#[allow(unused)]
use crate::prelude::*;

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, flatten_help = true)]
pub(crate) struct AdminAuthTokenArgs {
    #[command(subcommand)]
    pub command: AdminAuthTokenCommands,
}

#[allow(clippy::enum_variant_names)]
#[derive(Subcommand)]
pub(crate) enum AdminAuthTokenCommands {
    /// Create an auth token
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom admin auth-token create {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"name\": \"some token name\",
  \"role\": \"some token role\",
  \"expiry_ms\": 60000, // Milliseconds from now until the token expires.
  \"enabled\": true // Whether the token is enabled. Defaults to `true`.
}\n\nExample response:
{
  \"id\": \"key_06etngr201xwv7qj08mt4cs03w\",
  \"token\": \"...\",
  \"created\": 1234567890123,
  \"updated\": 1234567890123
}\n")]
    Create {
        admin_auth_token_create_in: crate::json::JsonOf<diom::models::AdminAuthTokenCreateIn>,
    },
    /// Expire an auth token
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom admin auth-token expire {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"id\": \"key_06etngr201xwv7qj08mt4cs03w\",
  \"expiry_ms\": 60000 // Milliseconds from now until the token expires. `None` means expire immediately.
}\n\nExample response:
{
}\n")]
    Expire {
        admin_auth_token_expire_in: crate::json::JsonOf<diom::models::AdminAuthTokenExpireIn>,
    },
    /// Rotate an auth token, invalidating the old one and issuing a new secret
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom admin auth-token rotate {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"id\": \"key_06etngr201xwv7qj08mt4cs03w\"
}\n\nExample response:
{
  \"id\": \"key_06etngr201xwv7qj08mt4cs03w\",
  \"token\": \"...\",
  \"created\": 1234567890123,
  \"updated\": 1234567890123
}\n")]
    Rotate {
        admin_auth_token_rotate_in: crate::json::JsonOf<diom::models::AdminAuthTokenRotateIn>,
    },
    /// Delete an auth token
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom admin auth-token delete {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"id\": \"key_06etngr201xwv7qj08mt4cs03w\"
}\n\nExample response:
{
  \"success\": true
}\n")]
    Delete {
        admin_auth_token_delete_in: crate::json::JsonOf<diom::models::AdminAuthTokenDeleteIn>,
    },
    /// List auth tokens for a given owner
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom admin auth-token list {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"limit\": 123, // Limit the number of returned items
  \"iterator\": \"key_06etngr201xwv7qj08mt4cs03w\" // The iterator returned from a prior invocation
}\n\nExample response:
{
  \"data\": [{\"id\": \"key_06etngr201xwv7qj08mt4cs03w\", \"name\": \"...\", \"created\": 1234567890123, \"updated\": 1234567890123, \"expiry\": 1234567890123, \"role\": \"...\", \"enabled\": true, \"expired\": true}],
  \"iterator\": \"...\",
  \"prev_iterator\": \"...\",
  \"done\": true
}\n")]
    List {
        admin_auth_token_list_in: Option<crate::json::JsonOf<diom::models::AdminAuthTokenListIn>>,
    },
    /// Update an auth token's properties
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom admin auth-token update {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
  \"id\": \"key_06etngr201xwv7qj08mt4cs03w\",
  \"name\": \"some token name\",
  \"expiry_ms\": 60000,
  \"enabled\": true
}\n\nExample response:
{
}\n")]
    Update {
        admin_auth_token_update_in: crate::json::JsonOf<diom::models::AdminAuthTokenUpdateIn>,
    },
    /// Return the role of the currently authenticated token
    #[command(help_template = concat!(
            "{about-with-newline}\n",
            "{usage-heading} {usage}\n\n",
            "Example: diom admin auth-token whoami {...}\n",
            "{after-help}",
            "\n",
            "{all-args}",
        ))]
    #[command(after_help = "Example body:
{
}\n\nExample response:
{
  \"role\": \"some_role_id\"
}\n")]
    Whoami {
        admin_auth_token_whoami_in:
            Option<crate::json::JsonOf<diom::models::AdminAuthTokenWhoamiIn>>,
    },
}

impl AdminAuthTokenCommands {
    pub(crate) async fn exec(self, client: &DiomClient, ctx: &CliContext) -> anyhow::Result<()> {
        match self {
            Self::Create {
                admin_auth_token_create_in,
            } => {
                let resp = client
                    .admin()
                    .auth_token()
                    .create(admin_auth_token_create_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Expire {
                admin_auth_token_expire_in,
            } => {
                let resp = client
                    .admin()
                    .auth_token()
                    .expire(admin_auth_token_expire_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Rotate {
                admin_auth_token_rotate_in,
            } => {
                let resp = client
                    .admin()
                    .auth_token()
                    .rotate(admin_auth_token_rotate_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Delete {
                admin_auth_token_delete_in,
            } => {
                let resp = client
                    .admin()
                    .auth_token()
                    .delete(admin_auth_token_delete_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::List {
                admin_auth_token_list_in,
            } => {
                let resp = client
                    .admin()
                    .auth_token()
                    .list(admin_auth_token_list_in.unwrap_or_default().into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Update {
                admin_auth_token_update_in,
            } => {
                let resp = client
                    .admin()
                    .auth_token()
                    .update(admin_auth_token_update_in.into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
            Self::Whoami {
                admin_auth_token_whoami_in,
            } => {
                let resp = client
                    .admin()
                    .auth_token()
                    .whoami(admin_auth_token_whoami_in.unwrap_or_default().into_inner())
                    .await?;
                crate::json::print_json_output(&resp, ctx)?;
            }
        }

        Ok(())
    }
}
