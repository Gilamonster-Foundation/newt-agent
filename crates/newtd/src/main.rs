//! Authenticated role routing for running inference servers.

mod catalog;
mod http;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Path to the operator's TOML file containing profiles and role bindings.
    #[arg(long)]
    config: PathBuf,
    /// Local listen address. Use a TLS reverse proxy to serve remote clients.
    #[arg(long, default_value = "127.0.0.1:8787")]
    listen: SocketAddr,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Preview a set of roles against the configured serving memory budget.
    Plan {
        /// Roles that need to be resident together.
        #[arg(required = true)]
        roles: Vec<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let config = std::fs::read_to_string(&args.config).context("read newtd configuration")?;
    let catalog = catalog::Catalog::parse(&config)?;
    if let Some(Command::Plan { roles }) = args.command {
        println!("{}", serde_json::to_string_pretty(&catalog.plan(&roles)?)?);
        return Ok(());
    }
    anyhow::ensure!(
        args.listen.ip().is_loopback(),
        "bind to a loopback interface and use a TLS reverse proxy for remote access"
    );
    let token = std::env::var("NEWTD_TOKEN").context("set NEWTD_TOKEN to a bearer credential")?;
    let app = http::router(catalog, token)?;
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    println!("Listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
