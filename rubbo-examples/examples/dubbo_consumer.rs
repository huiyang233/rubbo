use rubbo::{ConsumerBuilder, Protocol};
use rubbo::reference;
use rubbo::Consumer;
use rubbo::Registry;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[rubbo::reference(interface_name = "com.example.EchoService", version = "1.0.0", group = "test_group", timeout = 3000)]
trait Echo {
    async fn echo(&self, msg: String) -> String;
}
pub async fn create_consumer(registry_url: &str) -> Consumer {
    ConsumerBuilder::new()
        .application("tr069-rs-consumer")
        .registry(Registry::Zookeeper(registry_url.to_string()))
        .protocol(Protocol::Dubbo)
        .reference::<dyn Echo>()
        .build()
        .await
        .expect("Failed to create Dubbo consumer")
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .init();
    let consumer = create_consumer("zookeeper://10.1.19.24:2898").await;
    let acs_server = consumer.reference::<dyn Echo>().await?;
    let ret = acs_server.echo("Hello, Rubbo!".to_string()).await;
    println!("doInform ret: {:?}", ret);
    Ok(())
}
