use async_trait::async_trait;
use rubbo_core::{Error, Invoker, Request, Response, Result, Url};
use std::sync::Arc;
use crate::loadbalance::LoadBalance;

/// Cluster fault-tolerance strategy
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClusterStrategy {
    /// Fail immediately on the first error (best for non-idempotent writes).
    Failfast,
    /// Retry up to `retries` times on transport/timeout errors, avoiding previously failed providers.
    Failover { retries: usize },
    /// Swallow system errors and return an empty Ok response.
    Failsafe,
}

impl Default for ClusterStrategy {
    fn default() -> Self {
        Self::Failover { retries: 2 }
    }
}

pub struct ClusterInvoker {
    directory: Arc<dyn Directory>,
    load_balance: Arc<dyn LoadBalance>,
    url: Url,
    strategy: ClusterStrategy,
}

impl ClusterInvoker {
    pub fn new(directory: Arc<dyn Directory>, load_balance: Arc<dyn LoadBalance>, url: Url) -> Self {
        Self {
            directory,
            load_balance,
            url,
            strategy: ClusterStrategy::default(),
        }
    }

    pub fn with_strategy(mut self, strategy: ClusterStrategy) -> Self {
        self.strategy = strategy;
        self
    }

    fn is_retryable(err: &Error) -> bool {
        matches!(err, Error::Io(_) | Error::Timeout(_) | Error::Rpc(_))
    }
}

#[async_trait]
impl Invoker for ClusterInvoker {
    async fn invoke(&self, req: Request) -> Result<Response> {
        let invokers = self.directory.list(&req).await?;
        if invokers.is_empty() {
            return Err(Error::NoProvider(req.service_name));
        }

        let max_attempts = match self.strategy {
            ClusterStrategy::Failfast | ClusterStrategy::Failsafe => 1,
            ClusterStrategy::Failover { retries } => retries.saturating_add(1),
        };

        let mut tried_urls: Vec<String> = Vec::new();
        let mut last_err: Option<Error> = None;

        for attempt in 0..max_attempts {
            // Prefer invokers that haven't been tried yet; fall back to all if exhausted
            let candidates: Vec<Arc<dyn Invoker>> = if tried_urls.is_empty() {
                invokers.clone()
            } else {
                let remaining: Vec<_> = invokers
                    .iter()
                    .filter(|inv| !tried_urls.iter().any(|u| u == &inv.url().to_string()))
                    .cloned()
                    .collect();
                if remaining.is_empty() {
                    invokers.clone()
                } else {
                    remaining
                }
            };

            let Some(selected) = self.load_balance.select(&candidates, &self.url, &req) else {
                return Err(Error::NoProvider(req.service_name));
            };

            let is_last = attempt + 1 >= max_attempts;
            let req_to_send = if is_last { req.clone() } else { req.clone() };
            let selected_url = selected.url().to_string();

            match selected.invoke(req_to_send).await {
                Ok(resp) => return Ok(resp),
                Err(e) => {
                    if matches!(self.strategy, ClusterStrategy::Failsafe) {
                        tracing::warn!(
                            "Failsafe cluster ignoring error for {}.{}: {}",
                            req.service_name,
                            req.method_name,
                            e
                        );
                        return Ok(Response {
                            value: None,
                            exception: None,
                            context: Default::default(),
                        });
                    }
                    if !is_last && Self::is_retryable(&e) {
                        tracing::warn!(
                            "Attempt {} failed on {} for {}.{}: {}, retrying...",
                            attempt + 1,
                            selected_url,
                            req.service_name,
                            req.method_name,
                            e
                        );
                        tried_urls.push(selected_url);
                        last_err = Some(e);
                        continue;
                    }
                    return Err(e);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| Error::NoProvider(req.service_name)))
    }

    fn url(&self) -> &Url {
        &self.url
    }
}

// Abstract Directory to fetch available invokers (e.g., from Registry)
#[async_trait]
pub trait Directory: Send + Sync {
    async fn list(&self, req: &Request) -> Result<Vec<Arc<dyn Invoker>>>;
    fn url(&self) -> &Url;
}
