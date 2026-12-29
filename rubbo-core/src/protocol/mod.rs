pub mod kind;

use std::sync::Arc;
use async_trait::async_trait;
use crate::error::Result;
use crate::rpc::Invoker;
use crate::url::Url;

/// Protocol trait - Entry point for remote communication
#[async_trait]
pub trait RpcProtocol: Send + Sync {
    type Invoker: Invoker;

    async fn export(&self, invoker: Arc<dyn Invoker>) -> Result<()>;

    /// Export a service with a shutdown watch receiver for graceful shutdown.
    async fn export_with_shutdown(
        &self,
        invoker: Arc<dyn Invoker>,
        _shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        self.export(invoker).await
    }

    async fn refer(&self, url: Url) -> Result<Arc<Self::Invoker>>;
}
