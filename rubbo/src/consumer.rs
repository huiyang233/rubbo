use crate::common::{Registry, Serialize};
use arc_swap::ArcSwap;
use async_trait::async_trait;
use futures::StreamExt;
use rubbo_cluster::{
    AccessLogFilter, ActiveCountingInvoker, ClusterInvoker, ClusterStrategy, Directory, Filter,
    FilterChain, LoadBalance, RoundRobinLoadBalance, TraceFilter,
};
use rubbo_core::{
    Error, Invoker, ProtocolKind as Protocol, Request, Result, RpcProtocol, RubboReference, Url,
};
#[cfg(feature = "nacos")]
use rubbo_core::RegistryUrl;
#[cfg(feature = "nacos")]
use rubbo_registry::NacosRegistry;
use rubbo_registry::{InstanceChange, Registry as RegistryTrait, ZookeeperRegistry};
use rubbo_rpc::{DubboProtocol, TripleProtocol};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::watch;
use tracing::{debug, warn};

pub struct ServiceMetadata {
    interface_name: String,
    group: String,
    version: String,
}

#[cfg(feature = "nacos")]
fn parse_nacos_url(addr: &str) -> Result<RegistryUrl> {
    let has_scheme = addr.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    if has_scheme {
        RegistryUrl::parse(addr)
    } else {
        RegistryUrl::parse(&format!("nacos://{}", addr))
    }
}

fn parse_direct_host_port(direct_url: &str, default_port: u16) -> Result<(String, u16)> {
    let candidate = if direct_url.contains("://") {
        direct_url.to_string()
    } else {
        format!("tri://{}", direct_url)
    };
    let parsed = url::Url::parse(&candidate)
        .map_err(|e| Error::InvalidArgument(format!("Invalid direct URL '{}': {}", direct_url, e)))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| Error::InvalidArgument(format!("Direct URL missing host: {}", direct_url)))?
        .trim_matches(|c| c == '[' || c == ']')
        .to_string();
    let port = parsed.port().unwrap_or(default_port);
    Ok((host, port))
}

/// Negotiate a compatible serialization between a provider URL and the client's explicitly
/// configured serializations, following Dubbo 3 `prefer.serialization` priority order.
/// Returns `None` if there is no intersection.
pub(crate) fn negotiate_serialization(
    provider_url: &Url,
    client_allowed: &[String],
) -> Option<String> {
    let mut provider_list: Vec<&str> = Vec::new();
    if let Some(pref) = provider_url.get_param("prefer.serialization") {
        for s in pref.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if !provider_list.contains(&s) {
                provider_list.push(s);
            }
        }
    }
    if let Some(primary) = provider_url
        .get_param("serialization")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        && !provider_list.contains(&primary)
    {
        provider_list.push(primary);
    }

    for prov_ser in provider_list {
        if client_allowed.iter().any(|c| c == prov_ser) {
            return Some(prov_ser.to_string());
        }
    }
    None
}

pub struct ConsumerBuilder {
    application_name: Option<String>,
    registry_config: Option<Registry>,
    direct_url: Option<String>,
    serializations: Vec<String>,
    protocol: Option<Protocol>,
    load_balance: Option<Arc<dyn LoadBalance>>,
    cluster_strategy: ClusterStrategy,
    filters: Vec<Arc<dyn Filter>>,
    enable_access_log: bool,
    references: Vec<ServiceMetadata>,
}

impl Default for ConsumerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsumerBuilder {
    pub fn new() -> Self {
        Self {
            application_name: None,
            registry_config: None,
            direct_url: None,
            serializations: Vec::new(),
            protocol: None,
            load_balance: None,
            cluster_strategy: ClusterStrategy::default(),
            filters: Vec::new(),
            enable_access_log: true,
            references: Vec::new(),
        }
    }

    pub fn application(mut self, name: &str) -> Self {
        self.application_name = Some(name.to_string());
        self
    }

    pub fn registry(mut self, config: Registry) -> Self {
        self.registry_config = Some(config);
        self
    }

    pub fn url(mut self, url: &str, serialization: Option<&str>) -> Self {
        self.direct_url = Some(url.to_string());
        if let Some(s) = serialization {
            let trimmed = s.trim();
            if !trimmed.is_empty() && !self.serializations.iter().any(|x| x == trimmed) {
                self.serializations.push(trimmed.to_string());
            }
        }
        self
    }

    pub fn serialization(mut self, serialization: Serialize) -> Self {
        let name = serialization.as_str().to_string();
        if !self.serializations.contains(&name) {
            self.serializations.push(name);
        }
        self
    }

