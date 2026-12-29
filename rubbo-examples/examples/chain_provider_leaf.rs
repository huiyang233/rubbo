use rubbo::{ProviderBuilder, Registry, Protocol, Serialize};

#[rubbo::service]
trait NextService {
    async fn next_call(&self, msg: String) -> String;
}

struct NextServiceImpl;

#[rubbo::service_impl(group = "test_group", version = "1.0.0", interface_name = "com.example.NextService")]
impl NextService for NextServiceImpl {
    async fn next_call(&self, msg: String) -> String {
        println!("Leaf Provider received: {}", msg);
        // Trace ID should be logged by the framework's AccessLogFilter
        format!("Leaf processed: {}", msg)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    
    // Port 5053 for leaf
    let port = 5053;
    println!("Starting leaf provider on port {}", port);

    ProviderBuilder::new()
        .service(NextServiceImpl)
        .application("rubbo-leaf-provider")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .protocol(Protocol::Triple)
        .serialization(Serialize::Fastjson)
        .port(port)
        .start()
        .await?;

    Ok(())
}
