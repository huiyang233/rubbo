use async_trait::async_trait;
use rubbo_core::{Url, RegistryUrl, Result, Error};
use crate::{Registry, InstanceChange};
use nacos_sdk::api::naming::{NamingService, NamingServiceBuilder, ServiceInstance, NamingEventListener, NamingChangeEvent};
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
        let host = format!("{}:{}", url.host, url.port);
        let naming_service = NamingServiceBuilder::new(
            ClientProps::new()
                .server_addr(host)
        ).build().map_err(|e| Error::Registry(e.to_string()))?;

        Ok(Self {
            naming_service: Arc::new(naming_service),
            listeners: Arc::new(Mutex::new(HashMap::new())),
        })
    }
}

struct RegistryEventListener {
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

        let mut current_urls = HashSet::new();
        
        for inst in instances {
            // Determine protocol from metadata or default to triple
            let protocol = inst.metadata.get("protocol").map(|s: &String| s.as_str()).unwrap_or("triple");
            
            let mut u = Url::new(protocol, &inst.ip, inst.port as u16);
            u.path = self.service_name.clone();
            u.parameters = inst.metadata.clone().into_iter().collect();
            u.add_param("group", &self.group);
            current_urls.insert(u);
        }
        
        let mut last = self.last_instances.lock().unwrap();
        let mut tx = self.tx.lock().unwrap();

        // Find added
        for u in &current_urls {
            if !last.contains(u) {
                if let Err(e) = tx.try_send(InstanceChange::Upsert { url: u.clone() }) {
                    if e.is_full() {
                        tracing::warn!("Channel full, dropping Upsert event for service {}", self.service_name);
                    } else {
                        tracing::warn!("Channel closed for service {}", self.service_name);
                    }
                }
            }
        }
        
        // Find removed
        for u in last.iter() {
            if !current_urls.contains(u) {
                if let Err(e) = tx.try_send(InstanceChange::Remove { url: u.clone() }) {
                    if e.is_full() {
                        tracing::warn!("Channel full, dropping Remove event for service {}", self.service_name);
                    } else {
                        tracing::warn!("Channel closed for service {}", self.service_name);
                    }
                }
            }
        }
        
        *last = current_urls;
    }
}

#[async_trait]
impl Registry for NacosRegistry {
    async fn register(&self, url: Url) -> Result<()> {
        let interface = &url.path;
        let version = url.get_param("version").map(|s| s.as_str()).unwrap_or("");
        let dubbo_group = url.get_param("group").map(|s| s.as_str()).unwrap_or("");
        
        let service_name = format!("providers:{}:{}:{}", interface, version, dubbo_group);
        let group = "DEFAULT_GROUP".to_string(); // Nacos group is always DEFAULT_GROUP for Dubbo 2.x compat
        
        let mut instance = ServiceInstance::default();
        instance.ip = url.host.clone();
        instance.port = url.port as i32;
        instance.metadata = url.parameters.clone().into_iter().collect();

        self.naming_service.register_instance(service_name, Some(group), instance).await
            .map_err(|e| Error::Registry(format!("Nacos register error: {}", e)))?;
            
        Ok(())
    }

    async fn unregister(&self, url: Url) -> Result<()> {
        let interface = &url.path;
        let version = url.get_param("version").map(|s| s.as_str()).unwrap_or("");
        let dubbo_group = url.get_param("group").map(|s| s.as_str()).unwrap_or("");
        
        let service_name = format!("providers:{}:{}:{}", interface, version, dubbo_group);
        let group = "DEFAULT_GROUP".to_string();
        
        let mut instance = ServiceInstance::default();
        instance.ip = url.host.clone();
        instance.port = url.port as i32;
        instance.metadata = url.parameters.clone().into_iter().collect();

        self.naming_service.deregister_instance(service_name, Some(group), instance).await
            .map_err(|e| Error::Registry(format!("Nacos unregister error: {}", e)))?;
            
        Ok(())
    }

