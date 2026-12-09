use std::{io::IsTerminal, sync::Arc};

use anyhow::Result;
use clap::{Parser, Subcommand};
use clap_complete::Shell;
use diom::{DEFAULT_URL, DiomClient, DiomOptions};
use rustfs_mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

use self::{
    cmds::{
        api::{
            AdminArgs, CacheArgs, ClusterAdminArgs as RawClusterAdminArgs, HealthArgs,
            IdempotencyArgs, KvArgs, MsgsArgs, RateLimitArgs,
        },
        benchmark::BenchmarkArgs,
        cluster::ClusterAdminArgs,
    },
    config::Config,
};

mod cmds;
mod config;
mod json;
mod prelude;
mod utils;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const BIN_NAME: &str = env!("CARGO_BIN_NAME");

/// CLI for interacting with the Diom components platform
///
/// In addition to these arguments, the CLI will automatically load
/// configuration from the `diom-cli-config.toml` file under your
/// system's configuration directory (e.g., `~/.config` on Unix).
#[derive(Parser)]
#[command(version, bin_name = BIN_NAME)]
struct Cli {
    /// Controls when to use color.
    #[arg(long, default_value_t = clap::ColorChoice::Auto, value_name = "WHEN", value_enum, global = true)]
    color: clap::ColorChoice,
    #[arg(
        short,
        long,
        action = clap::ArgAction::Count,
        help = "Log more. This option may be repeated up to 3 times"
    )]
    verbose: u8,
    #[arg(
        short,
        long,
        default_value = DEFAULT_URL,
        help = format!("Base url for server. Overrides any config file."),
        env = "DIOM_SERVER_URL"
    )]
    server_url: Option<String>,
    #[arg(
        long,
        help = "Authentication token. Overrides any config file.",
        env = "DIOM_AUTH_TOKEN"
    )]
    auth_token: Option<String>,
    #[arg(short, long, help = "Use compact JSON output")]
    compact: bool,
    #[command(subcommand)]
    command: RootCommands,
}

impl Cli {
    fn log_level(&self) -> tracing::Level {
        match self.verbose {
            3.. => tracing::Level::TRACE,
            2 => tracing::Level::DEBUG,
            1 => tracing::Level::INFO,
            0 => tracing::Level::WARN,
        }
    }
}

// N.b Ordering matters here for how clap presents the help.
#[derive(Subcommand)]
enum RootCommands {
    /// Set, get, and delete cache keys, as well as managing cache namespaces
    Cache(CacheArgs),
    /// Start, complete, and abort idempotent requests, as well as managing idempotency namespaces
    Idempotency(IdempotencyArgs),
    /// Set, get, and delete KV keys, as well as managing KV namespaces
    Kv(KvArgs),
    /// Interact with streams and queues, as well as managing message-broker namespaces
    Msgs(MsgsArgs),
    /// Inspect and control rate limiters, as well as managing rate-limiter namespaces
    RateLimit(RateLimitArgs),
    /// Helpers for healthchecking the Diom server
    Health(HealthArgs),
    /// Send administrative commands.
    Admin(AdminArgs),
    /// Manipulate a Diom cluster
    ClusterAdmin(ClusterAdminArgs),
    /// Send raw cluster management commands
    ///
    /// Prefer the cluster-admin family of commands unless
    /// you're developing diom itself.
    RawClusterAdmin(RawClusterAdminArgs),
    /// Benchmark module throughput
    Benchmark(BenchmarkArgs),
    /// Get the version of the Diom CLI
    Version,
    /// Generate the autocompletion script for the specified shell
    Completion { shell: Shell },
}

#[derive(Clone, Copy)]
pub enum Color {
    ForceOn,
    ForceOff,
    AutoOn,
    AutoOff,
}

impl Color {
    pub fn enabled(self) -> bool {
        matches!(self, Self::ForceOn | Self::AutoOn)
    }
}

pub struct CliContext {
    pub compact_output: bool,
    pub color: Color,
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut cli = Cli::parse();

