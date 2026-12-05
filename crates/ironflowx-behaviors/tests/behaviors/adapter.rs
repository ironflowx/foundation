//! What the steps of `events.feature` and `tenancy.feature` call: an engine in the test's process,
//! or the proto client against an `ironflowx-doors` router over one, served on a loopback socket.

use std::path::Path;
use std::sync::Arc;

use cucumber::gherkin::Scenario;
use ironflowx_cell::HostClock;
use ironflowx_core::{Clock, Timestamp};
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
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

/// Whether a scenario runs: one with the tag, if there is one, and through the door, not one
/// tagged `@local`.
pub fn selected(scenario: &Scenario, remote: bool) -> bool {
    let has = |name: &str| scenario.tags.iter().any(|t| t == name);
    tag().is_none_or(|tag| has(&tag)) && !(remote && has("local"))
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
    slot: Arc<Slot<Engine, Open>>,
    engine: Arc<Engine>,
    server: JoinHandle<()>,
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
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let remote = Remote {
            client: Client::new(&format!("http://{addr}")).unwrap(),
            slot,
            engine,
            server,
        };
        (Self::Door(Box::new(remote)), key.expose().to_owned())
    }

    /// The engine the test holds, under either adapter: what calls no door reaches, as
    /// `fire_due`.
    pub fn engine(&self) -> &Engine {
        match self {
            Self::Engine(engine) => engine,
            Self::Door(remote) => &remote.engine,
        }
    }

    /// `close`, not a drop, of an engine: dropping joins the writer thread on the runtime.
    pub async fn close(self) {
        match self {
            Self::Engine(engine) => engine.close().await,
            Self::Door(remote) => {
                let Remote {
                    client,
                    slot,
                    engine,
                    server,
                } = *remote;
                drop(client);
                server.abort();
                // The slot lets go of its engine; no call is in flight once a scenario ends.
                slot.close();
                let engine = Arc::try_unwrap(engine)
                    .ok()
                    .expect("only the test holds the engine");
                engine.close().await;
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
