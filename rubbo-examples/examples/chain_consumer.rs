use rubbo::{ConsumerBuilder, Registry, Serialize};

#[rubbo::reference(interface_name = "com.example.HelloService", version = "1.0.0", group = "test_group")]
trait HelloService {
    async fn say_hello(&self, name: String) -> String;
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    
    let consumer = ConsumerBuilder::new()
        .application("rubbo-chain-consumer")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .serialization(Serialize::Fastjson)
        .reference::<dyn HelloService>()
        .build()
        .await?;

    let hello_service = consumer.reference::<dyn HelloService>().await?;

    println!("Invoking chain...");

    let response = hello_service.say_hello("ChainTest".to_string()).await?;
    println!("Chain Response: {}", response);

    // Wait for Ctrl+C
    tokio::signal::ctrl_c().await?;
    Ok(())
}