    let isatty = std::io::stdout().is_terminal();

    let context = CliContext {
        compact_output: cli.compact,
        color: match (cli.color, isatty) {
            (clap::ColorChoice::Always, _) => Color::ForceOn,
            (clap::ColorChoice::Never, _) => Color::ForceOff,
            (_, true) => Color::AutoOn,
            (_, false) => Color::AutoOff,
        },
    };

    if context.color.enabled() {
        yansi::enable();
    } else {
        yansi::disable();
    }

    if cli.auth_token.is_none()
        && let Ok(token) = std::env::var("DIOM_ADMIN_TOKEN")
    {
        cli.auth_token = Some(token);
    }

    tracing_subscriber::fmt()
        .with_max_level(cli.log_level())
        .with_timer(tracing_subscriber::fmt::time::LocalTime::rfc_3339())
        .init();

    // rustls requires a crypto backend ("provider") choice to be made explicitly
    // The Diom SDK uses the default provider if a default is not installed, but
    // we use reqwest directly in some code paths, which does not do this.
    _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    // XXX: cfg can give an Err in certain situations.
    // Assigning the variable here since several match arms need a `&Config` but the rest of them
    // won't care/are still usable if the config doesn't exist.
    // To this, the `?` is deferred until the point inside a given match arm needs the config value.
    let cfg = Config::load(&cli);
    match cli.command {
        // Local-only things
        RootCommands::Version => println!("{VERSION}"),
        RootCommands::Completion { shell } => cmds::completion::generate(&shell)?,

        // Remote API calls
        RootCommands::Cache(args) => {
            let client = get_client(&cfg?)?;
            args.command.exec(&client, &context).await?;
        }
        RootCommands::Idempotency(args) => {
            let client = get_client(&cfg?)?;
            args.command.exec(&client, &context).await?;
        }
        RootCommands::Kv(args) => {
            let cfg = cfg?;
            let client = get_client(&cfg)?;
            args.command.exec(&client, &context).await?;
        }
        RootCommands::Msgs(args) => {
            let client = get_client(&cfg?)?;
            args.command.exec(&client, &context).await?;
        }
        RootCommands::RateLimit(args) => {
            let client = get_client(&cfg?)?;
            args.command.exec(&client, &context).await?;
        }
        RootCommands::Health(args) => {
            let client = get_client(&cfg?)?;
            args.command.exec(&client, &context).await?;
        }
        RootCommands::Admin(args) => {
            let client = get_client(&cfg?)?;
            args.command.exec(&client, &context).await?;
        }
        RootCommands::RawClusterAdmin(args) => {
            let client = get_client(&cfg?)?;
            args.command.exec(&client, &context).await?;
        }
        RootCommands::Benchmark(args) => {
            let cfg = cfg?;
            let mut opts = get_client_options(&cfg)?;
            if let Some(url) = args.server_url.clone() {
                opts.server_url = Some(url);
            }
            let client = Arc::new(DiomClient::new(cfg.auth_token(), Some(opts)));
            args.exec(client).await?;
        }
        RootCommands::ClusterAdmin(args) => {
            let client = get_client(&cfg?)?;
            args.command.exec(&client, &context).await?;
        }
    }

    Ok(())
}

fn get_client(cfg: &Config) -> Result<DiomClient> {
    // FIXME: Add login functionality once there is authn in the server
    /* let token = cfg.auth_token.clone().ok_or_else(|| {
        anyhow::anyhow!("No auth token set. Try running `{BIN_NAME} login` to get started.")
    })?; */
    let opts = get_client_options(cfg)?;
    Ok(DiomClient::new(cfg.auth_token(), Some(opts)))
}

fn get_client_options(cfg: &Config) -> Result<DiomOptions> {
    Ok(DiomOptions {
        debug: false,
        server_url: cfg.server_url().map(Into::into),
        timeout: None,
        #[cfg(all(feature = "http1", feature = "http2"))]
        http1: cfg.http1,
        ..DiomOptions::default()
    })
}
