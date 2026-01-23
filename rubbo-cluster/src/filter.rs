use async_trait::async_trait;
use rubbo_core::{Invoker, Request, Response, Result, Url};
use std::sync::Arc;
use tracing::{info, info_span, Instrument};
use std::time::Instant;

#[async_trait]
pub trait Filter: Send + Sync {
    async fn invoke(&self, invoker: Arc<Box<dyn Invoker>>, req: Request) -> Result<Response>;
}

pub struct FilterChain {
    filters: Vec<Arc<Box<dyn Filter>>>,
    invoker: Arc<Box<dyn Invoker>>,
}

impl FilterChain {
    pub fn new(invoker: Arc<Box<dyn Invoker>>) -> Self {
        Self {
            filters: Vec::new(),
            invoker,
        }
    }

    pub fn add_filter(&mut self, filter: Box<dyn Filter>) {
        self.filters.push(Arc::new(filter));
    }

    pub async fn invoke(&self, req: Request) -> Result<Response> {
        let mut invoker = self.invoker.clone();
        
        // Wrap invoker with filters in reverse order
        for filter in self.filters.iter().rev() {
            let next_invoker = invoker.clone();
            let filter_clone = filter.clone();
            
            // Create a temporary invoker that calls the filter
            let filter_invoker = Box::new(FilterInvoker {
                filter: filter_clone,
                next: next_invoker,
                url: self.invoker.url().clone(),
            });
            invoker = Arc::new(filter_invoker as Box<dyn Invoker>);
        }
        
        invoker.invoke(req).await
    }
}

struct FilterInvoker {
    filter: Arc<Box<dyn Filter>>,
    next: Arc<Box<dyn Invoker>>,
    url: Url,
}

#[async_trait]
impl Invoker for FilterInvoker {
    async fn invoke(&self, req: Request) -> Result<Response> {
        self.filter.invoke(self.next.clone(), req).await
    }

    fn url(&self) -> &Url {
        &self.url
    }
}

#[async_trait]
impl Invoker for FilterChain {
    async fn invoke(&self, req: Request) -> Result<Response> {
        self.invoke(req).await
    }

    fn url(&self) -> &Url {
        self.invoker.url()
    }
}

// --- Implementations ---

pub struct AccessLogFilter;

#[async_trait]
impl Filter for AccessLogFilter {
    async fn invoke(&self, invoker: Arc<Box<dyn Invoker>>, mut req: Request) -> Result<Response> {
        let start = Instant::now();
        
        // Ensure Trace ID exists
        let trace_id = if let Some(tid) = req.context.attachments.get("trace_id") {
            tid.clone()
        } else {
            // Try to get from task local (propagation)
            rubbo_core::context::TRACE_ID.try_with(|tid| tid.clone())
                .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string())
        };
        
        // Put back into context for invoker to use
        req.context.attachments.insert("trace_id".to_string(), trace_id.clone());
            
        let span = info_span!("rpc_call", trace_id = %trace_id, service = %req.service_name, method = %req.method_name);
        
        // Scope the trace_id for downstream calls
        rubbo_core::context::TRACE_ID.scope(trace_id.clone(), async move {
            info!("Request: service={}, method={}, args_len={}", req.service_name, req.method_name, req.args.len());
            
            let res = invoker.invoke(req).await;
            
            let duration = start.elapsed();
            match &res {
                Ok(resp) => {
                    if resp.exception.is_some() {
                         info!("Response: Error, duration={:?}", duration);
                    } else {
                         info!("Response: OK, duration={:?}", duration);
                    }
                }
                Err(e) => {
                    info!("Response: System Error {}, duration={:?}", e, duration);
                }
            }
            res
        }.instrument(span)).await
    }
}
