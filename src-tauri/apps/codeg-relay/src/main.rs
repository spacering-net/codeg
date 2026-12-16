//! `codeg-relay` command line.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::builder::BoolishValueParser;
use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use codeg_relay::{AuthMode, Config, Tuning};
use tracing_subscriber::EnvFilter;

/// Codeg relay: connects Codeg hosts with their paired devices through
/// end-to-end encrypted tunnels, and serves the relay page browsers open.
#[derive(Parser)]
#[command(name = "codeg-relay", version, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    // `codeg-relay` without a subcommand runs `serve` with these.
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand)]
enum Command {
    /// Run the relay (the default).
    Serve(ServeArgs),
    /// Manage the access key of a self-hosted relay.
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
}

#[derive(Subcommand)]
enum KeyCommand {
    /// Replace the access key and print the new link. The old key stops
    /// working; a running relay picks the new one up within seconds and
    /// disconnects hosts that used the old key.
    Rotate(RotateArgs),
}

#[derive(Clone, Copy, ValueEnum)]
enum AuthArg {
    /// One shared access key (self-hosted relays).
    AccessKey,
    /// SpaceRing relay tokens (the hosted relay).
    Srn,
}

#[derive(Args, Clone)]
struct ServeArgs {
    /// Address to listen on (HTTP and WebSocket; put TLS in front).
    #[arg(long, env = "CODEG_RELAY_LISTEN", default_value = "0.0.0.0:8080")]
    listen: SocketAddr,
    /// Public URL of the relay, e.g. https://relay.example.com (plain
    /// http:// only for loopback addresses).
    #[arg(long, env = "CODEG_RELAY_PUBLIC_URL")]
    public_url: Option<String>,
    /// Directory for relay.json (the access key's hash).
    #[arg(long, env = "CODEG_RELAY_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// How hosts are admitted.
    #[arg(long, env = "CODEG_RELAY_AUTH", value_enum, default_value_t = AuthArg::AccessKey)]
    auth: AuthArg,
    /// SpaceRing JWKS URL (srn mode; default: <issuer>/.well-known/codeg-relay/jwks.json).
    #[arg(long, env = "CODEG_RELAY_JWKS_URL")]
    jwks_url: Option<String>,
    /// Expected SpaceRing token issuer (srn mode).
    #[arg(long, env = "CODEG_RELAY_ISSUER", default_value = codeg_relay_proto::SRN_ISSUER)]
    issuer: String,
    /// Take the client address from the rightmost X-Forwarded-For entry
    /// (only behind a reverse proxy that sets it).
    #[arg(
        long,
        env = "CODEG_RELAY_TRUST_PROXY",
        action = ArgAction::SetTrue,
        value_parser = BoolishValueParser::new()
    )]
    trust_proxy: bool,
    /// Devices per host (access-key mode; a cap on the token's limit in srn mode).
    #[arg(long, env = "CODEG_RELAY_MAX_DEVICES", default_value_t = codeg_relay::DEFAULT_MAX_DEVICES)]
    max_devices: u32,
    /// Concurrent device connections per host (a cap in srn mode).
    #[arg(long, env = "CODEG_RELAY_MAX_CONNS", default_value_t = codeg_relay::DEFAULT_MAX_CONNS)]
    max_conns: u32,
    /// Bandwidth per host in bytes per second, both directions together; 0 = unlimited (a cap in srn mode).
    #[arg(long, env = "CODEG_RELAY_MAX_BPS", default_value_t = 0)]
    max_bps: u64,
    /// Serve /metrics on this address instead of the public listener.
    #[arg(long, env = "CODEG_RELAY_METRICS_LISTEN")]
    metrics_listen: Option<SocketAddr>,
    /// SpaceRing region catalog to serve at /__relay/regions, fetched at
    /// start and every 10 minutes (SpaceRing relays only).
    #[arg(long, env = "RELAY_REGIONS_URL")]
    regions_url: Option<String>,
}

#[derive(Args)]
struct RotateArgs {
    /// Directory holding relay.json.
    #[arg(long, env = "CODEG_RELAY_DATA_DIR")]
    data_dir: PathBuf,
    /// Public URL for the printed link (default: the one stored by the relay).
    #[arg(long, env = "CODEG_RELAY_PUBLIC_URL")]
    public_url: Option<String>,
}

/// The access key may only come from the environment: a command-line flag
/// would show it in process listings.
const ACCESS_KEY_ENV: &str = "CODEG_RELAY_ACCESS_KEY";

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

async fn serve(args: ServeArgs) -> ExitCode {
    let Some(public_url) = args.public_url else {
        eprintln!("codeg-relay: --public-url (or CODEG_RELAY_PUBLIC_URL) is required");
        return ExitCode::FAILURE;
    };
    let mut config = Config::new(public_url);
    config.listen = args.listen;
    config.data_dir = args.data_dir;
    config.auth = match args.auth {
        AuthArg::AccessKey => AuthMode::AccessKey,
        AuthArg::Srn => AuthMode::Srn,
    };
    config.jwks_url = args.jwks_url;
    config.issuer = args.issuer;
    config.trust_proxy = args.trust_proxy;
    config.max_devices = args.max_devices;
    config.max_conns = args.max_conns;
    config.max_bps = args.max_bps;
    config.metrics_listen = args.metrics_listen;
    config.regions_url = args.regions_url.filter(|url| !url.trim().is_empty());
    config.access_key = std::env::var(ACCESS_KEY_ENV)
        .ok()
        .filter(|key| !key.trim().is_empty());
    config.tuning = Tuning::default();

    match codeg_relay::serve(config, shutdown_signal()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("codeg-relay: {error}");
            ExitCode::FAILURE
        }
    }
}

fn rotate(args: RotateArgs) -> ExitCode {
    match codeg_relay::rotate_access_key(&args.data_dir, args.public_url.as_deref()) {
        Ok(link) => {
            println!("{link}");
            eprintln!(
                "The previous access key no longer works. A running relay switches to the new \
                 key within a few seconds and disconnects hosts that used the old one. \
                 ({ACCESS_KEY_ENV}, when set, overrides relay.json.)"
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("codeg-relay: {error}");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing();
    match cli.command {
        Some(Command::Key {
            command: KeyCommand::Rotate(args),
        }) => rotate(args),
        Some(Command::Serve(args)) => serve(args).await,
        None => serve(cli.serve).await,
    }
}
