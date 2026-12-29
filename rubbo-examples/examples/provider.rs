use rubbo::{ProviderBuilder, Registry, Protocol, Serialize as RubboSerialize};
use serde::{Serialize, Deserialize};

#[derive(Serialize, Deserialize, Debug)]
struct HelloArgs{
    name: String,
    age: Option<i32>,
    height: Option<f32>,
}


#[rubbo::service]
trait HelloService {
    async fn test_hello(&self, name: String, args: HelloArgs,i:i32,integer:i32) -> String;
    async fn test_float(&self, f: f32, floatt: f32) -> HelloArgs;
}

struct GreeterImpl;

#[rubbo::service_impl(group = "test_group", version = "1.0.0", interface_name = "com.example.HelloService")]
impl HelloService for GreeterImpl {
    async fn test_hello(&self, name: String, args: HelloArgs,i:i32,integer:i32) -> String {
        println!("Received test_hello request: {} {:?} {:?} {:?}", name, args,i,integer);
        format!("Hello, {}!", name)
    }
    async fn test_float(&self, f: f32, floatt: f32) -> HelloArgs {
        println!("Received test_float request: {} {:?}", f,floatt);
        HelloArgs{
            name: format!("f:{};floatt:{}",f,floatt),
            age: Some(18),
            height: Some(1.8f32),
        }
    }
}

#[rubbo::service]
trait Echo {
    async fn echo(&self, msg: String) -> String;
}

struct EchoImpl;

#[rubbo::service_impl(group = "test_group", version = "1.0.0", interface_name = "com.example.EchoService")]
impl Echo for EchoImpl {
    async fn echo(&self, msg: String) -> String {
        println!("Received echo request: {}", msg);
        format!("Echo: {}", msg)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize logger if needed (e.g. env_logger::init())
    tracing_subscriber::fmt::init();
    let port = std::env::args()
        .nth(1)
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(5051);

    println!("Starting provider on port {}", port);

    ProviderBuilder::new()
        .service(GreeterImpl)
        .service(EchoImpl)
        .application("multi-service-provider")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .protocol(Protocol::Triple)
        .serialization(RubboSerialize::Fastjson2)
        .port(port)
        .start()
        .await?;

    Ok(())
}