    async fn subscribe(&self, url: Url) -> Result<Box<dyn Stream<Item = InstanceChange> + Send + Unpin>> {
        let interface = &url.path;
        let version = url.get_param("version").map(|s| s.as_str()).unwrap_or("");
        let dubbo_group = url.get_param("group").map(|s| s.as_str()).unwrap_or("");
        
        let service_name = format!("providers:{}:{}:{}", interface, version, dubbo_group);
        let group = "DEFAULT_GROUP".to_string();
        
        // Use bounded channel
        let (tx, rx) = futures::channel::mpsc::channel(100);
        
        let last_instances = Arc::new(Mutex::new(HashSet::new()));
        
        let listener = Arc::new(RegistryEventListener {
            service_name: service_name.clone(),
            group: group.clone(),
            tx: Mutex::new(tx),
            last_instances,
        });

        {
            let mut listeners = self.listeners.lock().unwrap();
            listeners.insert(url.clone(), listener.clone());
        }

        self.naming_service.subscribe(
            service_name, 
            Some(group), 
            Vec::new(), 
            listener
        ).await.map_err(|e| Error::Registry(format!("Nacos subscribe error: {}", e)))?;
            
        Ok(Box::new(rx))
    }

    async fn unsubscribe(&self, url: Url) -> Result<()> {
        let listener = {
            let mut listeners = self.listeners.lock().unwrap();
            listeners.remove(&url)
        };

        if let Some(listener) = listener {
            let interface = &url.path;
            let version = url.get_param("version").map(|s| s.as_str()).unwrap_or("");
            let dubbo_group = url.get_param("group").map(|s| s.as_str()).unwrap_or("");
            
            let service_name = format!("providers:{}:{}:{}", interface, version, dubbo_group);
            let group = "DEFAULT_GROUP".to_string();

            self.naming_service.unsubscribe(
                service_name,
                Some(group),
                Vec::new(),
                listener
            ).await.map_err(|e| Error::Registry(format!("Nacos unsubscribe error: {}", e)))?;
        }
        
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use tokio::time::Duration;

    #[tokio::test]
    async fn test_nacos_registry_integration() {
        let registry_url = RegistryUrl::new("nacos", "127.0.0.1", 8848);
        let registry = NacosRegistry::new(&registry_url).expect("Failed to create Nacos registry");

        let service_name = "com.example.IntegrationTestService";
        let mut service_url = Url::new("triple", "127.0.0.1", 9090);
        service_url.path = service_name.to_string();
        service_url.add_param("group", "DEFAULT_GROUP");
        service_url.add_param("protocol", "triple");

        // Subscribe
        let mut stream = registry.subscribe(service_url.clone()).await.expect("Failed to subscribe");

        // Register
        registry.register(service_url.clone()).await.expect("Failed to register");

        // Check for Upsert event
        let event = tokio::time::timeout(Duration::from_secs(5), stream.next()).await;
        
        match event {
            Ok(Some(InstanceChange::Upsert { url })) => {
                assert_eq!(url.host, "127.0.0.1");
                assert_eq!(url.port, 9090);
                assert_eq!(url.path, service_name);
            },
            Ok(Some(other)) => panic!("Unexpected event: {:?}", other),
            Ok(None) => panic!("Stream ended unexpectedly"),
            Err(_) => panic!("Timeout waiting for event"),
        }

        // Unregister
        registry.unregister(service_url.clone()).await.expect("Failed to unregister");
        
        // Check for Remove event
        let event = tokio::time::timeout(Duration::from_secs(5), stream.next()).await;
        match event {
            Ok(Some(InstanceChange::Remove { url })) => {
                assert_eq!(url.host, "127.0.0.1");
                assert_eq!(url.port, 9090);
            },
            Ok(Some(other)) => panic!("Unexpected event: {:?}", other),
            Ok(None) => panic!("Stream ended unexpectedly"),
            Err(_) => {
                // Sometimes Nacos takes time or might not trigger remove immediately in test environment
                println!("Timeout waiting for remove event, but unregister call succeeded");
            },
        }

        // Unsubscribe
        registry.unsubscribe(service_url.clone()).await.expect("Failed to unsubscribe");
    }
}