    /// Configure an ordered list of serializations the consumer is allowed to negotiate with providers.
    pub fn prefer_serialization<I>(mut self, serializations: I) -> Self
    where
        I: IntoIterator<Item = Serialize>,
    {
        for ser in serializations {
            let name = ser.as_str().to_string();
            if !self.serializations.contains(&name) {
                self.serializations.push(name);
            }
        }
        self
    }

    pub fn protocol(mut self, protocol: Protocol) -> Self {
        self.protocol = Some(protocol);
        self
    }

    pub fn load_balance<L: LoadBalance + 'static>(mut self, load_balance: L) -> Self {
        self.load_balance = Some(Arc::new(load_balance));
        self
    }

    pub fn cluster_strategy(mut self, strategy: ClusterStrategy) -> Self {
        self.cluster_strategy = strategy;
        self
    }

    pub fn filter<F: Filter + 'static>(mut self, filter: F) -> Self {
        self.filters.push(Arc::new(filter));
        self
    }

    /// Enable or disable the default `AccessLogFilter` (enabled by default).
    pub fn access_log(mut self, enabled: bool) -> Self {
        self.enable_access_log = enabled;
        self
    }

    pub fn reference<T: RubboReference + ?Sized>(mut self) -> Self {
        self.references.push(ServiceMetadata {
            interface_name: T::interface_name().to_string(),
            group: T::group().to_string(),
            version: T::version().to_string(),
        });
        self
    }

    pub async fn build(self) -> Result<Consumer> {
        if self.serializations.is_empty() {
            return Err(Error::InvalidArgument(
                "Consumer serialization must be explicitly configured via .serialization(...) or .prefer_serialization(...)".to_string(),
            ));
        }
        for ser in &self.serializations {
            if !rubbo_serialization::is_supported(ser) {
                return Err(Error::Serialization(format!(
                    "Configured serialization '{}' is not enabled in rubbo-serialization features",
                    ser
                )));
            }
        }

        let registry: Option<Arc<dyn RegistryTrait>> = match &self.registry_config {
            #[cfg(feature = "nacos")]
            Some(Registry::Nacos(addr)) => {
                let registry_url = parse_nacos_url(addr)?;
                let reg = NacosRegistry::new(&registry_url).map_err(|e| {
                    Error::Registry(format!("Failed to create Nacos registry: {}", e))
                })?;
                Some(Arc::new(reg) as Arc<dyn RegistryTrait>)
            }
            Some(Registry::Zookeeper(addr)) => {
                let addr = addr.strip_prefix("zookeeper://").unwrap_or(addr);
                let reg = ZookeeperRegistry::new(addr).map_err(|e| {
                    Error::Registry(format!("Failed to create Zookeeper registry: {}", e))
                })?;
                Some(Arc::new(reg) as Arc<dyn RegistryTrait>)
            }
            None => None,
        };

        let mut invokers = HashMap::new();
        let application_name = self
            .application_name
            .clone()
            .unwrap_or_else(|| "rubbo-consumer".to_string());
        let protocol_kind = self.protocol.unwrap_or(Protocol::Triple);
        if protocol_kind == Protocol::Dubbo && self.serializations.iter().any(|s| s == "protobuf") {
            return Err(Error::InvalidArgument(
                "Protobuf serialization is only supported with Protocol::Triple, not Protocol::Dubbo".to_string(),
            ));
        }

        for meta in self.references {
            let mut url = Url::new(protocol_kind.to_string().as_str(), "0.0.0.0", 0);
            url.path = meta.interface_name.clone();
            url.add_param("interface", &meta.interface_name);
            url.add_param("group", &meta.group);
            url.add_param("version", &meta.version);
            url.add_param("side", "consumer");
            url.add_param("application", &application_name);
            url.add_param("serialization", &self.serializations[0]);
            url.add_param("prefer.serialization", &self.serializations.join(","));

            let directory: Arc<dyn Directory> = if let Some(direct_url) = &self.direct_url {
                let default_port = match protocol_kind {
                    Protocol::Triple => 5051,
                    Protocol::Dubbo => 20880,
                    _ => 5051,
                };
                let (host, port) = parse_direct_host_port(direct_url, default_port)?;

                let mut provider_url = url.clone();
                provider_url.protocol = protocol_kind.clone();
                provider_url.host = host;
                provider_url.port = port;

                let raw_invoker: Arc<dyn Invoker> = match protocol_kind {
                    Protocol::Triple => TripleProtocol
                        .refer(provider_url.clone())
                        .await
                        .map_err(|e| Error::Protocol(format!("Triple refer error: {}", e)))?,
                    Protocol::Dubbo => DubboProtocol
                        .refer(provider_url.clone())
                        .await
                        .map_err(|e| Error::Protocol(format!("Dubbo refer error: {}", e)))?,
                    _ => {
                        return Err(Error::Protocol(format!(
                            "Unsupported protocol for direct connection: {:?}",
                            protocol_kind
                        )))
                    }
                };
                let invoker: Arc<dyn Invoker> = Arc::new(ActiveCountingInvoker::new(raw_invoker));

                Arc::new(StaticDirectory {
                    invokers: vec![invoker],
                    url: provider_url,
                })
            } else if let Some(reg) = &registry {
                let directory = RegistryDirectory::new(
                    url.clone(),
                    reg.clone(),
                    protocol_kind.clone(),
                    self.serializations.clone(),
                )
                .await?;

                let start = std::time::Instant::now();
                loop {
                    let list = directory.list_snapshot();
                    if !list.is_empty() {
                        debug!("Found {} compatible providers for {}", list.len(), meta.interface_name);
                        if let Some(invoker) = list.first()
                            && let Some(s) = invoker.url().get_param("serialization")
                        {
                            url.add_param("serialization", s);
                        }
                        break;
                    }
                    if start.elapsed() > std::time::Duration::from_secs(5) {
                        warn!(
                            "Timeout waiting for compatible providers for {} (client serializations: {:?}). Proceeding with empty directory.",
                            meta.interface_name,
                            self.serializations
                        );
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }

                Arc::new(directory)
            } else {
                return Err(Error::InvalidArgument(
                    "Neither registry nor direct url provided".to_string(),
                ));
            };

            let load_balance = self
                .load_balance
                .clone()
                .unwrap_or_else(|| Arc::new(RoundRobinLoadBalance::new()));

            let cluster_invoker = ClusterInvoker::new(directory, load_balance, url.clone())
                .with_strategy(self.cluster_strategy);

            let mut filter_chain = FilterChain::new(Arc::new(cluster_invoker));
            filter_chain.add_filter(Arc::new(TraceFilter));
            if self.enable_access_log {
                filter_chain.add_filter(Arc::new(AccessLogFilter));
            }
            for f in &self.filters {
                filter_chain.add_filter(f.clone());
            }

            let key = format!("{}:{}:{}", meta.interface_name, meta.group, meta.version);
            invokers.insert(key, Arc::new(filter_chain) as Arc<dyn Invoker>);
        }

        Ok(Consumer {
            application_name,
            registry,
            invokers,
        })
    }
}

