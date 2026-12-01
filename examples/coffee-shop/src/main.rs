//! CLI entrypoint for the Ironflow X Coffee Shop visual runs example.

#![forbid(unsafe_code)]

use std::fs;

use coffee_shop::{CoffeeShop, Config};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt().with_target(false).init();

    let (config, reset) = parse_args(std::env::args().skip(1))?;
    if reset && config.data_dir.exists() {
        fs::remove_dir_all(&config.data_dir)?;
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
    let mut config = Config::interactive();
    let mut reset = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => {
                let value = args.next().ok_or("--listen requires an address")?;
                config.listen_addr = value.parse()?;
            }
            "--data-dir" => {
                let value = args.next().ok_or("--data-dir requires a path")?;
                config.data_dir = value.into();
            }
            "--reset" => reset = true,
            "-h" | "--help" => {
                let defaults = Config::interactive();
                println!(
                    "Usage: coffee-shop [--listen ADDR] [--data-dir PATH] [--reset]\n\n\
                     Defaults:\n  --listen   {}\n  --data-dir {}",
                    defaults.listen_addr,
                    defaults.data_dir.display()
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }

    Ok((config, reset))
}
