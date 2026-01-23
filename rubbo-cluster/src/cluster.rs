use async_trait::async_trait;
use rubbo_core::{Invoker, Request, Response, Result, Url};
use std::sync::Arc;
use crate::loadbalance::LoadBalance;

pub struct ClusterInvoker {
    directory: Arc<Box<dyn Directory>>,
    load_balance: Arc<Box<dyn LoadBalance>>,
    url: Url,
}

impl ClusterInvoker {
    pub fn new(directory: Arc<Box<dyn Directory>>, load_balance: Arc<Box<dyn LoadBalance>>, url: Url) -> Self {
        Self {
            directory,
            load_balance,
            url,
        }
    }
}

#[async_trait]
impl Invoker for ClusterInvoker {
    async fn invoke(&self, req: Request) -> Result<Response> {
        let invokers = self.directory.list(&req).await?;
        if invokers.is_empty() {
            return Ok(Response::error(format!("No provider available for service {}", req.service_name)));
        }
        
        let selected_invoker = self.load_balance.select(&invokers, &self.url, &req);
        
        if let Some(invoker) = selected_invoker {
            invoker.invoke(req).await
        } else {
             Ok(Response::error(format!("Load balancer failed to select provider for service {}", req.service_name)))
        }
    }

    fn url(&self) -> &Url {
        &self.url
    }
}

// Abstract Directory to fetch available invokers (e.g., from Registry)
#[async_trait]
pub trait Directory: Send + Sync {
    async fn list(&self, req: &Request) -> Result<Vec<Arc<Box<dyn Invoker>>>>;
    fn url(&self) -> &Url;
}
