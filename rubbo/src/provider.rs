use crate::common::{Registry, Serialize};
use rubbo_core::{
    Error, Invoker, ProtocolKind as Protocol, Result, RpcProtocol, RubboService, Url,
};
#[cfg(feature = "nacos")]
use rubbo_core::RegistryUrl;
use rubbo_rpc::{DubboProtocol, TripleProtocol};
#[cfg(feature = "nacos")]
use rubbo_registry::NacosRegistry;
use rubbo_registry::{Registry as RegistryTrait, ZookeeperRegistry};
use rubbo_cluster::{AccessLogFilter, Filter, FilterChain, TraceFilter};
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use tokio::sync::watch;
use tracing::{debug, info, warn};

struct DispatcherInvoker {
    /// Primary index keyed by `"interface:group:version"`
    exact_invokers: HashMap<String, Arc<dyn Invoker>>,
    /// Fallback index keyed by `"interface"` when group/version are omitted
    interface_invokers: HashMap<String, Arc<dyn Invoker>>,
    allowed_serializations: Vec<&'static str>,
    url: Url,
}

#[async_trait::async_trait]
impl Invoker for DispatcherInvoker {
    async fn invoke(&self, req: rubbo_core::Request) -> rubbo_core::Result<rubbo_core::Response> {
        if let Some(req_ser) = req.context.attachments.get("serialization")
            && !self.allowed_serializations.iter().any(|s| s == req_ser)
        {
            return Ok(rubbo_core::Response::error(format!(
                "Serialization '{}' is not allowed by provider (allowed: {})",
                req_ser,
                self.allowed_serializations.join(", ")
            )));
        }

        let group = req
            .context
            .attachments
            .get("group")
            .map(|s| s.as_str())
            .filter(|s| *s != "DEFAULT_GROUP")
            .unwrap_or("");
        let exact_key = format!("{}:{}:{}", req.service_name, group, req.version);

        if let Some(invoker) = self.exact_invokers.get(&exact_key) {
            return invoker.invoke(req).await;
        }
        if let Some(invoker) = self.interface_invokers.get(&req.service_name) {
            return invoker.invoke(req).await;
        }
        Ok(rubbo_core::Response::error(format!(
            "Service {} (group={}, version={}) not found",
            req.service_name, group, req.version
        )))
    }

    fn url(&self) -> &Url {
        &self.url
    }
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

pub struct ProviderBuilder {
    services: Vec<Box<dyn RubboService>>,
    application_name: Option<String>,
    registry_config: Option<Registry>,
    protocol: Option<Protocol>,
    serialization: Option<Serialize>,
    prefer_serializations: Vec<Serialize>,
    bind_host: Option<String>,
    bind_port: Option<u16>,
    max_connections: Option<usize>,
    filters: Vec<Arc<dyn Filter>>,
    enable_access_log: bool,
}

impl Default for ProviderBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderBuilder {
    pub fn new() -> Self {
        Self {
            services: Vec::new(),
            application_name: None,
            registry_config: None,
            protocol: None,
            serialization: None,
            prefer_serializations: Vec::new(),
            bind_host: None,
            bind_port: None,
            max_connections: None,
            filters: Vec::new(),
            enable_access_log: true,
        }
    }

    pub fn service<S: RubboService + 'static>(mut self, service: S) -> Self {
        self.services.push(Box::new(service));
        self
    }

    pub fn services(mut self, services: Vec<Box<dyn RubboService>>) -> Self {
        self.services.extend(services);
        self
    }

    pub fn application(mut self, name: &str) -> Self {
        self.application_name = Some(name.to_string());
        self
    }

    pub fn registry(mut self, config: Registry) -> Self {
        self.registry_config = Some(config);
        self
    }

    pub fn protocol(mut self, protocol: Protocol) -> Self {
        self.protocol = Some(protocol);
        self
    }

    pub fn serialization(mut self, serialization: Serialize) -> Self {
        self.serialization = Some(serialization);
        self
    }