pub struct Consumer {
    #[allow(dead_code)]
    application_name: String,
    #[allow(dead_code)]
    registry: Option<Arc<dyn RegistryTrait>>,
    invokers: HashMap<String, Arc<dyn Invoker>>,
}

impl Consumer {
    /// Synchronously obtain a typed service reference stub.
    pub fn get_reference<T: RubboReference + ?Sized>(&self) -> Result<Arc<T>> {
        let key = T::SERVICE_KEY;
        if let Some(invoker) = self.invokers.get(key) {
            Ok(T::create_stub(invoker.clone()))
        } else {
            Err(Error::NoProvider(format!(
                "Service {} not registered in Consumer. Did you forget .reference::<T>() on ConsumerBuilder?",
                T::interface_name()
            )))
        }
    }

    /// Obtain a typed service reference stub (async wrapper kept for backward compatibility).
    pub async fn reference<T: RubboReference + ?Sized>(&self) -> Result<Arc<T>> {
        self.get_reference::<T>()
    }
}

// --- Helper Structs ---

struct StaticDirectory {
    invokers: Vec<Arc<dyn Invoker>>,
    url: Url,
}

#[async_trait]
impl Directory for StaticDirectory {
    async fn list(&self, _: &Request) -> Result<Vec<Arc<dyn Invoker>>> {
        Ok(self.invokers.clone())
    }
    fn url(&self) -> &Url {
        &self.url
    }
}

struct RegistryDirectory {
    url: Url,
    registry: Arc<dyn RegistryTrait>,
    /// Lock-free atomic snapshot of active provider invokers
    invokers: Arc<ArcSwap<Vec<Arc<dyn Invoker>>>>,
    protocol: Protocol,
    client_serializations: Vec<String>,
    cancel_tx: watch::Sender<bool>,
}

impl Drop for RegistryDirectory {
    fn drop(&mut self) {
        let _ = self.cancel_tx.send(true);
    }
}

