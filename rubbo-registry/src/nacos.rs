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

pub struct NacosRegistry {
    naming_service: Arc<NamingService>,
    listeners: Arc<Mutex<HashMap<Url, Arc<RegistryEventListener>>>>,
}

impl NacosRegistry {
    pub fn new(url: &RegistryUrl) -> Result<Self> {
        let host = if url.host.contains(':') && !url.host.starts_with('[') {
            format!("[{}]:{}", url.host, url.port)
        } else {
            format!("{}:{}", url.host, url.port)
        };

        let mut props = ClientProps::new().server_addr(host);
        if let Some(ns) = url.get_param("namespace") {
            props = props.namespace(ns.clone());
        }
        let has_auth = url.username.is_some() || url.password.is_some();
        if let Some(username) = &url.username {
            props = props.auth_username(username.clone());
        }
        if let Some(password) = &url.password {
            props = props.auth_password(password.clone());
        }

        let mut builder = NamingServiceBuilder::new(props);
        if has_auth {
            builder = builder.enable_auth_plugin_http();
        }

        let naming_service = builder
            .build()
            .map_err(|e| Error::Registry(e.to_string()))?;

        Ok(Self {
            naming_service: Arc::new(naming_service),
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
            u.add_param("group", &self.group);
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
        let group = "DEFAULT_GROUP".to_string();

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
        let group = "DEFAULT_GROUP".to_string();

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
        let group = "DEFAULT_GROUP".to_string();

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
            let group = "DEFAULT_GROUP".to_string();

            self.naming_service
                .unsubscribe(service_name, Some(group), Vec::new(), listener)
                .await
                .map_err(|e| Error::Registry(format!("Nacos unsubscribe error: {}", e)))?;
        }

        Ok(())
    }
}
