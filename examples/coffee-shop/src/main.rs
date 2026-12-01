//! CLI entrypoint for the Ironflow X Coffee Shop visual runs example.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;

use coffee_shop::{CoffeeShop, Config, default_data_dir, reset_data_dir};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt().with_target(false).init();

    let (config, reset) = parse_args(std::env::args().skip(1))?;
    if reset {
        reset_data_dir(&config.data_dir)?;
        println!("Cleared data directory: {}", config.data_dir.display());
    }

    let data_dir = config.data_dir.display().to_string();
    let shop = CoffeeShop::start(config).await?;
    println!();
    println!("  Ironflow X Coffee Shop is open!");
    println!("  Local:      {}", shop.ui_url());
    if let Some(network_url) = shop.network_url() {
        println!("  Network:    {network_url}");
    } else if shop.addr().ip().is_unspecified() {
        println!("  Network:    http://{} (no LAN IP detected)", shop.addr());
    }
    if shop.api_token().is_some() {
        println!("  Auth:       LAN session token required on /api/* (included in URLs above)");
    }
    println!(
        "  Health:     {}/health  |  {}/ready",
        shop.url(),
        shop.url()
    );
    println!("  Data dir:   {data_dir} (pass --reset to start fresh)");
    println!("  Press Ctrl-C to stop cleanly.");
    println!();

    tokio::signal::ctrl_c().await?;
    println!("\nShutting down worker and draining engine...");
    shop.shutdown().await?;
    println!("Closed cleanly.");
    Ok(())
}

fn parse_args(
    mut args: impl Iterator<Item = String>,
) -> Result<(Config, bool), Box<dyn std::error::Error + Send + Sync>> {
    let mut listen_addr: Option<SocketAddr> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut reset = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => {
                let value = args.next().ok_or("--listen requires an address")?;
                listen_addr = Some(value.parse()?);
            }
            "--data-dir" => {
                let value = args.next().ok_or("--data-dir requires a path")?;
                data_dir = Some(value.into());
            }
            "--reset" => reset = true,
            "-h" | "--help" => {
                let default_dir = default_data_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| {
                        "<requires XDG_STATE_HOME, HOME, or --data-dir>".to_owned()
                    });
                println!(
                    "Usage: coffee-shop [--listen ADDR] [--data-dir PATH] [--reset]\n\n\
                     Defaults:\n  --listen   {}\n  --data-dir {default_dir}",
                    Config::DEFAULT_LISTEN_ADDR,
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }

    let mut config = match data_dir {
        Some(dir) => Config::with_data_dir(dir),
        None => Config::interactive()?,
    };
    if let Some(addr) = listen_addr {
        config.listen_addr = addr;
    }

    Ok((config, reset))
}
