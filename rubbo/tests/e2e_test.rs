use rubbo::{ConsumerBuilder, Error, Protocol, ProviderBuilder, Result, Serialize};
use tokio::sync::oneshot;

#[rubbo::service]
trait MathService {
    async fn add(&self, a: i32, b: i32) -> Result<i32>;
    async fn ping(&self);
    async fn echo_trace_id(&self) -> Result<String>;
}

struct MathServiceImpl;

#[rubbo::service_impl(group = "e2e", version = "1.0.0", interface_name = "com.example.MathService")]
impl MathService for MathServiceImpl {
    async fn add(&self, a: i32, b: i32) -> Result<i32> {
        if a < 0 || b < 0 {
            return Err(Error::InvalidArgument("negative inputs not allowed".to_string()));
        }
        Ok(a + b)
    }

    async fn ping(&self) {
        // unit return type works without any unsafe transmute
    }

    async fn echo_trace_id(&self) -> Result<String> {
        // Verify spawn_traced inside a provider handler also preserves trace_id
        let tid = rubbo::context::spawn_traced(async {
            rubbo::context::current_trace_id().unwrap_or_default()
        })
        .await
        .unwrap();
        Ok(tid)
    }
}

#[rubbo::reference(interface_name = "com.example.MathService", version = "1.0.0", group = "e2e", timeout = 3000)]
trait MathServiceRef {
    async fn add(&self, a: i32, b: i32) -> Result<i32>;
    async fn ping(&self);
    async fn echo_trace_id(&self) -> Result<String>;
}

#[tokio::test]
async fn test_triple_direct_e2e_with_result_and_graceful_shutdown() {
    let port = 15051;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let server_handle = tokio::spawn(async move {
        ProviderBuilder::new()
            .service(MathServiceImpl)
            .application("e2e-provider")
            .host("127.0.0.1")
            .port(port)
            .protocol(Protocol::Triple)
            .serialization(Serialize::Fastjson)
            .access_log(false)
            .start_with_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    let consumer = ConsumerBuilder::new()
        .application("e2e-consumer")
        .url(&format!("127.0.0.1:{}", port), None)
        .protocol(Protocol::Triple)
        .serialization(Serialize::Fastjson)
        .access_log(false)
        .reference::<dyn MathServiceRef>()
        .build()
        .await
        .unwrap();

    let svc = consumer.get_reference::<dyn MathServiceRef>().unwrap();

    // Normal call
    assert_eq!(svc.add(10, 32).await.unwrap(), 42);

    // Native Result business error propagation
    let err = svc.add(-1, 5).await.unwrap_err();
    assert!(err.to_string().contains("negative inputs not allowed"), "unexpected err: {}", err);

    // Unit return type call
    svc.ping().await.unwrap();

    // W3C traceparent -> spawn_traced -> Triple RPC -> Provider spawn_traced (even with access_log=false)
    let tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let echoed = rubbo::context::with_traceparent(tp, async {
        let svc = svc.clone();
        rubbo::context::spawn_traced(async move { svc.echo_trace_id().await.unwrap() })
            .await
            .unwrap()
    })
    .await;
    assert_eq!(echoed, "4bf92f3577b34da6a3ce929d0e0e4736");

    // Graceful shutdown
    let _ = shutdown_tx.send(());
    server_handle.await.unwrap();
}

#[cfg(feature = "protobuf")]
#[tokio::test]
async fn test_triple_protobuf_direct_e2e_concurrent_requests() {
    let port = 15080;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let server_handle = tokio::spawn(async move {
        ProviderBuilder::new()
            .service(MathServiceImpl)
            .application("e2e-triple-pb-provider")
            .host("127.0.0.1")
            .port(port)
            .protocol(Protocol::Triple)
            .serialization(Serialize::Protobuf)
            .access_log(false)
            .start_with_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    let consumer = ConsumerBuilder::new()
        .application("e2e-triple-pb-consumer")
        .url(&format!("127.0.0.1:{}", port), None)
        .protocol(Protocol::Triple)
        .serialization(Serialize::Protobuf)
        .access_log(false)
        .reference::<dyn MathServiceRef>()
        .build()
        .await
        .unwrap();

    let svc = consumer.get_reference::<dyn MathServiceRef>().unwrap();

    // Fire 20 concurrent calls over Triple HTTP/2 with schema-less Protobuf3 serialization
    let mut handles = Vec::new();
    for i in 0..20 {
        let svc = svc.clone();
        handles.push(tokio::spawn(async move {
            let res = svc.add(i, 100).await.unwrap();
            assert_eq!(res, i + 100);
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    let _ = shutdown_tx.send(());
    server_handle.await.unwrap();
}
