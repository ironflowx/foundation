//! Coffee Shop visual example for Ironflow X 0.4 runs.
//!
//! Opens an embedded [`ironflowx::operations::Engine`], registers the `fulfill-order` workflow
//! through [`Engine::embedder_call`], mounts the HTTP door and Web UI via `ironflowx_host::serve`,
//! and runs an in-process barista worker through [`ironflowx::proto::Client`].

#![forbid(unsafe_code)]

pub mod web;
pub mod workflow;

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind as IoErrorKind, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ironflowx::cell::{HostClock, new_env_ref};
use ironflowx::core::Secret;
use ironflowx::operations::{Engine, generate_seed};
use ironflowx::proto::{Call, Client, Operations};
use ironflowx_host::{Mounts, ServeHandle, serve};

use crate::web::{ShopState, StateCache, WebState, collect_state};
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
    /// Default interactive configuration: loopback-only and persisted under a per-user directory.
    pub fn interactive() -> Self {
        Self {
            data_dir: default_data_dir(),
            listen_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 3000)),
            retry_policy: RetryPolicy::demo(),
            delays: StepDelays::demo(),
            start_worker: true,
        }
    }
}

/// Best-effort local LAN IPv4 address from the OS routing table (sends no packets).
pub fn lan_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(1, 1, 1, 1), 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Converts a bound socket address into a connectable local HTTP address.
fn local_connect_addr(bound: SocketAddr) -> SocketAddr {
    match bound.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::from((Ipv4Addr::LOCALHOST, bound.port()))
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::from((Ipv6Addr::LOCALHOST, bound.port()))
        }
        _ => bound,
    }
}

/// Default persistent data directory in a per-user state path outside the git working tree.
pub fn default_data_dir() -> PathBuf {
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(state_home).join("ironflowx-coffee-shop");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("ironflowx-coffee-shop");
    }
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
        create_private_dir(&config.data_dir)?;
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
        let local_addr = local_connect_addr(addr);
        let base_url = format!("http://{local_addr}");

        // Require a session token on `/api/*` whenever exposed beyond loopback.
        let api_token = if addr.ip().is_loopback() {
            None
        } else {
            Some(new_env_ref().to_string())
        };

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
            cache: Arc::new(tokio::sync::Mutex::new(StateCache::default())),
            api_token,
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

    /// Connectable local HTTP URL of the running app and mounted Ironflow X door.
    pub fn url(&self) -> String {
        format!("http://{}", local_connect_addr(self.addr))
    }

    /// Local browser URL, including `?token=...` when LAN auth is active.
    pub fn ui_url(&self) -> String {
        match &self.web_state.api_token {
            Some(token) => format!("{}/?token={token}", self.url()),
            None => self.url(),
        }
    }

    /// Session token required on `X-Coffee-Token` for `/api/*`, present on non-loopback binds.
    pub fn api_token(&self) -> Option<&str> {
        self.web_state.api_token.as_deref()
    }

    /// LAN browser URL when bound to an unspecified address (`0.0.0.0` / `::`) and a LAN IP exists.
    pub fn network_url(&self) -> Option<String> {
        if !self.addr.ip().is_unspecified() {
            return None;
        }
        let ip = lan_ipv4()?;
        let base = format!("http://{ip}:{}", self.addr.port());
        Some(match &self.web_state.api_token {
            Some(token) => format!("{base}/?token={token}"),
            None => base,
        })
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

/// Creates the app's data directory with mode `0700` on Unix and refuses symlinks.
fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_dir() {
        return Err(io::Error::new(
            IoErrorKind::InvalidInput,
            "data_dir must be a real directory, not a symlink",
        ));
    }
    Ok(())
}

/// Reads the persisted seed or creates and syncs a new mode-0600 seed before first engine open.
/// Refuses symlinked or group/world-readable seed files on Unix.
fn load_or_create_seed(path: &Path) -> io::Result<Secret> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("seed path has no parent directory"))?;
    if fs::symlink_metadata(path).is_err() {
        // Unique suffix prevents a crashed start from wedging future starts with the same PID.
        let unique = new_env_ref();
        let temp = dir.join(format!("seed.{}.{unique}.tmp", std::process::id()));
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

    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            IoErrorKind::PermissionDenied,
            "seed path must be a regular file, not a symlink",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                IoErrorKind::PermissionDenied,
                "seed file must not be accessible by group or others (expected mode 0600)",
            ));
        }
    }

    Ok(Secret::new(fs::read_to_string(path)?))
}
