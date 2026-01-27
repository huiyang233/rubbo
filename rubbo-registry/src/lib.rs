use async_trait::async_trait;
use rubbo_core::{Url, Result};
use futures::Stream;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryConfig {
    #[cfg(feature = "nacos")]
    Nacos(String),
    Zookeeper(String),
}

#[derive(Debug, Clone)]
pub enum InstanceChange {
    Upsert { url: Url },
    Remove { url: Url },
}

#[async_trait]
pub trait Registry: Send + Sync {
    async fn register(&self, url: Url) -> Result<()>;
    async fn unregister(&self, url: Url) -> Result<()>;
    async fn subscribe(&self, url: Url) -> Result<Box<dyn Stream<Item = InstanceChange> + Send + Unpin>>;
    async fn unsubscribe(&self, url: Url) -> Result<()>;
}

#[cfg(feature = "nacos")]
pub mod nacos;
pub mod zookeeper;

#[cfg(feature = "nacos")]
pub use nacos::NacosRegistry;
pub use zookeeper::ZookeeperRegistry;
