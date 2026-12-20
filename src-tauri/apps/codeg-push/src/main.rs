//! `codeg-push` command line.

use std::io::IsTerminal as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::builder::BoolishValueParser;
use clap::{ArgAction, Args, Parser, Subcommand};
use codeg_push::{ApnsCredentials, Config, HandleKeys, ServiceAccount, Tuning};
use tracing_subscriber::EnvFilter;

/// Codeg push gateway: forwards end-to-end encrypted notifications from
/// Codeg computers to phones through APNs and FCM.
#[derive(Parser)]
#[command(name = "codeg-push", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the gateway.
    Serve(Box<ServeArgs>),
    /// Check that a gateway answers /healthz (exit status 0 if it does); for
    /// container health checks, the image has no curl.
    Healthcheck(HealthcheckArgs),
    /// Print a handle key file: a new one, or with --rotate an existing one
    /// with a new current key added (the old keys stay for opening). Every
    /// node needs the same file.
    GenHandleKey(GenHandleKeyArgs),
}

#[derive(Args)]
struct ServeArgs {
    /// Address to listen on (HTTP; put TLS in front). The default only
    /// takes connections from this machine; containers use 0.0.0.0:8080.
    #[arg(long, env = "CODEG_PUSH_LISTEN", default_value = "127.0.0.1:8080")]
    listen: SocketAddr,
    /// Take the client address from the rightmost X-Forwarded-For entry
    /// (only behind a reverse proxy that sets it).
    #[arg(
        long,
        env = "CODEG_PUSH_TRUST_PROXY",
        action = ArgAction::SetTrue,
        value_parser = BoolishValueParser::new()
    )]
    trust_proxy: bool,
    /// Serve /metrics on this address (e.g. 0.0.0.0:9091, not published);
    /// without it there is no /metrics.
    #[arg(long, env = "CODEG_PUSH_METRICS_LISTEN")]
    metrics_listen: Option<SocketAddr>,
    /// handle-keys.json (from `gen-handle-key`); the same file on every
    /// node.
    #[arg(long, env = "CODEG_PUSH_HANDLE_KEYS")]
    handle_keys: PathBuf,
    /// The APNs key (.p8). With --apns-key-id and --apns-team-id; without
    /// them, sends to iPhones answer 503.
    #[arg(long, env = "CODEG_PUSH_APNS_KEY_FILE")]
    apns_key_file: Option<PathBuf>,
    /// The Key ID of the .p8 key.
    #[arg(long, env = "CODEG_PUSH_APNS_KEY_ID")]
    apns_key_id: Option<String>,
    /// The Apple Developer Team ID.
    #[arg(long, env = "CODEG_PUSH_APNS_TEAM_ID")]
    apns_team_id: Option<String>,
    /// apns-topic: the iOS app's bundle id.
    #[arg(long, env = "CODEG_PUSH_APNS_TOPIC", default_value = codeg_push::APNS_DEFAULT_TOPIC)]
    apns_topic: String,
    /// The FCM service account's JSON key; without it, sends to Android
    /// phones answer 503.
    #[arg(long, env = "CODEG_PUSH_FCM_CREDENTIALS")]
    fcm_credentials: Option<PathBuf>,
    /// Tests only: base URL for both APNs environments.
    #[arg(long, env = "CODEG_PUSH_APNS_URL", hide = true)]
    apns_url: Option<String>,
    /// Tests only: FCM base URL.
    #[arg(long, env = "CODEG_PUSH_FCM_URL", hide = true)]
    fcm_url: Option<String>,
    /// Tests only: OAuth token URL.
    #[arg(long, env = "CODEG_PUSH_OAUTH_URL", hide = true)]
    oauth_url: Option<String>,
}

#[derive(Args)]
struct HealthcheckArgs {
    /// What to fetch.
    #[arg(
        long,
        env = "CODEG_PUSH_HEALTHCHECK_URL",
        default_value = "http://127.0.0.1:8080/healthz"
    )]
    url: String,
}

#[derive(Args)]
struct GenHandleKeyArgs {
    /// The current handle-keys.json: print it with a new key added and made
    /// current.
    #[arg(long)]
    rotate: Option<PathBuf>,
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // `docker logs` and journald get plain text; colors only on a terminal.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stderr().is_terminal())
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

fn config(args: ServeArgs) -> Result<Config, String> {
    let handle_keys = HandleKeys::load(&args.handle_keys).map_err(|error| error.to_string())?;
    let mut config = Config::new(handle_keys);
    config.listen = args.listen;
    config.trust_proxy = args.trust_proxy;
    config.metrics_listen = args.metrics_listen;
    config.apns = match (args.apns_key_file, args.apns_key_id, args.apns_team_id) {
        (None, None, None) => None,
        (Some(file), Some(key_id), Some(team_id)) => Some(
            ApnsCredentials::load(&file, &key_id, &team_id, &args.apns_topic)
                .map_err(|error| error.to_string())?,
        ),
        _ => {
            return Err("--apns-key-file, --apns-key-id and --apns-team-id go together".to_owned())
        }
    };
    config.fcm = args
        .fcm_credentials
        .map(|path| ServiceAccount::load(&path))
        .transpose()
        .map_err(|error| error.to_string())?;
    config.apns_url = args.apns_url;
    config.fcm_url = args.fcm_url;
    config.oauth_url = args.oauth_url;
    config.tuning = Tuning::default();
    Ok(config)
}

async fn serve(args: ServeArgs) -> ExitCode {
    let config = match config(args) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("codeg-push: {error}");
            return ExitCode::FAILURE;
        }
    };
    match codeg_push::serve(config, shutdown_signal()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("codeg-push: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn healthcheck(args: HealthcheckArgs) -> ExitCode {
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("codeg-push: {error}");
            return ExitCode::FAILURE;
        }
    };
    match client.get(&args.url).send().await {
        Ok(response) if response.status().is_success() => ExitCode::SUCCESS,
        Ok(response) => {
            eprintln!("codeg-push: {} answered {}", args.url, response.status());
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("codeg-push: {}: {error}", args.url);
            ExitCode::FAILURE
        }
    }
}

/// Prints the key file on stdout (redirect it into a file only the gateway's
/// user can read); messages go to stderr.
fn gen_handle_key(args: GenHandleKeyArgs) -> ExitCode {
    let keys = match args.rotate {
        None => HandleKeys::generate(),
        Some(path) => {
            let mut keys = match HandleKeys::load(&path) {
                Ok(keys) => keys,
                Err(error) => {
                    eprintln!("codeg-push: {error}");
                    return ExitCode::FAILURE;
                }
            };
            match keys.rotate() {
                Ok(kid) => eprintln!(
                    "Added key {kid} as current. Deploy this file to every node; remove the \
                     old keys 60 days later."
                ),
                Err(error) => {
                    eprintln!("codeg-push: {error}");
                    return ExitCode::FAILURE;
                }
            }
            keys
        }
    };
    print!("{}", keys.to_json());
    ExitCode::SUCCESS
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Serve(args) => {
            init_tracing();
            serve(*args).await
        }
        // A health check runs every few seconds: it logs nothing.
        Command::Healthcheck(args) => healthcheck(args).await,
        Command::GenHandleKey(args) => gen_handle_key(args),
    }
}
