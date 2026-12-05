mod logging;
mod port;

use std::{error::Error, net::SocketAddr, path::PathBuf, process::ExitCode};

use tokio::net::TcpListener;
use tracing::{info, warn};

enum Cli {
    Version,
    Help,
    Check(PathBuf),
    Serve(Option<PathBuf>),
}

fn parse_cli() -> Result<Cli, String> {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else {
        let from_env = std::env::var_os("CONFIG_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        return Ok(Cli::Serve(from_env));
    };
    let text = first.to_string_lossy();
    match text.as_ref() {
        "-V" | "--version" => {
            if args.next().is_some() {
                return Err(
                    "usage: home-link [--version | --check <config.yaml> | <config.yaml>]".into(),
                );
            }
            Ok(Cli::Version)
        }
        "-h" | "--help" => Ok(Cli::Help),
        "--check" => {
            let Some(path) = args.next() else {
                return Err("--check requires a config file path".into());
            };
            if args.next().is_some() {
                return Err("--check takes exactly one config file path".into());
            }
            Ok(Cli::Check(PathBuf::from(path)))
        }
        other if other.starts_with('-') => Err(format!("unknown option: {other}")),
        _ => {
            if args.next().is_some() {
                return Err(
                    "usage: home-link [--version | --check <config.yaml> | <config.yaml>]".into(),
                );
            }
            Ok(Cli::Serve(Some(PathBuf::from(first))))
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = match parse_cli() {
        Ok(cli) => cli,
        Err(message) => {
            eprintln!("error: {message}");
            return ExitCode::from(2);
        }
    };

    match cli {
        Cli::Version => {
            println!("home-link {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Cli::Help => {
            println!("Usage: home-link [--version | --check <config.yaml> | <config.yaml>]");
            ExitCode::SUCCESS
        }
        Cli::Check(path) => match home_link::config::load(&path) {
            Ok(_) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        },
        Cli::Serve(config_path) => match serve(config_path).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

async fn serve(config_path: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    logging::init();

    let db_path = std::env::var("DATABASE_PATH").unwrap_or_else(|_| "home-link.db".into());
    let db = home_link::open_db(&db_path)?;
    info!(%db_path, "database opened");

    let matter_url = std::env::var("MATTER_SERVER_URL")
        .ok()
        .filter(|url| !url.is_empty());
    info!(
        matter_url = matter_url.as_deref().unwrap_or("unset"),
        "matterjs-server"
    );

    let sesame = home_link::sesame::Config::from_env();
    match &sesame {
        Ok(config) => info!(?config, "SESAME"),
        Err(reason) => info!(reason, "SESAME unlock disabled"),
    }

    let outside = |name, default: &str| {
        std::env::var(name)
            .ok()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| default.into())
    };
    let mut home = home_link::Home::new(db, matter_url.clone())
        .with_sesame(sesame)
        .with_outside(home_link::Outside {
            gsi_url: outside("GSI_URL", home_link::outside::GSI_URL),
            open_meteo_url: outside("OPEN_METEO_URL", home_link::outside::OPEN_METEO_URL),
        });
    if let Some(path) = config_path {
        info!(path = %path.display(), "loading configuration");
        home = home.with_config_file(path)?;
    } else {
        info!("no configuration file set; automations disabled");
    }

    match std::env::var("SWITCHBOT_METER_ADDRESS")
        .ok()
        .filter(|text| !text.is_empty())
    {
        None => info!("SwitchBot meter unset"),
        Some(text) => match home_link::meter::address(&text) {
            Some(address) => {
                // The address stays out of the logs, as out of the repository.
                info!("SwitchBot meter set");
                home = home.with_meter(address);
            }
            None => {
                warn!("SWITCHBOT_METER_ADDRESS is not a Bluetooth address; meter disabled");
            }
        },
    }
    let env = |name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let bluetooth_adapter = env("BLUETOOTH_ADAPTER");
    let rejoin_adapter = env("REJOIN_BLUETOOTH_ADAPTER");
    if let Some(adapter) = bluetooth_adapter.as_deref() {
        info!(adapter, "Bluetooth adapter set");
    }
    info!(
        adapter = rejoin_adapter
            .as_deref()
            .or(bluetooth_adapter.as_deref())
            .unwrap_or("first"),
        "lights that leave are looked for over Bluetooth"
    );
    home = home.with_bluetooth_adapters(
        bluetooth_adapter.as_deref(),
        rejoin_adapter.as_deref(),
        env("MATTER_BLE_PROXY_URL"),
    );

    let bind_addr = SocketAddr::from(([0, 0, 0, 0], port::from_env()?));
    let listener = TcpListener::bind(bind_addr).await?;
    info!(%bind_addr, "server listening");

    spawn_reload_handler(home.clone());
    home.start();

    axum::serve(
        listener,
        home.router()
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    info!("server stopped");
    Ok(())
}

#[cfg(unix)]
fn spawn_reload_handler(home: home_link::Home) {
    tokio::spawn(async move {
        let Ok(mut sighup) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        else {
            warn!("failed to install SIGHUP handler");
            return;
        };
        while sighup.recv().await.is_some() {
            if let Err(error) = home.reload_config() {
                warn!(%error, "SIGHUP config reload failed; keeping previous config");
            }
        }
    });
}

#[cfg(not(unix))]
fn spawn_reload_handler(_home: home_link::Home) {}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl-C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }

    info!("shutdown signal received");
}
