mod coverage;
mod server;

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde::Deserialize;

const MAX_TAKE_MS: u64 = 300_000;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Listen for the app and for local take requests on separate ports.
    Serve {
        #[arg(long, default_value = "127.0.0.1:17345", value_parser = loopback_addr)]
        listen: SocketAddr,
        #[arg(long, default_value = "127.0.0.1:17346", value_parser = loopback_addr)]
        control_listen: SocketAddr,
        #[arg(long, default_value = ".canyon_output")]
        output_dir: PathBuf,
        #[arg(long, default_value = "20s", value_parser = poll_duration)]
        poll_timeout: Duration,
    },
    /// Request a snapshot and print its saved path after the write succeeds.
    Take {
        #[arg(long, default_value = "http://127.0.0.1:17346", value_parser = control_origin)]
        control_url: reqwest::Url,
        #[arg(long, default_value = "snapshot")]
        label: String,
        #[arg(long, default_value = "30s", value_parser = take_duration)]
        timeout: Duration,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Serve {
            listen,
            control_listen,
            output_dir,
            poll_timeout,
        } => server::serve(listen, control_listen, output_dir, poll_timeout).await,
        Command::Take {
            control_url,
            label,
            timeout,
        } => take(control_url, label, timeout).await,
    }
}

async fn take(url: reqwest::Url, label: String, timeout: Duration) -> Result<()> {
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()?
        .post(url.join("/v1/take")?)
        .json(&server::TakeRequest {
            label,
            timeout_ms: timeout.as_millis().try_into()?,
        })
        .send()
        .await
        .context("could not request a snapshot; is covsnap serve running?")?;

    let status = response.status();
    if !status.is_success() {
        #[derive(Deserialize)]
        struct ErrorResponse {
            error: String,
        }
        match response.json::<ErrorResponse>().await {
            Ok(body) => bail!("{} (HTTP {status})", body.error),
            Err(_) => bail!("snapshot request failed (HTTP {status})"),
        }
    }
    let result: server::Saved = response.json().await.context("invalid take response")?;
    println!("{}", result.path.display());
    Ok(())
}

fn loopback_addr(input: &str) -> Result<SocketAddr> {
    let addr: SocketAddr = input.parse().context("expected an IP address and port")?;
    if !addr.ip().is_loopback() {
        bail!("only loopback listeners are allowed");
    }
    Ok(addr)
}

fn control_origin(input: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(input)?;
    if url.scheme() != "http"
        || !url.host_str().is_some_and(server::is_loopback_host)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("expected a loopback HTTP origin, e.g. http://127.0.0.1:17346");
    }
    Ok(url)
}

fn parse_duration(input: &str, max: Duration) -> Result<Duration> {
    let duration = humantime::parse_duration(input)?;
    if duration < Duration::from_millis(1) || duration > max {
        bail!(
            "duration must be between 1ms and {}",
            humantime::format_duration(max)
        );
    }
    Ok(duration)
}

fn poll_duration(input: &str) -> Result<Duration> {
    parse_duration(input, Duration::from_secs(25))
}

fn take_duration(input: &str) -> Result<Duration> {
    parse_duration(input, Duration::from_millis(MAX_TAKE_MS))
}
