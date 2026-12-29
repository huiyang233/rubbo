use async_trait::async_trait;
use rubbo_core::{Url, RegistryUrl, Result, Error};
use crate::{Registry, InstanceChange};
use nacos_sdk::api::naming::{
    NamingService, NamingServiceBuilder, ServiceInstance, NamingEventListener, NamingChangeEvent,
};
use nacos_sdk::api::props::ClientProps;
use std::sync::{Arc, Mutex};
use std::collections::{HashSet, HashMap};
use futures::Stream;
use futures::channel::mpsc::Sender;

const DEFAULT_NACOS_GROUP: &str = "DEFAULT_GROUP";

#[derive(Debug, Clone, PartialEq, Eq)]
struct NacosClientConfig {
    server_addr: String,
    namespace: Option<String>,
    group: String,
    username: Option<String>,
    password: Option<String>,
    app_name: Option<String>,
    grpc_port: Option<u32>,
    env_first: Option<bool>,
}

impl NacosClientConfig {
    fn from_registry_url(url: &RegistryUrl) -> Result<Self> {
        let primary_addr = if url.host.contains(':') && !url.host.starts_with('[') {
            format!("[{}]:{}", url.host, url.port)
        } else {
            format!("{}:{}", url.host, url.port)
        };

        let server_addr = match url.get_param("backup").map(|s| s.trim()).filter(|s| !s.is_empty()) {
            Some(backup) => format!("{},{}", primary_addr, backup),
            None => primary_addr,
        };

        let namespace = url
            .get_param("namespace")
            .or_else(|| url.get_param("namespaceId"))
            .or_else(|| url.get_param("namespace_id"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let group = url
            .get_param("group")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_NACOS_GROUP)
            .to_string();

        let username = url
            .username
            .as_deref()
            .or_else(|| url.get_param("username").map(String::as_str))
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let raw_password = url
            .password
            .as_deref()
            .or_else(|| url.get_param("password").map(String::as_str))
            .map(ToString::to_string);

        // `nacos_sdk`'s `HttpLoginAuthPlugin` requires both USERNAME and PASSWORD in auth_context
        // (calling `.unwrap()` on both). Validate here so malformed URLs fail cleanly instead of panicking.
        let (username, password) = match (username, raw_password) {
            (Some(u), Some(p)) => (Some(u), Some(p)),
            (Some(u), None) => (Some(u), Some(String::new())),
            (None, Some(_)) => {
                return Err(Error::InvalidArgument(
                    "Nacos URL specifies password without username".to_string(),
                ));
            }
            (None, None) => (None, None),
        };

        let app_name = url
            .get_param("appName")
            .or_else(|| url.get_param("app_name"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let grpc_port = match url
            .get_param("grpcPort")
            .or_else(|| url.get_param("grpc_port"))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            Some(port_str) => Some(port_str.parse::<u32>().map_err(|e| {
                Error::InvalidArgument(format!("Invalid Nacos grpc_port '{}': {}", port_str, e))
            })?),
            None => None,
        };

        let env_first = match url
            .get_param("env_first")
            .or_else(|| url.get_param("envFirst"))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            Some(v) => Some(v.parse::<bool>().map_err(|e| {
                Error::InvalidArgument(format!("Invalid Nacos env_first '{}': {}", v, e))
            })?),
            None => None,
        };

        Ok(Self {
            server_addr,
            namespace,
            group,
            username,
            password,
            app_name,
            grpc_port,
            env_first,
        })
    }

    fn build_client_props(&self) -> (ClientProps, bool) {
        let mut props = ClientProps::new().server_addr(self.server_addr.clone());

        if let Some(ns) = &self.namespace {
            props = props.namespace(ns.clone());
        }
        if let Some(app) = &self.app_name {
            props = props.app_name(app.clone());
        }
        if let Some(grpc_port) = self.grpc_port {
            props = props.remote_grpc_port(grpc_port);
        }
        if let Some(env_first) = self.env_first {
            props = props.env_first(env_first);
        }

        let enable_http_auth = match (&self.username, &self.password) {
            (Some(u), Some(p)) => {
                props = props.auth_username(u.clone()).auth_password(p.clone());
                true
            }
            _ => false,
        };

        (props, enable_http_auth)
    }
}

pub struct NacosRegistry {
    naming_service: Arc<NamingService>,
    group: String,
    listeners: Arc<Mutex<HashMap<Url, Arc<RegistryEventListener>>>>,
}

impl NacosRegistry {
    pub fn new(url: &RegistryUrl) -> Result<Self> {
        let config = NacosClientConfig::from_registry_url(url)?;
        let (props, enable_http_auth) = config.build_client_props();

        let mut builder = NamingServiceBuilder::new(props);
        if enable_http_auth {
            builder = builder.enable_auth_plugin_http();
        }

        let naming_service = builder
            .build()
            .map_err(|e| Error::Registry(e.to_string()))?;

        Ok(Self {
            naming_service: Arc::new(naming_service),
            group: config.group,
            listeners: Arc::new(Mutex::new(HashMap::new())),
        })
    }
}

struct RegistryEventListener {
    interface_name: String,
    service_name: String,
    group: String,
    tx: Mutex<Sender<InstanceChange>>,
    last_instances: Arc<Mutex<HashSet<Url>>>,
}

impl NamingEventListener for RegistryEventListener {
    fn event(&self, event: Arc<NamingChangeEvent>) {
        let instances = match &event.instances {
            Some(list) => list,
            None => return,
        };

        let mut current_urls = HashSet::with_capacity(instances.len());

        for inst in instances {
            if inst.port <= 0 || inst.port > u16::MAX as i32 {
                tracing::warn!("Ignoring Nacos instance with invalid port: {}", inst.port);
                continue;
            }
            let protocol = inst
                .metadata
                .get("protocol")
                .map(|s: &String| s.as_str())
                .unwrap_or("triple");

            let mut u = Url::new(protocol, &inst.ip, inst.port as u16);
            u.path = self.interface_name.clone();
            u.parameters = inst.metadata.clone().into_iter().collect();
            if !u.parameters.contains_key("group") {
                u.add_param("group", &self.group);
            }
            current_urls.insert(u);
        }

        let mut last = self
            .last_instances
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut tx = self.tx.lock().unwrap_or_else(|e| e.into_inner());

        // Only update `last` for transitions that were actually delivered, preventing state drift.
        let mut added = Vec::new();
        for u in &current_urls {
            if !last.contains(u) {
                match tx.try_send(InstanceChange::Upsert { url: u.clone() }) {
                    Ok(()) => added.push(u.clone()),
                    Err(e) => {
                        if e.is_full() {
                            tracing::warn!(
                                "Channel full, deferring Upsert event for service {}",
                                self.service_name
                            );
                        } else {
                            tracing::debug!("Channel closed for service {}", self.service_name);
                            return;
                        }
                    }
                }
            }
        }
        for u in added {
            last.insert(u);
        }

        let mut removed = Vec::new();
        for u in last.iter() {
            if !current_urls.contains(u) {
                match tx.try_send(InstanceChange::Remove { url: u.clone() }) {
                    Ok(()) => removed.push(u.clone()),
                    Err(e) => {
                        if e.is_full() {
                            tracing::warn!(
                                "Channel full, deferring Remove event for service {}",
                                self.service_name
                            );
                        } else {
                            tracing::debug!("Channel closed for service {}", self.service_name);
                            return;
                        }
                    }
                }
            }
        }
        for u in removed {
            last.remove(&u);
        }
    }
}

#[async_trait]
impl Registry for NacosRegistry {
    async fn register(&self, url: Url) -> Result<()> {
        let interface = &url.path;
        let version = url.get_param("version").map(|s| s.as_str()).unwrap_or("");
        let dubbo_group = url.get_param("group").map(|s| s.as_str()).unwrap_or("");

        let service_name = format!("providers:{}:{}:{}", interface, version, dubbo_group);
        let group = self.group.clone();

        let instance = ServiceInstance {
            ip: url.host.clone(),
            port: url.port as i32,
            metadata: url.parameters.clone().into_iter().collect(),
            ..Default::default()
        };

        self.naming_service
            .register_instance(service_name, Some(group), instance)
            .await
            .map_err(|e| Error::Registry(format!("Nacos register error: {}", e)))?;

        Ok(())
    }

