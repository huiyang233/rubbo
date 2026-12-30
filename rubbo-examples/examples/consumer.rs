use rubbo::{ConsumerBuilder, Registry, Serialize as RubboSerialize};
use serde::{Serialize, Deserialize};


#[derive(Serialize, Deserialize, Debug)]
struct HelloArgs{
    name: String,
    age: Option<i32>,
    height: Option<f32>,
}

#[rubbo::reference(interface_name = "com.example.HelloService", version = "1.0.0", group = "test_group", timeout = 3000)]
trait HelloService {
    #[allow(dead_code)]
    async fn test_hello(&self, name: String, args: HelloArgs,i:i32,integer:i32) -> String;
    async fn test_float(&self, f: f32, floatt: f32) -> HelloArgs;
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Enable tracing if desired
    tracing_subscriber::fmt::init();

    let consumer = ConsumerBuilder::new()
        .application("rubbo-consumer-example")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .serialization(RubboSerialize::Fastjson2)
        .reference::<dyn HelloService>()
        .build()
        .await?;

    println!("Consumer started, service pre-fetched...");

    let hello_service = consumer.reference::<dyn HelloService>().await?;

    println!("Invoking...");
    for i in 0..10 {
        let _name = format!("Rubbo Consumer {}", i);
    
        // let response = hello_service.test_hello(name.clone(), HelloArgs{name: name.clone()},i,i32::MAX).await?;
        let response = hello_service.test_float(1.1, 2.0).await?;
        println!("Response {}: {:?}", i, response);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }

    Ok(())
}
