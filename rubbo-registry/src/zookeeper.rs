use async_trait::async_trait;
use rubbo_core::{Url, Result, Error};
use crate::{Registry, InstanceChange};
use zookeeper::{ZooKeeper, WatchedEvent, Watcher, CreateMode, Acl};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use futures::stream::Stream;
use futures::channel::mpsc;
use futures::SinkExt;
use tokio::sync::{Notify, watch};

struct NoOpWatcher;
impl Watcher for NoOpWatcher {
    fn handle(&self, _: WatchedEvent) {}
}

struct NotifyWatcher {
    notify: Arc<Notify>,
}

impl Watcher for NotifyWatcher {
    fn handle(&self, _event: WatchedEvent) {
        self.notify.notify_one();
    }
}

/// Validate that a ZooKeeper path segment does not contain traversal or separator characters.
fn validate_zk_segment(segment: &str) -> Result<()> {
    if segment.is_empty()
        || segment.contains('/')
        || segment.contains("..")
        || segment.contains('\0')
    {
        return Err(Error::InvalidArgument(format!(
            "Invalid ZooKeeper path segment: '{}'",
            segment
        )));
    }
    Ok(())
}

pub struct ZookeeperRegistry {
    zk: Arc<Mutex<ZooKeeper>>,
    subscriptions: Arc<Mutex<HashMap<Url, watch::Sender<bool>>>>,
}

impl ZookeeperRegistry {
    pub fn new(addr: &str) -> Result<Self> {
        let zk = ZooKeeper::connect(addr, Duration::from_secs(5), NoOpWatcher)
            .map_err(|e| Error::Registry(format!("ZK connect error: {}", e)))?;
        Ok(Self {
            zk: Arc::new(Mutex::new(zk)),
            subscriptions: Arc::new(Mutex::new(HashMap::new())),
        })
    }
}

#[async_trait]
impl Registry for ZookeeperRegistry {
    async fn register(&self, url: Url) -> Result<()> {
        let interface = url
            .get_param("interface")
            .cloned()
            .unwrap_or_else(|| url.path.clone());
        validate_zk_segment(&interface)?;
        let providers_path = format!("/dubbo/{}/providers", interface);

        let zk_clone = self.zk.clone();
        tokio::task::spawn_blocking(move || {
            let zk = zk_clone.lock().unwrap_or_else(|e| e.into_inner());
            let _ = zk.create(
                "/dubbo",
                vec![],
                Acl::open_unsafe().clone(),
                CreateMode::Persistent,
            );
            let _ = zk.create(
                &format!("/dubbo/{}", interface),
                vec![],
                Acl::open_unsafe().clone(),
                CreateMode::Persistent,
            );
            let _ = zk.create(
                &providers_path,
                vec![],
                Acl::open_unsafe().clone(),
                CreateMode::Persistent,
            );

            let url_str = url.to_string();
            let encoded_url = urlencoding::encode(&url_str);
            let node_path = format!("{}/{}", providers_path, encoded_url);

            if zk.exists(&node_path, false).is_ok_and(|s| s.is_some()) {
                let _ = zk.delete(&node_path, None);
            }

            zk.create(
                &node_path,
                vec![],
                Acl::open_unsafe().clone(),
                CreateMode::Ephemeral,
            )
            .map_err(|e| Error::Registry(format!("ZK create error: {}", e)))
        })
        .await
        .map_err(|e| Error::Registry(format!("ZK task join error: {}", e)))??;

        Ok(())
    }

    async fn unregister(&self, url: Url) -> Result<()> {
        let interface = url
            .get_param("interface")
            .cloned()
            .unwrap_or_else(|| url.path.clone());
        validate_zk_segment(&interface)?;
        let providers_path = format!("/dubbo/{}/providers", interface);
        let zk_clone = self.zk.clone();

        tokio::task::spawn_blocking(move || {
            let zk = zk_clone.lock().unwrap_or_else(|e| e.into_inner());
            let url_str = url.to_string();
            let encoded_url = urlencoding::encode(&url_str);
            let node_path = format!("{}/{}", providers_path, encoded_url);

            zk.delete(&node_path, None)
                .map_err(|e| Error::Registry(format!("ZK delete error: {}", e)))
        })
        .await
        .map_err(|e| Error::Registry(format!("ZK task join error: {}", e)))??;

        Ok(())
    }

    async fn subscribe(
        &self,
        url: Url,
    ) -> Result<Box<dyn Stream<Item = InstanceChange> + Send + Unpin>> {
        let interface = url
            .get_param("interface")
            .cloned()
            .unwrap_or_else(|| url.path.clone());
        validate_zk_segment(&interface)?;
        let providers_path = format!("/dubbo/{}/providers", interface);
        let zk_clone = self.zk.clone();

        let (mut tx, rx) = mpsc::channel(256);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);

        {
            let mut subs = self.subscriptions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = subs.insert(url, cancel_tx) {
                let _ = prev.send(true);
            }
        }

        tokio::spawn(async move {
            let mut known_providers: HashSet<String> = HashSet::new();
            let notify = Arc::new(Notify::new());

            loop {
                if *cancel_rx.borrow() || tx.is_closed() {
                    break;
                }

                let watcher = NotifyWatcher {
                    notify: notify.clone(),
                };
                let providers_result = tokio::task::spawn_blocking({
                    let zk = zk_clone.clone();
                    let path = providers_path.clone();
                    move || {
                        let guard = zk.lock().unwrap_or_else(|e| e.into_inner());
                        guard.get_children_w(&path, watcher)
                    }
                })
                .await;

                match providers_result {
                    Ok(Ok(children)) => {
                        let current_providers: HashSet<String> = children.into_iter().collect();

                        for child in &current_providers {
                            if !known_providers.contains(child) {
                                let decoded =
                                    urlencoding::decode(child).unwrap_or(child.clone().into());
                                if let Ok(u) = Url::parse(&decoded)
                                    && let Err(e) = tx.send(InstanceChange::Upsert { url: u }).await
                                {
                                    tracing::debug!("ZK subscriber receiver dropped: {}", e);
                                    return;
                                }
                            }
                        }

                        for child in &known_providers {
                            if !current_providers.contains(child) {
                                let decoded =
                                    urlencoding::decode(child).unwrap_or(child.clone().into());
                                if let Ok(u) = Url::parse(&decoded)
                                    && let Err(e) = tx.send(InstanceChange::Remove { url: u }).await
                                {
                                    tracing::debug!("ZK subscriber receiver dropped: {}", e);
                                    return;
                                }
                            }
                        }

                        known_providers = current_providers;
                    }
                    Ok(Err(e)) => {
                        tracing::debug!("ZK get_children_w error (path might not exist): {}", e);
                    }
                    Err(e) => {
                        tracing::error!("ZK spawn_blocking join error: {}", e);
                        break;
                    }
                }

                // Wait for ZooKeeper watcher notification, cancellation, or fallback resync timer
                tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            break;
                        }
                    }
                    _ = notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(15)) => {}
                }
            }
        });

        Ok(Box::new(rx))
    }

    async fn unsubscribe(&self, url: Url) -> Result<()> {
        let mut subs = self.subscriptions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cancel_tx) = subs.remove(&url) {
            let _ = cancel_tx.send(true);
        }
        Ok(())
    }
}