    async fn unregister(&self, url: Url) -> Result<()> {
        let interface = &url.path;
        let version = url.get_param("version").map(|s| s.as_str()).unwrap_or("");
        let dubbo_group = url.get_param("group").map(|s| s.as_str()).unwrap_or("");

        let service_name = format!("providers:{}:{}:{}", interface, version, dubbo_group);
        let group = self.group.clone();

        let instance = ServiceInstance {
            ip: url.host.clone(),
            port: url.port as i32,
            metadata: url.parameters.clone().into_iter().collect(),
            ..Default::default()
        };

        self.naming_service
            .deregister_instance(service_name, Some(group), instance)
            .await
            .map_err(|e| Error::Registry(format!("Nacos unregister error: {}", e)))?;

        Ok(())
    }

    async fn subscribe(
        &self,
        url: Url,
    ) -> Result<Box<dyn Stream<Item = InstanceChange> + Send + Unpin>> {
        let interface = url.path.clone();
        let version = url.get_param("version").map(|s| s.as_str()).unwrap_or("");
        let dubbo_group = url.get_param("group").map(|s| s.as_str()).unwrap_or("");

        let service_name = format!("providers:{}:{}:{}", interface, version, dubbo_group);
        let group = self.group.clone();

        let (tx, rx) = futures::channel::mpsc::channel(256);
        let last_instances = Arc::new(Mutex::new(HashSet::new()));

        let listener = Arc::new(RegistryEventListener {
            interface_name: interface,
            service_name: service_name.clone(),
            group: group.clone(),
            tx: Mutex::new(tx),
            last_instances,
        });

        {
            let mut listeners = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
            listeners.insert(url.clone(), listener.clone());
        }

        self.naming_service
            .subscribe(service_name, Some(group), Vec::new(), listener)
            .await
            .map_err(|e| Error::Registry(format!("Nacos subscribe error: {}", e)))?;

        Ok(Box::new(rx))
    }

