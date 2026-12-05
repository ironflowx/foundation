//! What the steps of `events.feature` and `tenancy.feature` call: an engine in the test's process,
//! or the proto client against an `ironflowx-doors` router over one, served on a loopback socket.
//! TMR-038 alone, through the door, serves its engine with `ironflowx-host`, timer driver and all.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cucumber::gherkin::Scenario;
use ironflowx_cell::HostClock;
use ironflowx_core::{Clock, Timestamp};
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
use ironflowx_host::{Mounts, ServeHandle, serve};
use ironflowx_operations::Engine;
use ironflowx_proto::*;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// How many scenarios run at once through the door, each with an engine and a door of its own.
pub const SERVED: usize = 8;

/// The tag `BEHAVIORS_TAG` names (`@EXE-006`), without its `@`: the run takes only scenarios
/// that carry it, and `ci/stable.sh` runs one scenario so. Empty or unset, every scenario runs.
pub fn tag() -> Option<String> {
    let tag = std::env::var("BEHAVIORS_TAG").ok()?;
    let tag = tag.trim_start_matches('@');
    (!tag.is_empty()).then(|| tag.to_owned())
}

/// Whether a scenario runs: one with the tag, if there is one; through the door, not one tagged
/// `@local`; on the engine, not one tagged `@door:http`, which needs a served engine.
pub fn selected(scenario: &Scenario, remote: bool) -> bool {
    let has = |name: &str| scenario.tags.iter().any(|t| t == name);
    let adapter = if remote { "local" } else { "door:http" };
    tag().is_none_or(|tag| has(&tag)) && !has(adapter)
}

pub trait Served {
    fn set_remote(&mut self, remote: bool);
    fn take_ops(&mut self) -> Option<Adapter>;
}

pub enum Adapter {
    Engine(Engine),
    Door(Box<Remote>),
}

pub struct Remote {
    client: Client,
    server: Server,
}

/// What serves the door's engine.
enum Server {
    /// A bare router over the engine the test holds: no driver, so the test fires.
    Door {
        slot: Arc<Slot<Engine, Open>>,
        engine: Arc<Engine>,
        task: JoinHandle<()>,
    },
    /// `ironflowx-host`, which owns the engine and runs its timer driver.
    Host(ServeHandle),
}

/// The door's `/ready`, which no step asks.
pub struct Open;

impl Readiness for Open {
    async fn ready(&self) -> Result<(), WaitingOn> {
        Ok(())
    }
}

impl Adapter {
    /// Opens a fresh engine on `data_dir`, on the machine's clock as a host's is, and serves it
    /// through the door: the adapter, and the bootstrap key.
    pub async fn served(data_dir: &Path) -> (Self, String) {
        Self::served_on(data_dir, HostClock).await
    }

    /// As [`Self::served`], on `clock`.
    pub async fn served_on(
        data_dir: &Path,
        clock: impl Clock + Clone + Send + Sync + 'static,
    ) -> (Self, String) {
        let opened = Engine::open(data_dir, clock, None).await.unwrap();
        let key = opened.minted.expect("a fresh engine mints a key");
        let engine = Arc::new(opened.engine);
        let slot = Arc::new(Slot::starting());
        slot.open(engine.clone(), Open);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(slot.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let remote = Remote {
            client: Client::new(&format!("http://{addr}")).unwrap(),
            server: Server::Door { slot, engine, task },
        };
        (Self::Door(Box::new(remote)), key.expose().to_owned())
    }

    /// Opens a fresh engine on `data_dir`, on the machine's clock, and serves it as a host does,
    /// with `ironflowx-host`'s `serve` and so its timer driver: the adapter, and the bootstrap key.
    pub async fn hosted(data_dir: &Path) -> (Self, String) {
        let opened = Engine::open(data_dir, HostClock, None).await.unwrap();
        let key = opened.minted.expect("a fresh engine mints a key");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let drain = Duration::from_secs(5);
        let handle = serve(
            opened.engine,
            listener,
            axum::Router::new(),
            Mounts::default(),
            drain,
        )
        .unwrap();
        let remote = Remote {
            client: Client::new(&format!("http://{addr}")).unwrap(),
            server: Server::Host(handle),
        };
        (Self::Door(Box::new(remote)), key.expose().to_owned())
    }

    /// The engine the test holds, under either adapter: what calls no door reaches, as
    /// `fire_due`. A hosted engine is the host's: its driver fires.
    pub fn engine(&self) -> &Engine {
        match self {
            Self::Engine(engine) => engine,
            Self::Door(remote) => match &remote.server {
                Server::Door { engine, .. } => engine,
                Server::Host(_) => unreachable!("a hosted engine's driver fires its timers"),
            },
        }
    }

    /// `close`, not a drop, of an engine: dropping joins the writer thread on the runtime.
    pub async fn close(self) {
        match self {
            Self::Engine(engine) => engine.close().await,
            Self::Door(remote) => {
                let Remote { client, server } = *remote;
                drop(client);
                match server {
                    Server::Door { slot, engine, task } => {
                        task.abort();
                        // The slot lets go of its engine; no call is in flight once a scenario
                        // ends.
                        slot.close();
                        let engine = Arc::try_unwrap(engine)
                            .ok()
                            .expect("only the test holds the engine");
                        engine.close().await;
                    }
                    Server::Host(handle) => handle.close().await.unwrap(),
                }
            }
        }
    }
}

macro_rules! either {
    ($(
        $service:ident {
            $($method:ident $operation:ident: $request:ty | wire::$wire_request:ident
                => $response:ty | $wire_response:ident,
                scope $scope:ident, $effect:ident;)*
        }
    )*) => {
        impl Operations for Adapter {
            $($(
                async fn $method(&self, cx: &Call, req: $request) -> Result<$response, OpError> {
                    match self {
                        Self::Engine(engine) => engine.$method(cx, req).await,
                        Self::Door(remote) => remote.client.$method(cx, req).await,
                    }
                }
            )*)*
        }
    };
}

for_each_operation!(either);
