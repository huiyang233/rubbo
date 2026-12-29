use async_trait::async_trait;
use bytes::Bytes;
use rubbo_cluster::{
    ClusterInvoker, ClusterStrategy, ConsistentHashLoadBalance, Directory, Filter, FilterChain,
    LeastActiveLoadBalance, LoadBalance, RoundRobinLoadBalance,
};
use rubbo_core::{Error, Invoker, Request, Response, Result, Url};
use std::collections::HashSet;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct MockInvoker {
    url: Url,
    active: AtomicUsize,
    fail_times: AtomicUsize,
}

impl MockInvoker {
    fn new(port: u16, active: usize, fail_times: usize) -> Self {
        Self {
            url: Url::new("tri", "127.0.0.1", port),
            active: AtomicUsize::new(active),
            fail_times: AtomicUsize::new(fail_times),
        }
    }
}

#[async_trait]
impl Invoker for MockInvoker {
    async fn invoke(&self, _req: Request) -> Result<Response> {
        let rem = self.fail_times.load(Ordering::SeqCst);
        if rem > 0 {
            self.fail_times.fetch_sub(1, Ordering::SeqCst);
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "simulated network failure",
            )));
        }
        let mut resp = Response::ok(format!("port:{}", self.url.port));
        resp.context = _req.context;
        Ok(resp)
    }

    fn url(&self) -> &Url {
        &self.url
    }

    fn active_count(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }
}

struct MockDirectory {
    invokers: Vec<Arc<dyn Invoker>>,
    url: Url,
}

#[async_trait]
impl Directory for MockDirectory {
    async fn list(&self, _req: &Request) -> Result<Vec<Arc<dyn Invoker>>> {
        Ok(self.invokers.clone())
    }
    fn url(&self) -> &Url {
        &self.url
    }
}

struct TagFilter(&'static str);

#[async_trait]
impl Filter for TagFilter {
    async fn invoke(&self, invoker: Arc<dyn Invoker>, mut req: Request) -> Result<Response> {
        let trace = req
            .context
            .attachments
            .entry("order".to_string())
            .or_default();
        if !trace.is_empty() {
            trace.push(',');
        }
        trace.push_str(self.0);
        invoker.invoke(req).await
    }
}

#[tokio::test]
async fn test_least_active_selects_lowest_active() {
    let inv1: Arc<dyn Invoker> = Arc::new(MockInvoker::new(5001, 10, 0));
    let inv2: Arc<dyn Invoker> = Arc::new(MockInvoker::new(5002, 1, 0));
    let inv3: Arc<dyn Invoker> = Arc::new(MockInvoker::new(5003, 5, 0));
    let lb = LeastActiveLoadBalance;
    let url = Url::new("tri", "127.0.0.1", 0);
    let req = Request::new("ping".to_string());

    for _ in 0..20 {
        let chosen = lb.select(&[inv1.clone(), inv2.clone(), inv3.clone()], &url, &req).unwrap();
        assert_eq!(chosen.url().port, 5002);
    }
}

#[test]
fn test_consistent_hash_distributes_and_is_deterministic() {
    let invokers: Vec<Arc<dyn Invoker>> = (5001..=5005)
        .map(|p| Arc::new(MockInvoker::new(p, 0, 0)) as Arc<dyn Invoker>)
        .collect();
    let lb = ConsistentHashLoadBalance::default();
    let url = Url::new("tri", "127.0.0.1", 0);

    let mut chosen_ports = HashSet::new();
    for i in 0..100 {
        let mut req = Request::new("getUser".to_string());
        req.service_name = "com.example.UserService".to_string();
        req.args = vec![Bytes::from(format!("user-{}", i))];

        let first = lb.select(&invokers, &url, &req).unwrap().url().port;
        let second = lb.select(&invokers, &url, &req).unwrap().url().port;
        assert_eq!(first, second, "ConsistentHash must be deterministic for same args");
        chosen_ports.insert(first);
    }
    assert!(chosen_ports.len() >= 3, "Expected distribution across multiple nodes, got {:?}", chosen_ports);
}

#[tokio::test]
async fn test_cluster_failover_and_no_provider() {
    let url = Url::new("tri", "127.0.0.1", 0);

    // Empty directory returns Err(Error::NoProvider)
    let empty_dir = Arc::new(MockDirectory {
        invokers: vec![],
        url: url.clone(),
    });
    let cluster = ClusterInvoker::new(empty_dir, Arc::new(RoundRobinLoadBalance::new()), url.clone());
    let err = cluster.invoke(Request::new("foo".to_string())).await.unwrap_err();
    assert!(matches!(err, Error::NoProvider(_)));

    // Failover retries on another provider when first fails
    let failing: Arc<dyn Invoker> = Arc::new(MockInvoker::new(5001, 0, 5));
    let healthy: Arc<dyn Invoker> = Arc::new(MockInvoker::new(5002, 0, 0));
    let dir = Arc::new(MockDirectory {
        invokers: vec![failing, healthy],
        url: url.clone(),
    });
    let cluster = ClusterInvoker::new(dir, Arc::new(RoundRobinLoadBalance::new()), url)
        .with_strategy(ClusterStrategy::Failover { retries: 2 });

    let resp = cluster.invoke(Request::new("foo".to_string())).await.unwrap();
    assert_eq!(resp.value.unwrap().as_ref(), b"port:5002");
}

#[tokio::test]
async fn test_precompiled_filter_chain_order() {
    let base: Arc<dyn Invoker> = Arc::new(MockInvoker::new(5001, 0, 0));
    let mut chain = FilterChain::new(base);
    chain.add_filter(Arc::new(TagFilter("first")));
    chain.add_filter(Arc::new(TagFilter("second")));

    let resp = chain.invoke(Request::new("ping".to_string())).await.unwrap();
    assert_eq!(resp.context.attachments.get("order").map(|s| s.as_str()), Some("first,second"));
}
