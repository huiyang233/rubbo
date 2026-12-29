use async_trait::async_trait;
use rubbo_core::{Invoker, Request, Response, Result, Url};
use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use rand::Rng;

pub trait LoadBalance: Send + Sync {
    fn select(&self, invokers: &[Arc<dyn Invoker>], url: &Url, req: &Request) -> Option<Arc<dyn Invoker>>;
}

/// Wrapper that tracks active in-flight calls for an Invoker (RAII drop guard).
pub struct ActiveCountingInvoker {
    inner: Arc<dyn Invoker>,
    active: Arc<AtomicUsize>,
}

impl ActiveCountingInvoker {
    pub fn new(inner: Arc<dyn Invoker>) -> Self {
        Self {
            inner,
            active: Arc::new(AtomicUsize::new(0)),
        }
    }
}

struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[async_trait]
impl Invoker for ActiveCountingInvoker {
    async fn invoke(&self, req: Request) -> Result<Response> {
        self.active.fetch_add(1, Ordering::Relaxed);
        let _guard = ActiveGuard(self.active.clone());
        self.inner.invoke(req).await
    }

    fn url(&self) -> &Url {
        self.inner.url()
    }

    fn active_count(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }
}

pub struct RandomLoadBalance;

impl LoadBalance for RandomLoadBalance {
    fn select(&self, invokers: &[Arc<dyn Invoker>], _url: &Url, _req: &Request) -> Option<Arc<dyn Invoker>> {
        if invokers.is_empty() {
            return None;
        }
        let mut rng = rand::thread_rng();
        let index = rng.gen_range(0..invokers.len());
        Some(invokers[index].clone())
    }
}

pub struct RoundRobinLoadBalance {
    index: AtomicUsize,
}

impl Default for RoundRobinLoadBalance {
    fn default() -> Self {
        Self::new()
    }
}

impl RoundRobinLoadBalance {
    pub fn new() -> Self {
        Self {
            index: AtomicUsize::new(0),
        }
    }
}

impl LoadBalance for RoundRobinLoadBalance {
    fn select(&self, invokers: &[Arc<dyn Invoker>], _url: &Url, _req: &Request) -> Option<Arc<dyn Invoker>> {
        if invokers.is_empty() {
            return None;
        }
        let current = self.index.fetch_add(1, Ordering::Relaxed);
        let index = current % invokers.len();
        Some(invokers[index].clone())
    }
}

/// Selects the invoker with the fewest active in-flight calls; breaks ties randomly.
pub struct LeastActiveLoadBalance;

impl LoadBalance for LeastActiveLoadBalance {
    fn select(&self, invokers: &[Arc<dyn Invoker>], _url: &Url, _req: &Request) -> Option<Arc<dyn Invoker>> {
        if invokers.is_empty() {
            return None;
        }

        let mut min_active = usize::MAX;
        let mut candidates = Vec::with_capacity(invokers.len());

        for (idx, invoker) in invokers.iter().enumerate() {
            let active = invoker.active_count();
            if active < min_active {
                min_active = active;
                candidates.clear();
                candidates.push(idx);
            } else if active == min_active {
                candidates.push(idx);
            }
        }

        let chosen = if candidates.len() == 1 {
            candidates[0]
        } else {
            let mut rng = rand::thread_rng();
            candidates[rng.gen_range(0..candidates.len())]
        };

        Some(invokers[chosen].clone())
    }
}

/// Consistent hashing load balancer with virtual nodes, hashing service + method + arguments.
pub struct ConsistentHashLoadBalance {
    virtual_nodes: usize,
}

impl Default for ConsistentHashLoadBalance {
    fn default() -> Self {
        Self { virtual_nodes: 160 }
    }
}

impl ConsistentHashLoadBalance {
    pub fn new(virtual_nodes: usize) -> Self {
        Self {
            virtual_nodes: virtual_nodes.max(1),
        }
    }

    fn hash_key(key: &[u8]) -> u64 {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        hasher.finish()
    }
}

impl LoadBalance for ConsistentHashLoadBalance {
    fn select(&self, invokers: &[Arc<dyn Invoker>], _url: &Url, req: &Request) -> Option<Arc<dyn Invoker>> {
        if invokers.is_empty() {
            return None;
        }
        if invokers.len() == 1 {
            return Some(invokers[0].clone());
        }

        // Build virtual node ring
        let mut ring: BTreeMap<u64, usize> = BTreeMap::new();
        for (idx, invoker) in invokers.iter().enumerate() {
            let addr = format!("{}:{}", invoker.url().host, invoker.url().port);
            for vn in 0..self.virtual_nodes {
                let mut hasher = DefaultHasher::new();
                addr.hash(&mut hasher);
                vn.hash(&mut hasher);
                ring.insert(hasher.finish(), idx);
            }
        }

        // Hash request key: service + method + args
        let mut req_hasher = DefaultHasher::new();
        req.service_name.hash(&mut req_hasher);
        req.method_name.hash(&mut req_hasher);
        for arg in &req.args {
            Self::hash_key(arg).hash(&mut req_hasher);
        }
        let target = req_hasher.finish();

        // Find first virtual node >= target, wrapping around to the first node
        let chosen_idx = ring
            .range(target..)
            .next()
            .or_else(|| ring.iter().next())
            .map(|(_, &idx)| idx)
            .unwrap_or(0);

        Some(invokers[chosen_idx].clone())
    }
}
