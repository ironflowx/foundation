//! Coffee Shop visual example for Ironflow X 0.4 runs.
//!
//! Opens an embedded [`ironflowx::operations::Engine`], registers the `fulfill-order` workflow
//! through [`Engine::embedder_call`], mounts the HTTP door and Web UI via `ironflowx_host::serve`,
//! and runs an in-process barista worker through [`ironflowx::proto::Client`].

#![forbid(unsafe_code)]

pub mod web;
pub mod workflow;

use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind as IoErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ironflowx::cell::{HostClock, new_env_ref};
use ironflowx::core::Secret;
use ironflowx::operations::{Engine, SeedState, generate_seed};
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
    /// Default listen address: loopback-only so LAN exposure is always explicit.
    pub const DEFAULT_LISTEN_ADDR: SocketAddr =
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000);

    /// Default interactive configuration using a per-user state directory.
    pub fn interactive() -> io::Result<Self> {
        Ok(Self::with_data_dir(default_data_dir()?))
    }

    /// Interactive defaults with an explicit data directory.
    pub fn with_data_dir(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            listen_addr: Self::DEFAULT_LISTEN_ADDR,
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
/// Fails rather than falling back to a shared world-writable temp directory.
pub fn default_data_dir() -> io::Result<PathBuf> {
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(state_home).join("ironflowx-coffee-shop"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("ironflowx-coffee-shop"));
    }
    Err(io::Error::new(
        IoErrorKind::NotFound,
        "neither XDG_STATE_HOME nor HOME is set; pass --data-dir to choose a private directory",
    ))
}

/// Deletes `data_dir` only after acquiring the external instance lock so a live server cannot
/// have its ledger removed underneath it.
pub fn reset_data_dir(data_dir: &Path) -> io::Result<()> {
    let _lock = acquire_instance_lock(data_dir)?;
    if data_dir.exists() {
        fs::remove_dir_all(data_dir)?;
    }
    Ok(())
}

/// Running Coffee Shop instance (embedded engine, HTTP door, Web UI, and worker manager).
pub struct CoffeeShop {
    addr: SocketAddr,
    web_state: WebState,
    serve_handle: ServeHandle,
    _instance_lock: File,
}

impl CoffeeShop {
    /// Opens or bootstraps the engine, registers `fulfill-order`, starts `ironflowx_host::serve`,
    /// and optionally starts the in-process barista worker.
    pub async fn start(config: Config) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let instance_lock = acquire_instance_lock(&config.data_dir)?;
        ensure_private_dir(&config.data_dir)?;
        let seed_path = config.data_dir.join("seed");
        let engine_dir = config.data_dir.join("engine");
        let key = load_or_create_seed(&config.data_dir, &seed_path)?;

        let opened = Engine::open(&engine_dir, HostClock, Some(&key)).await?;
        if opened.seed == Some(SeedState::Revoked) {
            opened.engine.close().await;
            return Err(
                "persisted seed key has been revoked; pass --reset or use a fresh --data-dir"
                    .into(),
            );
        }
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
            _instance_lock: instance_lock,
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
        let res = self.serve_handle.close().await;
        drop(self._instance_lock);
        res
    }
}

/// Acquires a non-blocking exclusive sibling lock file outside `data_dir` to serialize startup
/// and `--reset`.
fn acquire_instance_lock(data_dir: &Path) -> io::Result<File> {
    let normalized = if data_dir.is_absolute() {
        data_dir.to_path_buf()
    } else {
        std::env::current_dir()?.join(data_dir)
    };
    let parent = normalized
        .parent()
        .ok_or_else(|| io::Error::other("data_dir must have a parent directory for locking"))?;
    let name = normalized
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("data_dir must have a valid directory name"))?;

    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(parent)?;

    let lock_path = parent.join(format!(".{name}.lock"));
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let lock_file = opts.open(&lock_path)?;
    match lock_file.try_lock() {
        Ok(()) => Ok(lock_file),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(
            IoErrorKind::WouldBlock,
            format!(
                "another coffee-shop instance is already using {}",
                data_dir.display()
            ),
        )),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

/// Creates `path` with mode `0700` on Unix and validates that existing directories are real
/// directories not accessible to group or others.
fn ensure_private_dir(path: &Path) -> io::Result<()> {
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                IoErrorKind::PermissionDenied,
                "data directory must not be accessible by group or others (expected mode 0700)",
            ));
        }
    }
    Ok(())
}

/// Reads the persisted seed or creates and syncs a new mode-0600 seed before first engine open.
/// Validates the opened descriptor against symlink swaps, owner mismatch, and loose permissions.
fn load_or_create_seed(data_dir: &Path, path: &Path) -> io::Result<Secret> {
    if fs::symlink_metadata(path).is_err() {
        // Unique suffix prevents a crashed start from wedging future starts with the same PID.
        let unique = new_env_ref();
        let temp = data_dir.join(format!("seed.{}.{unique}.tmp", std::process::id()));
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
        File::open(data_dir)?.sync_all()?;
    }

    let path_meta = fs::symlink_metadata(path)?;
    if !path_meta.file_type().is_file() {
        return Err(io::Error::new(
            IoErrorKind::PermissionDenied,
            "seed path must be a regular file, not a symlink",
        ));
    }

    let mut file = File::open(path)?;
    let fd_meta = file.metadata()?;
    if !fd_meta.is_file() {
        return Err(io::Error::new(
            IoErrorKind::PermissionDenied,
            "seed descriptor must be a regular file",
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if path_meta.dev() != fd_meta.dev() || path_meta.ino() != fd_meta.ino() {
            return Err(io::Error::new(
                IoErrorKind::PermissionDenied,
                "seed file changed while opening",
            ));
        }
        let dir_meta = fs::symlink_metadata(data_dir)?;
        if fd_meta.uid() != dir_meta.uid() {
            return Err(io::Error::new(
                IoErrorKind::PermissionDenied,
                "seed file owner does not match data directory owner",
            ));
        }
        if fd_meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                IoErrorKind::PermissionDenied,
                "seed file must not be accessible by group or others (expected mode 0600)",
            ));
        }
    }

    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok(Secret::new(contents))
}
