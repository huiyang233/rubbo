mod common;
mod provider;
mod consumer;

pub use rubbo_core::{
    context, Error, Invoker, RegistryUrl, Result, RpcProtocol, RubboReference, RubboService, Url,
};
pub use rubbo_core::protocol::kind::ProtocolKind as Protocol;
pub use rubbo_macro::{service, service_impl, reference};
pub use rubbo_serialization;
pub use rubbo_cluster as cluster;

pub use common::{Registry, Serialize};
pub use provider::ProviderBuilder;
pub use consumer::{ConsumerBuilder, Consumer};

/// Internal re-exports used by `rubbo-macro` generated code so users do not need
/// to declare internal crates in their own `Cargo.toml`.
#[doc(hidden)]
pub mod __private {
    pub use async_trait;
    pub use bytes;
    pub use rubbo_core;
    pub use rubbo_serialization;
    pub use tokio;
}
