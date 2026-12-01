//! CLI entrypoint for the Ironflow X Coffee Shop visual runs example.

#![forbid(unsafe_code)]

use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use coffee_shop::{CoffeeShop, Config, default_data_dir};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt().with_target(false).init();

    let args = parse_args(std::env::args().skip(1))?;
    if args.reset && args.data_dir.exists() {
        fs::remove_dir_all(&args.data_dir)?;
        println!("Cleared data directory: {}", args.data_dir.display());
    }

    let mut config = Config::interactive();
    config.data_dir = args.data_dir;
    config.listen_addr = args.listen_addr;

    let shop = CoffeeShop::start(config).await?;
    println!();
    println!("  Ironflow X Coffee Shop is open!");
    println!("  Local:      {}", shop.url());
    if let Some(network_url) = shop.network_url() {
        println!("  Network:    {network_url}");
    } else if shop.addr().ip().is_unspecified() {
        println!("  Network:    http://{} (no LAN IP detected)", shop.addr());
    }
    println!(
        "  Health:     {}/health  |  {}/ready",
        shop.url(),
        shop.url()
    );
    println!(
        "  Data dir:   {} (pass --reset to start fresh)",
        shop.snapshot()
            .await
            .map(|s| s.data_dir)
            .unwrap_or_default()
    );
    println!("  Press Ctrl-C to stop cleanly.");
    println!();

    tokio::signal::ctrl_c().await?;
    println!("\nShutting down worker and draining engine...");
    shop.shutdown().await?;
    println!("Closed cleanly.");
    Ok(())
}

struct CliArgs {
    listen_addr: SocketAddr,
    data_dir: PathBuf,
    reset: bool,
}

fn parse_args(
    mut args: impl Iterator<Item = String>,
) -> Result<CliArgs, Box<dyn std::error::Error + Send + Sync>> {
    let mut listen_addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 3000));
    let mut data_dir = default_data_dir();
    let mut reset = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => {
                let value = args.next().ok_or("--listen requires an address")?;
                listen_addr = value.parse()?;
            }
            "--data-dir" => {
                let value = args.next().ok_or("--data-dir requires a path")?;
                data_dir = PathBuf::from(value);
            }
            "--reset" => reset = true,
            "-h" | "--help" => {
                println!(
                    "Usage: coffee-shop [--listen ADDR] [--data-dir PATH] [--reset]\n\n\
                     Defaults:\n  --listen   0.0.0.0:3000\n  --data-dir {}",
                    default_data_dir().display()
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }

    Ok(CliArgs {
        listen_addr,
        data_dir,
        reset,
    })
}
