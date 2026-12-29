use rubbo::{ProviderBuilder, Registry, Protocol, Serialize};

#[rubbo::service]
trait BenchmarkService {
    async fn hello(&self, msg: String) -> String;
}

struct BenchmarkServiceImpl;

#[rubbo::service_impl(group = "benchmark", version = "1.0.0", interface_name = "com.example.BenchmarkService")]
impl BenchmarkService for BenchmarkServiceImpl {
    async fn hello(&self, msg: String) -> String {
        // Simple echo, minimal overhead
        msg
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // No logging for benchmark provider to maximize performance
    
    let port = std::env::args()
        .nth(1)
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(5052);

    println!("Starting benchmark provider on port {}", port);

    ProviderBuilder::new()
        .service(BenchmarkServiceImpl)
        .application("benchmark-provider")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .protocol(Protocol::Triple)
        .serialization(Serialize::Fastjson2)
        .port(port)
        .start()
        .await?;

    Ok(())
}
