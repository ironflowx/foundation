//! Coffee Shop visual example for Ironflow X 0.4 runs.
//!
//! Opens an embedded [`ironflowx::operations::Engine`], registers the `fulfill-order` workflow
//! through [`Engine::embedder_call`], mounts the HTTP door and Web UI via `ironflowx_host::serve`,
//! and runs an in-process barista worker through [`ironflowx::proto::Client`].

#![forbid(unsafe_code)]

pub mod web;
pub mod workflow;

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind as IoErrorKind, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ironflowx::cell::HostClock;
use ironflowx::core::Secret;
use ironflowx::operations::{Engine, generate_seed};
use ironflowx::proto::{Call, Client, Operations};
use ironflowx_host::{Mounts, ServeHandle, serve};

use crate::web::{ShopState, WebState, collect_state};
use crate::workflow::{RetryPolicy, StepDelays, WorkerManager, function_definition};

/// Startup configuration for [`CoffeeShop::start`].
#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub listen_addr: SocketAddr,
    pub retry_policy: RetryPolicy,
    pub delays: StepDelays,
    pub start_worker: bool,
}

impl Config {
    /// Default interactive configuration persisted under the system temp directory.
    pub fn interactive() -> Self {
        Self {
            data_dir: default_data_dir(),
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 3000)),
            retry_policy: RetryPolicy::demo(),
            delays: StepDelays::demo(),
            start_worker: true,
        }
    }
}

/// Default persistent data directory outside the git working tree.
pub fn default_data_dir() -> PathBuf {
    std::env::temp_dir().join("ironflowx-coffee-shop")
}

/// Running Coffee Shop instance (embedded engine, HTTP door, Web UI, and worker manager).
pub struct CoffeeShop {
    addr: SocketAddr,
    web_state: WebState,
    serve_handle: ServeHandle,
}

impl CoffeeShop {
    /// Opens or bootstraps the engine, registers `fulfill-order`, starts `ironflowx_host::serve`,
    /// and optionally starts the in-process barista worker.
    pub async fn start(config: Config) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        fs::create_dir_all(&config.data_dir)?;
        let seed_path = config.data_dir.join("seed");
        let engine_dir = config.data_dir.join("engine");
        let key = load_or_create_seed(&seed_path)?;

        let opened = Engine::open(&engine_dir, HostClock, Some(&key)).await?;
        let engine = opened.engine;

        // Register the workflow function via an in-process embedder grant before serving.
        let embedder = engine.embedder_call("coffee-shop")?;
        engine
            .put_function(&embedder, function_definition(config.retry_policy))
            .await?;

        let listener = TcpListener::bind(config.listen_addr)?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");

        let client = Arc::new(Client::new(&base_url)?);
        let call = Arc::new(Call::with_key(key));
        let worker = Arc::new(WorkerManager::new(
            client.clone(),
            call.clone(),
            config.delays,
        ));

        let web_state = WebState {
            client,
            call,
            worker: worker.clone(),
            data_dir: config.data_dir.display().to_string(),
            listen_addr: base_url,
        };
        let router = web::router(web_state.clone());
        let serve_handle = serve(
            engine,
            listener,
            router,
            Mounts::default(),
            Duration::from_secs(5),
        )?;

        if config.start_worker {
            worker.start().await;
        }

        Ok(Self {
            addr,
            web_state,
            serve_handle,
        })
    }

    /// The bound local socket address (useful when binding port `0` in tests).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Base HTTP URL of the running app and mounted Ironflow X door.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Direct handle to the worker controller and fault toggles.
    pub fn worker(&self) -> &Arc<WorkerManager> {
        &self.web_state.worker
    }

    /// Direct handle to the `Client` talking over loopback to the mounted HTTP door.
    pub fn client(&self) -> &Arc<Client> {
        &self.web_state.client
    }

    /// Shared authenticated `Call` backed by the persisted seed key.
    pub fn call(&self) -> &Arc<Call> {
        &self.web_state.call
    }

    /// Collects the same live shop snapshot served by `GET /api/state`.
    pub async fn snapshot(&self) -> Result<ShopState, ironflowx::proto::OpError> {
        collect_state(&self.web_state).await
    }

    /// Gracefully stops the worker, drains the HTTP host, and closes the embedded engine.
    pub async fn shutdown(self) -> io::Result<()> {
        self.web_state.worker.graceful_stop().await;
        self.serve_handle.close().await
    }
}

/// Reads the persisted seed or creates and syncs a new mode-0600 seed before first engine open.
fn load_or_create_seed(path: &Path) -> io::Result<Secret> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("seed path has no parent directory"))?;
    if !path.exists() {
        let temp = dir.join(format!("seed.{}.tmp", std::process::id()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&temp)?;
        file.write_all(generate_seed().1.expose().as_bytes())?;
        file.sync_all()?;
        match fs::hard_link(&temp, path) {
            Ok(()) => {}
            Err(err) if err.kind() == IoErrorKind::AlreadyExists => {}
            Err(err) => {
                let _ = fs::remove_file(&temp);
                return Err(err);
            }
        }
        fs::remove_file(&temp)?;
        File::open(dir)?.sync_all()?;
    }
    Ok(Secret::new(fs::read_to_string(path)?))
}