    async fn unsubscribe(&self, url: Url) -> Result<()> {
        let listener = {
            let mut listeners = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
            listeners.remove(&url)
        };

        if let Some(listener) = listener {
            let interface = &url.path;
            let version = url.get_param("version").map(|s| s.as_str()).unwrap_or("");
            let dubbo_group = url.get_param("group").map(|s| s.as_str()).unwrap_or("");

            let service_name = format!("providers:{}:{}:{}", interface, version, dubbo_group);
            let group = self.group.clone();

            self.naming_service
                .unsubscribe(service_name, Some(group), Vec::new(), listener)
                .await
                .map_err(|e| Error::Registry(format!("Nacos unsubscribe error: {}", e)))?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_nacos_config_userinfo_and_namespace() {
        let url = RegistryUrl::parse("nacos://username:password@127.0.0.1:8848?namespace=xxxx")
            .unwrap();
        let cfg = NacosClientConfig::from_registry_url(&url).unwrap();
        assert_eq!(cfg.server_addr, "127.0.0.1:8848");
        assert_eq!(cfg.namespace.as_deref(), Some("xxxx"));
        assert_eq!(cfg.group, DEFAULT_NACOS_GROUP);
        assert_eq!(cfg.username.as_deref(), Some("username"));
        assert_eq!(cfg.password.as_deref(), Some("password"));

        let (_props, enable_auth) = cfg.build_client_props();
        assert!(enable_auth);
    }

    #[test]
    fn test_nacos_config_percent_encoded_credentials_and_options() {
        let url = RegistryUrl::parse(
            "nacos://admin%40org:p%40ss%3Aword@127.0.0.1:8848?namespace=prod-ns&group=CUSTOM_GROUP&appName=my-app&grpcPort=9848",
        )
        .unwrap();
        let cfg = NacosClientConfig::from_registry_url(&url).unwrap();
        assert_eq!(cfg.server_addr, "127.0.0.1:8848");
        assert_eq!(cfg.namespace.as_deref(), Some("prod-ns"));
        assert_eq!(cfg.group, "CUSTOM_GROUP");
        assert_eq!(cfg.username.as_deref(), Some("admin@org"));
        assert_eq!(cfg.password.as_deref(), Some("p@ss:word"));
        assert_eq!(cfg.app_name.as_deref(), Some("my-app"));
        assert_eq!(cfg.grpc_port, Some(9848));
    }

    #[test]
    fn test_nacos_config_query_credentials_and_namespace_id_alias() {
        let url = RegistryUrl::parse(
            "nacos://127.0.0.1:8848?namespaceId=dev-id&username=nacos&password=secret",
        )
        .unwrap();
        let cfg = NacosClientConfig::from_registry_url(&url).unwrap();
        assert_eq!(cfg.namespace.as_deref(), Some("dev-id"));
        assert_eq!(cfg.username.as_deref(), Some("nacos"));
        assert_eq!(cfg.password.as_deref(), Some("secret"));

        let (_props, enable_auth) = cfg.build_client_props();
        assert!(enable_auth);
    }

    #[test]
    fn test_nacos_config_cluster_nodes() {
        let url = RegistryUrl::parse(
            "nacos://nacos:nacos@10.0.0.1:8848,10.0.0.2:8848?namespace=cluster-ns",
        )
        .unwrap();
        let cfg = NacosClientConfig::from_registry_url(&url).unwrap();
        assert_eq!(cfg.server_addr, "10.0.0.1:8848,10.0.0.2:8848");
        assert_eq!(cfg.namespace.as_deref(), Some("cluster-ns"));
    }

    #[test]
    fn test_nacos_config_username_without_password_defaults_empty() {
        let url = RegistryUrl::parse("nacos://nacos@127.0.0.1:8848").unwrap();
        let cfg = NacosClientConfig::from_registry_url(&url).unwrap();
        assert_eq!(cfg.username.as_deref(), Some("nacos"));
        assert_eq!(cfg.password.as_deref(), Some(""));
    }

    #[test]
    fn test_nacos_config_password_without_username_rejected() {
        let url = RegistryUrl::parse("nacos://:secret@127.0.0.1:8848").unwrap();
        let err = NacosClientConfig::from_registry_url(&url).unwrap_err();
        assert!(err.to_string().contains("password without username"));
    }

    #[test]
    fn test_nacos_config_without_auth() {
        let url = RegistryUrl::parse("nacos://127.0.0.1:8848").unwrap();
        let cfg = NacosClientConfig::from_registry_url(&url).unwrap();
        assert!(cfg.username.is_none());
        assert!(cfg.password.is_none());
        assert!(cfg.namespace.is_none());
        assert_eq!(cfg.group, DEFAULT_NACOS_GROUP);

        let (_props, enable_auth) = cfg.build_client_props();
        assert!(!enable_auth);
    }
}
