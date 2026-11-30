//! Ironflow X foundation crates in one dependency: what an app uses. The engine's own crates
//! (`ironflowx-store`, `ironflowx-authz`, `ironflowx-events`, `ironflowx-execution`) stay
//! published, outside it.
//!
//! Opt in to `client` for the proto client over HTTP, or `client-tls` for HTTPS as well.
//! Both features are off by default. The proto client and the engine implement `proto::Operations`.

pub use ironflowx_cell as cell;
pub use ironflowx_core as core;
pub use ironflowx_operations as operations;
/// The operations interface and its request and answer types.
pub mod proto {
    pub use ironflowx_proto::*;
}
