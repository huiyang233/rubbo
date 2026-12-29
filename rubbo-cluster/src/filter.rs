use async_trait::async_trait;
use rubbo_core::{Invoker, Request, Response, Result, Url};
use std::sync::Arc;
use tracing::{info, info_span, Instrument};
use std::time::Instant;

#[async_trait]
pub trait Filter: Send + Sync {
    async fn invoke(&self, invoker: Arc<dyn Invoker>, req: Request) -> Result<Response>;
}

/// Pre-compiled filter chain. Filters are composed once when added,
/// avoiding per-request heap allocations and URL cloning on the hot path.
pub struct FilterChain {
    filters: Vec<Arc<dyn Filter>>,
    base_invoker: Arc<dyn Invoker>,
    compiled: Arc<dyn Invoker>,
}

impl FilterChain {
    pub fn new(invoker: Arc<dyn Invoker>) -> Self {
        Self {
            filters: Vec::new(),
            compiled: invoker.clone(),
            base_invoker: invoker,
        }
    }

    pub fn add_filter(&mut self, filter: Arc<dyn Filter>) {
        self.filters.push(filter);
        self.rebuild();
    }

    fn rebuild(&mut self) {
        let mut current = self.base_invoker.clone();
        for filter in self.filters.iter().rev() {
            current = Arc::new(FilterInvoker {
                filter: filter.clone(),
                next: current,
            });
        }
        self.compiled = current;
    }

    #[inline]
    pub async fn invoke(&self, req: Request) -> Result<Response> {
        self.compiled.invoke(req).await
    }
}

struct FilterInvoker {
    filter: Arc<dyn Filter>,
    next: Arc<dyn Invoker>,
}

#[async_trait]
impl Invoker for FilterInvoker {
    async fn invoke(&self, req: Request) -> Result<Response> {
        self.filter.invoke(self.next.clone(), req).await
    }

    fn url(&self) -> &Url {
        self.next.url()
    }

    fn active_count(&self) -> usize {
        self.next.active_count()
    }
}

#[async_trait]
impl Invoker for FilterChain {
    async fn invoke(&self, req: Request) -> Result<Response> {
        self.compiled.invoke(req).await
    }

    fn url(&self) -> &Url {
        self.base_invoker.url()
    }

    fn active_count(&self) -> usize {
        self.base_invoker.active_count()
    }
}

// --- Implementations ---

/// Propagates `trace_id` (and W3C `traceparent`) across RPC boundaries and Tokio task-locals,
/// independent of access logging.
pub struct TraceFilter;

#[async_trait]
impl Filter for TraceFilter {
    async fn invoke(&self, invoker: Arc<dyn Invoker>, mut req: Request) -> Result<Response> {
        let trace_id = if let Some(tid) = req.context.attachments.get("trace_id") {
            tid.clone()
        } else if let Some(tp) = req.context.attachments.get("traceparent")
            && let Some(parsed) = rubbo_core::context::parse_traceparent(tp)
        {
            parsed
        } else {
            rubbo_core::context::current_trace_id()
                .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string())
        };

        req.context
            .attachments
            .insert("trace_id".to_string(), trace_id.clone());

        if !req.context.attachments.contains_key("traceparent")
            && let Some(tp) = rubbo_core::context::format_traceparent(&trace_id)
        {
            req.context.attachments.insert("traceparent".to_string(), tp);
        }

        let span = info_span!(
            "rpc_call",
            trace_id = %trace_id,
            service = %req.service_name,
            method = %req.method_name
        );

        rubbo_core::context::with_trace_id(
            trace_id,
            async move { invoker.invoke(req).await }.instrument(span),
        )
        .await
    }
}

/// Logs RPC request/response metadata and latency.
/// Decoupled from `TraceFilter` so disabling access logs does not break trace propagation.
pub struct AccessLogFilter;

#[async_trait]
impl Filter for AccessLogFilter {
    async fn invoke(&self, invoker: Arc<dyn Invoker>, req: Request) -> Result<Response> {
        let start = Instant::now();
        info!(
            "Request: service={}, method={}, args_len={}",
            req.service_name,
            req.method_name,
            req.args.len()
        );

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
    }
}
