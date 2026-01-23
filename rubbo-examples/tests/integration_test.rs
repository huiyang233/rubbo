use async_trait::async_trait;
use rubbo_core::{Invoker, Request, Response, Result, Url, RegistryUrl, RpcProtocol};
use rubbo_rpc::TripleProtocol;
use rubbo_registry::{Registry, NacosRegistry, InstanceChange};
use rubbo_serialization::{Serialization, FastJsonSerialization};
use std::sync::Arc;
use tokio::time::{sleep, Duration};
use futures::StreamExt;
use serde::{Serialize, Deserialize};

#[derive(Serialize, Deserialize, Debug)]
struct HelloArgs {
    name: String,
}

struct MyService;

#[async_trait]
impl Invoker for MyService {
    async fn invoke(&self, req: Request) -> Result<Response> {
        println!("Server received request: {:?}", req);
        if req.method_name == "say_hello" {
            let serializer = FastJsonSerialization::new();
            let args: HelloArgs = serializer.deserialize(&req.args[0])?;
            let reply = format!("Hello, {}!", args.name);
            let reply_bytes = serializer.serialize(&reply)?;
            Ok(Response::ok(reply_bytes))
        } else {
            Ok(Response::error("Method not found".to_string()))
        }
    }

    fn url(&self) -> &Url {
        // Dummy implementation, not used in this test setup as we wrap it
        unimplemented!()
    }
}

// Wrapper to hold URL
struct InvokerWrapper {
    inner: Arc<MyService>,
    url: Url,
}

#[async_trait]
impl Invoker for InvokerWrapper {
    async fn invoke(&self, req: Request) -> Result<Response> {
        self.inner.invoke(req).await
    }
    fn url(&self) -> &Url {
        &self.url
    }
}

#[tokio::test]
async fn test_triple_integration() {
    // 1. Setup Server
    let service_name = "com.example.HelloService";
    let port = 8899;
    let host = "127.0.0.1";
    
    let mut url = Url::new("triple", host, port);
    url.path = service_name.to_string();
    url.add_param("interface", service_name);
    url.add_param("serialization", "fastjson");

    let my_service = Arc::new(MyService);
    let invoker = Arc::new(Box::new(InvokerWrapper {
        inner: my_service,
        url: url.clone(),
    }) as Box<dyn Invoker>);

    let protocol = TripleProtocol;
    
    // Export service
    protocol.export(invoker).await.expect("Export failed");
    
    // Register to Nacos
    // Note: Ensure local Nacos is running on 8848
    let registry_url = RegistryUrl::new("nacos", "127.0.0.1", 8848);
    let registry = NacosRegistry::new(&registry_url).expect("Create registry failed");
    
    registry.register(url.clone()).await.expect("Register failed");
    
    println!("Service registered");
    
    // 2. Client Side
    
    // Subscribe
    let subscribe_url = url.clone();
    // Usually subscribe url might have different params, but for Nacos it matches service_name
    let mut stream = registry.subscribe(subscribe_url).await.expect("Subscribe failed");
    
    println!("Subscribed, waiting for events...");
    
    // Wait for event
    let mut target_url = None;
    
    // Give some time for discovery
    let timeout = sleep(Duration::from_secs(10));
    tokio::pin!(timeout);
    
    loop {
        tokio::select! {
            Some(change) = stream.next() => {
                println!("Received change: {:?}", change);
                match change {
                    InstanceChange::Upsert { url } => {
                        target_url = Some(url);
                        break;
                    }
                    _ => {}
                }
            }
            _ = &mut timeout => {
                break;
            }
        }
    }
    
    assert!(target_url.is_some(), "Service discovery timed out");
    let target_url = target_url.unwrap();
    println!("Discovered service at: {:?}", target_url);
    
    // Create Proxy
    let client_invoker = protocol.refer(target_url).await.expect("Refer failed");
    
    // Invoke
    let serializer = FastJsonSerialization::new();
    let args = HelloArgs { name: "Rubbo".to_string() };
    let args_bytes = serializer.serialize(&args).expect("Serialize args failed");
    
    let req = Request {
        service_name: service_name.to_string(),
        method_name: "say_hello".to_string(),
        version: "1.0.0".to_string(),
        args: vec![args_bytes],
        context: Default::default(),
    };
    
    let resp = client_invoker.invoke(req).await.expect("Invoke failed");
    
    assert!(resp.exception.is_none());
    assert!(resp.value.is_some());
    
    let reply: String = serializer.deserialize(&resp.value.unwrap()).expect("Deserialize reply failed");
    assert_eq!(reply, "Hello, Rubbo!");
    
    println!("Integration test passed!");
    
    // Cleanup
    registry.unregister(url).await.unwrap();
}
