use rubbo_core::{Invoker, Request, Url};
use std::sync::Arc;
use rand::Rng;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

pub trait LoadBalance: Send + Sync {
    fn select(&self, invokers: &[Arc<Box<dyn Invoker>>], url: &Url, req: &Request) -> Option<Arc<Box<dyn Invoker>>>;
}

pub struct RandomLoadBalance;

impl LoadBalance for RandomLoadBalance {
    fn select(&self, invokers: &[Arc<Box<dyn Invoker>>], _url: &Url, _req: &Request) -> Option<Arc<Box<dyn Invoker>>> {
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
    fn select(&self, invokers: &[Arc<Box<dyn Invoker>>], _url: &Url, _req: &Request) -> Option<Arc<Box<dyn Invoker>>> {
        if invokers.is_empty() {
            return None;
        }
        let current = self.index.fetch_add(1, Ordering::Relaxed);
        let index = current % invokers.len();
        Some(invokers[index].clone())
    }
}

// Mocking LeastActive for now as we don't track active calls in Invoker yet
pub struct LeastActiveLoadBalance;

impl LoadBalance for LeastActiveLoadBalance {
    fn select(&self, invokers: &[Arc<Box<dyn Invoker>>], _url: &Url, _req: &Request) -> Option<Arc<Box<dyn Invoker>>> {
         // Simple fallback to Random for now until active count is implemented
         if invokers.is_empty() {
            return None;
        }
        let mut rng = rand::thread_rng();
        let index = rng.gen_range(0..invokers.len());
        Some(invokers[index].clone())
    }
}

pub struct ConsistentHashLoadBalance;

impl LoadBalance for ConsistentHashLoadBalance {
    fn select(&self, invokers: &[Arc<Box<dyn Invoker>>], _url: &Url, req: &Request) -> Option<Arc<Box<dyn Invoker>>> {
        if invokers.is_empty() {
            return None;
        }
        
        // Simple hash based on service + method + args (first arg)
        // In production, this should use consistent hashing ring
        let mut hasher = DefaultHasher::new();
        req.service_name.hash(&mut hasher);
        req.method_name.hash(&mut hasher);
        // Hash arguments if possible, or just use random fallback if args are not easily hashable without parsing
        // For simplicity, just use invokers.len() mod hash
        
        let hash = hasher.finish();
        let index = (hash as usize) % invokers.len();
        Some(invokers[index].clone())
    }
}
