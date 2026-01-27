use rubbo::{ProviderBuilder, Registry, service_impl};

#[rubbo::service]
trait Echo {
    async fn echo(&self, msg: String) -> String;
}

struct EchoImpl;

#[rubbo::service_impl(group = "test_group", version = "1.0.0", name = "com.example.EchoService")]
impl Echo for EchoImpl {
    async fn echo(&self, msg: String) -> String {
        println!("Received echo request: {}", msg);
        format!("Echo: {}", msg)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    
    println!("Starting Dubbo provider on port 20880...");

    // Direct export on port 20880 (Dubbo default)
    ProviderBuilder::new()
        .service(EchoImpl)
        .application("dubbo-provider")
        // .registry(Registry::Zookeeper("zookeeper://127.0.0.1:2181".to_string()))
        .protocol(Protocol::Dubbo)
        .serialization(RubboSerialize::Fastjson)
        .port(20880)
        .start()
        .await?;

    Ok(())
}
