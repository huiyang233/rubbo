use rubbo::{ConsumerBuilder, Registry, Serialize};
use rubbo::cluster::RandomLoadBalance;

#[rubbo::reference(interface_name = "com.example.HelloService", version = "1.0.0", group = "test_group")]
trait HelloService {
    async fn say_hello(&self, name: String) -> String;
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    
    // Explicitly configure RandomLoadBalance
    let consumer = ConsumerBuilder::new()
        .application("rubbo-consumer-custom-lb")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .serialization(Serialize::Fastjson)
        .load_balance(RandomLoadBalance) // Use Random instead of default RoundRobin
        .reference::<dyn HelloService>()
        .build()
        .await?;

    let hello_service = consumer.reference::<dyn HelloService>().await?;

    println!("Invoking with RandomLoadBalance...");

    for i in 0..5 {
        let response = hello_service.say_hello(format!("LB_Test_{}", i)).await?;
        println!("Response {}: {}", i, response);
    }
tokio::signal::ctrl_c().await?;
    Ok(())
}
