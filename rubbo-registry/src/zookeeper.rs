use async_trait::async_trait;
use rubbo_core::{Url, Result, Error};
use crate::{Registry, InstanceChange};
use zookeeper::{ZooKeeper, WatchedEvent, Watcher, CreateMode, Acl};
use std::time::Duration;
use std::sync::{Arc, Mutex};
use futures::stream::Stream;
use futures::channel::mpsc;
use futures::SinkExt;
use std::collections::HashSet;

struct NoOpWatcher;
impl Watcher for NoOpWatcher {
    fn handle(&self, _: WatchedEvent) {}
}

pub struct ZookeeperRegistry {
    zk: Arc<Mutex<ZooKeeper>>,
}

impl ZookeeperRegistry {
    pub fn new(addr: &str) -> Result<Self> {
        let zk = ZooKeeper::connect(addr, Duration::from_secs(5), NoOpWatcher)
            .map_err(|e| Error::Registry(format!("ZK connect error: {}", e)))?;
        Ok(Self {
            zk: Arc::new(Mutex::new(zk)),
        })
    }
}

#[async_trait]
impl Registry for ZookeeperRegistry {
    async fn register(&self, url: Url) -> Result<()> {
        let interface = url.get_param("interface").cloned().unwrap_or_else(|| url.path.clone());
        let providers_path = format!("/dubbo/{}/providers", interface);
        
        let zk_clone = self.zk.clone();
        tokio::task::spawn_blocking(move || {
            let zk = zk_clone.lock().unwrap();
            // Try create paths, ignore errors if they exist
            let _ = zk.create("/dubbo", vec![], Acl::open_unsafe().clone(), CreateMode::Persistent);
            let _ = zk.create(&format!("/dubbo/{}", interface), vec![], Acl::open_unsafe().clone(), CreateMode::Persistent);
            let _ = zk.create(&providers_path, vec![], Acl::open_unsafe().clone(), CreateMode::Persistent);
            
            let url_str = url.to_string();
            // Dubbo uses URL encoding for the node name
            let encoded_url = urlencoding::encode(&url_str);
            let node_path = format!("{}/{}", providers_path, encoded_url);
            
            // Delete if exists (to handle restart)
            if zk.exists(&node_path, false).is_ok() {
                let _ = zk.delete(&node_path, None);
            }

            zk.create(&node_path, vec![], Acl::open_unsafe().clone(), CreateMode::Ephemeral)
                .map_err(|e| Error::Registry(format!("ZK create error: {}", e)))
        }).await.unwrap()?;
        
        Ok(())
    }

    async fn unregister(&self, url: Url) -> Result<()> {
        let interface = url.get_param("interface").cloned().unwrap_or_else(|| url.path.clone());
        let providers_path = format!("/dubbo/{}/providers", interface);
        let zk_clone = self.zk.clone();
        
        tokio::task::spawn_blocking(move || {
            let zk = zk_clone.lock().unwrap();
            let url_str = url.to_string();
            let encoded_url = urlencoding::encode(&url_str);
            let node_path = format!("{}/{}", providers_path, encoded_url);
            
            zk.delete(&node_path, None)
                .map_err(|e| Error::Registry(format!("ZK delete error: {}", e)))
        }).await.unwrap()?;
        
        Ok(())
    }

    async fn subscribe(&self, url: Url) -> Result<Box<dyn Stream<Item = InstanceChange> + Send + Unpin>> {
        let interface = url.get_param("interface").cloned().unwrap_or_else(|| url.path.clone());
        let providers_path = format!("/dubbo/{}/providers", interface);
        let zk_clone = self.zk.clone();
        
        let (mut tx, rx) = mpsc::unbounded();
        
        tokio::spawn(async move {
            let mut known_providers: HashSet<String> = HashSet::new();
            
            loop {
                let providers_result = tokio::task::spawn_blocking({
                    let zk = zk_clone.clone();
                    let path = providers_path.clone();
                    move || {
                        zk.lock().unwrap().get_children(&path, false)
                    }
                }).await.unwrap();

                match providers_result {
                    Ok(children) => {
                        let current_providers: HashSet<String> = children.into_iter().collect();
                        
                        // Check for new providers
                        for child in &current_providers {
                            if !known_providers.contains(child) {
                                let decoded = urlencoding::decode(child).unwrap_or(child.clone().into());
                                if let Ok(u) = Url::parse(&decoded) {
                                    if let Err(e) = tx.send(InstanceChange::Upsert { url: u }).await {
                                        tracing::debug!("Receiver dropped: {}", e);
                                        return;
                                    }
                                }
                            }
                        }
                        
                        // Check for removed providers
                        for child in &known_providers {
                            if !current_providers.contains(child) {
                                let decoded = urlencoding::decode(child).unwrap_or(child.clone().into());
                                if let Ok(u) = Url::parse(&decoded) {
                                    if let Err(e) = tx.send(InstanceChange::Remove { url: u }).await {
                                        tracing::debug!("Receiver dropped: {}", e);
                                        return;
                                    }
                                }
                            }
                        }
                        
                        known_providers = current_providers;
                    }
                    Err(e) => {
                        // Path might not exist yet
                        tracing::debug!("ZK get_children error (path might not exist): {}", e);
                    }
                }
                
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        
        Ok(Box::new(rx))
    }

    async fn unsubscribe(&self, _url: Url) -> Result<()> {
        Ok(())
    }
}
