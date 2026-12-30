use rubbo::{ProviderBuilder, ConsumerBuilder, Registry, Protocol, Serialize};

#[rubbo::service]
trait HelloService {
    async fn say_hello(&self, name: String) -> String;
}

#[rubbo::reference(interface_name = "com.example.NextService", version = "1.0.0", group = "test_group")]
trait NextService: Send + Sync {
    async fn next_call(&self, msg: String) -> String;
}

struct HelloServiceImpl {
    // We use Arc to share the service reference safely
    next_service: std::sync::Arc<dyn NextService>, 
}

#[rubbo::service_impl(group = "test_group", version = "1.0.0", interface_name = "com.example.HelloService")]
impl HelloService for HelloServiceImpl {
    async fn say_hello(&self, name: String) -> String {
        println!("Intermediate Provider received: {}", name);
        
        let next_res = self.next_service.next_call(format!("Intermediate({})", name)).await.unwrap_or_else(|e| format!("Error: {}", e));
        format!("Intermediate -> {}", next_res)
    }
}

// We need to implement Send + Sync for the Trait object wrapper if not automatically
// Box<dyn NextService + Send + Sync> is fine.

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    
    // 1. Initialize Consumer to get NextService stub
    let consumer = ConsumerBuilder::new()
        .application("rubbo-intermediate-provider")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .serialization(Serialize::Fastjson)
        .reference::<dyn NextService>()
        .build()
        .await?;

    let next_service = consumer.reference::<dyn NextService>().await?;
    
    // 2. Initialize Provider
    let port = 5052;
    println!("Starting intermediate provider on port {}", port);

    ProviderBuilder::new()
        .service(HelloServiceImpl { next_service })
        .application("rubbo-intermediate-provider")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .protocol(Protocol::Triple)
        .serialization(Serialize::Fastjson)
        .port(port)
        .start()
        .await?;

    Ok(())
}