    /// Configure an ordered list of allowed serializations (Dubbo 3 `prefer.serialization`).
    /// The list serves both as the negotiation priority order and the strict runtime whitelist.
    pub fn prefer_serialization<I>(mut self, serializations: I) -> Self
    where
        I: IntoIterator<Item = Serialize>,
    {
        self.prefer_serializations = serializations.into_iter().collect();
        self
    }

    pub fn host(mut self, host: &str) -> Self {
        self.bind_host = Some(host.to_string());
        self
    }

    pub fn port(mut self, port: u16) -> Self {
        self.bind_port = Some(port);
        self
    }

    pub fn max_connections(mut self, max_connections: usize) -> Self {
        self.max_connections = Some(max_connections);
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

    /// Start the provider and wait for Ctrl+C, then perform graceful shutdown and unregister services.
    pub async fn start(self) -> Result<()> {
        self.start_with_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
    }

    /// Start the provider and gracefully shut down when `shutdown` completes.
    pub async fn start_with_shutdown<F>(self, shutdown: F) -> Result<()>
    where
        F: Future<Output = ()>,
    {
        if self.services.is_empty() {
            return Err(Error::InvalidArgument("No services provided".to_string()));
        }

        let protocol_kind = self.protocol.unwrap_or(Protocol::Triple);

        let host = self
            .bind_host
            .or_else(|| std::env::var("RUBBO_PROVIDER_HOST").ok())
            .unwrap_or_else(|| {
                local_ip_address::local_ip()
                    .map(|ip| ip.to_string())
                    .unwrap_or_else(|_| "127.0.0.1".to_string())
            });
        let default_port = match protocol_kind {
            Protocol::Dubbo => 20880,
            _ => 5051,
        };
        let port = self.bind_port.unwrap_or(default_port);

        let mut base_url = Url::new(protocol_kind.to_string().as_str(), &host, port);

        if let Some(app_name) = self.application_name {
            base_url.add_param("application", &app_name);
        }
        if let Some(max_conns) = self.max_connections {
            base_url.add_param("max_connections", &max_conns.to_string());
        }
        base_url.add_param("side", "provider");

        // Build explicit serialization whitelist (must be explicitly configured; never inferred from Cargo features).
        let mut allowed_serializations: Vec<&'static str> = Vec::new();
        for ser in &self.prefer_serializations {
            let name = ser.as_str();
            if !allowed_serializations.contains(&name) {
                allowed_serializations.push(name);
            }
        }
        if let Some(ser) = self.serialization {
            let name = ser.as_str();
            if !allowed_serializations.contains(&name) {
                allowed_serializations.push(name);
            }
        }
        if allowed_serializations.is_empty() {
            return Err(Error::InvalidArgument(
                "Provider serialization must be explicitly configured via .serialization(...) or .prefer_serialization(...)".to_string(),
            ));
        }
        if protocol_kind == Protocol::Dubbo && allowed_serializations.contains(&"protobuf") {
            return Err(Error::InvalidArgument(
                "Protobuf serialization is only supported with Protocol::Triple, not Protocol::Dubbo".to_string(),
            ));
        }

        let primary_ser = self
            .serialization
            .map(|s| s.as_str())
            .unwrap_or(allowed_serializations[0]);
        let prefer_ser_csv = allowed_serializations.join(",");
        base_url.add_param("serialization", primary_ser);
        base_url.add_param("prefer.serialization", &prefer_ser_csv);

        let mut exact_invokers = HashMap::new();
        let mut interface_invokers = HashMap::new();
        let mut registration_urls = Vec::new();

        for service in self.services {
            let interface_name = service.interface_name();
            let group = service.group();
            let version = service.version();

            let mut service_url = base_url.clone();
            service_url.path = interface_name.clone();
            service_url.add_param("interface", &interface_name);
            service_url.add_param("methods", &service.methods());
            if !group.is_empty() {
                service_url.add_param("group", &group);
            }
            if !version.is_empty() {
                service_url.add_param("version", &version);
            }
            service_url.add_param("protocol", &protocol_kind.to_string());
            service_url.add_param("rubbo", env!("CARGO_PKG_VERSION"));
            service_url.add_param("release", env!("CARGO_PKG_VERSION"));
            service_url.add_param("anyhost", "true");
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            service_url.add_param("timestamp", &ts.to_string());
            service_url.add_param("category", "providers");
            service_url.add_param("dynamic", "true");
            service_url.add_param("deprecated", "false");
            service_url.add_param("generic", "false");
            service_url.add_param("service-name-mapping", "true");
            service_url.add_param("side", "provider");
            service_url.add_param("pid", &std::process::id().to_string());
            service_url.add_param("serialization", primary_ser);
            service_url.add_param("prefer.serialization", &prefer_ser_csv);

            let invoker = service.to_invoker(service_url.clone());
            let exact_key = format!("{}:{}:{}", interface_name, group, version);
            exact_invokers.insert(exact_key, invoker.clone());
            interface_invokers.entry(interface_name).or_insert(invoker);

            debug!("Prepared service registration: {}", service_url);
            registration_urls.push(service_url);
        }

        let dispatcher: Arc<dyn Invoker> = Arc::new(DispatcherInvoker {
            exact_invokers,
            interface_invokers,
            allowed_serializations,
            url: base_url.clone(),
        });

        let mut filter_chain = FilterChain::new(dispatcher);
        filter_chain.add_filter(Arc::new(TraceFilter));
        if self.enable_access_log {
            filter_chain.add_filter(Arc::new(AccessLogFilter));
        }
        for f in self.filters {
            filter_chain.add_filter(f);
        }
        let final_invoker: Arc<dyn Invoker> = Arc::new(filter_chain);

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        match protocol_kind {
            Protocol::Triple => {
                TripleProtocol
                    .export_with_shutdown(final_invoker, shutdown_rx)
                    .await
                    .map_err(|e| Error::Protocol(format!("Failed to export Triple service: {}", e)))?;
            }
            Protocol::Dubbo => {
                DubboProtocol
                    .export_with_shutdown(final_invoker, shutdown_rx)
                    .await
                    .map_err(|e| Error::Protocol(format!("Failed to export Dubbo service: {}", e)))?;
            }
            _ => {
                return Err(Error::Protocol(format!(
                    "Unsupported protocol: {:?}",
                    protocol_kind
                )))
            }
        }

        debug!("Server started on {}:{}", host, port);

        // Register services and retain registry handle for graceful unregister on shutdown
        let registry: Option<Arc<dyn RegistryTrait>> = match self.registry_config {
            #[cfg(feature = "nacos")]
            Some(Registry::Nacos(addr)) => {
                let registry_url = parse_nacos_url(&addr)?;
                let reg = NacosRegistry::new(&registry_url).map_err(|e| {
                    Error::Registry(format!("Failed to create Nacos registry: {}", e))
                })?;
                let reg: Arc<dyn RegistryTrait> = Arc::new(reg);
                for url in &registration_urls {
                    reg.register(url.clone()).await.map_err(|e| {
                        Error::Registry(format!("Failed to register service: {}", e))
                    })?;
                    debug!("Service registered to Nacos: {}", url.path);
                }
                Some(reg)
            }
            Some(Registry::Zookeeper(addr)) => {
                let addr = addr.strip_prefix("zookeeper://").unwrap_or(&addr);
                let reg = ZookeeperRegistry::new(addr).map_err(|e| {
                    Error::Registry(format!("Failed to create Zookeeper registry: {}", e))
                })?;
                let reg: Arc<dyn RegistryTrait> = Arc::new(reg);
                for url in &registration_urls {
                    reg.register(url.clone()).await.map_err(|e| {
                        Error::Registry(format!("Failed to register service: {}", e))
                    })?;
                    debug!("Service registered to Zookeeper: {}", url.path);
                }
                Some(reg)
            }
            None => None,
        };

        // Wait for shutdown signal
        shutdown.await;
        info!("Shutdown signal received, unregistering services...");

        // 1. Unregister from registry first so consumers stop routing new traffic here
        if let Some(reg) = registry {
            for url in &registration_urls {
                if let Err(e) = reg.unregister(url.clone()).await {
                    warn!("Failed to unregister service {}: {}", url.path, e);
                }
            }
        }

        // 2. Signal protocol listener to stop accepting new connections
        let _ = shutdown_tx.send(true);

        Ok(())
    }
}