impl RegistryDirectory {
    async fn new(
        url: Url,
        registry: Arc<dyn RegistryTrait>,
        protocol: Protocol,
        client_serializations: Vec<String>,
    ) -> Result<Self> {
        let invokers = Arc::new(ArcSwap::from_pointee(Vec::new()));
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let dir = Self {
            url: url.clone(),
            registry: registry.clone(),
            invokers: invokers.clone(),
            protocol,
            client_serializations,
            cancel_tx,
        };

        dir.subscribe(cancel_rx).await?;
        Ok(dir)
    }

    async fn subscribe(&self, mut cancel_rx: watch::Receiver<bool>) -> Result<()> {
        let mut stream = self.registry.subscribe(self.url.clone()).await?;
        let invokers_store = self.invokers.clone();
        let protocol = self.protocol.clone();
        let service_name = self.url.path.clone();
        let client_serializations = self.client_serializations.clone();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = cancel_rx.changed() => {
                        if changed.is_err() || *cancel_rx.borrow() {
                            debug!("RegistryDirectory subscriber for {} cancelled", service_name);
                            break;
                        }
                    }
                    event_opt = stream.next() => {
                        let Some(event) = event_opt else {
                            break;
                        };
                        match event {
                            InstanceChange::Upsert { url: mut provider_url } => {
                                debug!("Provider update for {}: {}", service_name, provider_url);

                                let Some(chosen_ser) = negotiate_serialization(&provider_url, &client_serializations) else {
                                    warn!(
                                        "Skipping incompatible provider {} for {}: no common serialization (provider prefer={:?}, primary={:?}; client={:?})",
                                        provider_url,
                                        service_name,
                                        provider_url.get_param("prefer.serialization"),
                                        provider_url.get_param("serialization"),
                                        client_serializations
                                    );
                                    continue;
                                };
                                provider_url.add_param("serialization", &chosen_ser);

                                let raw_invoker: Option<Arc<dyn Invoker>> = match protocol {
                                    Protocol::Triple => match TripleProtocol.refer(provider_url.clone()).await {
                                        Ok(inv) => Some(inv),
                                        Err(e) => {
                                            warn!("Failed to create Triple invoker: {}", e);
                                            None
                                        }
                                    },
                                    Protocol::Dubbo => match DubboProtocol.refer(provider_url.clone()).await {
                                        Ok(inv) => Some(inv),
                                        Err(e) => {
                                            warn!("Failed to create Dubbo invoker: {}", e);
                                            None
                                        }
                                    },
                                    _ => None,
                                };

                                if let Some(raw) = raw_invoker {
                                    let invoker: Arc<dyn Invoker> = Arc::new(ActiveCountingInvoker::new(raw));
                                    let host_port = (provider_url.host.clone(), provider_url.port);
                                    invokers_store.rcu(|current| {
                                        let mut next = (**current).clone();
                                        next.retain(|i| (i.url().host.clone(), i.url().port) != host_port);
                                        next.push(invoker.clone());
                                        next
                                    });
                                }
                            }
                            InstanceChange::Remove { url: provider_url } => {
                                debug!("Provider removed for {}: {}", service_name, provider_url);
                                let host_port = (provider_url.host.clone(), provider_url.port);
                                invokers_store.rcu(|current| {
                                    let mut next = (**current).clone();
                                    next.retain(|i| (i.url().host.clone(), i.url().port) != host_port);
                                    next
                                });
                            }
                        }
                    }
                }
            }
        });
        Ok(())
    }

    fn list_snapshot(&self) -> Arc<Vec<Arc<dyn Invoker>>> {
        self.invokers.load_full()
    }
}

#[async_trait]
impl Directory for RegistryDirectory {
    async fn list(&self, _req: &Request) -> Result<Vec<Arc<dyn Invoker>>> {
        Ok((*self.invokers.load_full()).clone())
    }

    fn url(&self) -> &Url {
        &self.url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_negotiate_serialization_follows_provider_preference() {
        let mut provider = Url::new("tri", "127.0.0.1", 5051);
        provider.add_param("serialization", "fastjson2");
        provider.add_param("prefer.serialization", "fastjson2,protobuf");

        // Both support both -> provider's preference order wins (fastjson2)
        let client_both = vec!["protobuf".to_string(), "fastjson2".to_string()];
        assert_eq!(
            negotiate_serialization(&provider, &client_both).as_deref(),
            Some("fastjson2")
        );

        // Client only configured protobuf -> intersection is protobuf
        let client_pb = vec!["protobuf".to_string()];
        assert_eq!(
            negotiate_serialization(&provider, &client_pb).as_deref(),
            Some("protobuf")
        );

        // Client only configured fastjson -> no intersection -> None!
        let client_json = vec!["fastjson".to_string()];
        assert_eq!(negotiate_serialization(&provider, &client_json), None);
    }
}
