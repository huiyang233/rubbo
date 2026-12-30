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

#[tokio::test]
async fn test_missing_explicit_serialization_rejected_at_startup() {
    // Provider without explicit serialization must fail fast at startup
    let prov_err = ProviderBuilder::new()
        .service(MathServiceImpl)
        .application("no-ser-provider")
        .host("127.0.0.1")
        .port(15091)
        .start_with_shutdown(async {})
        .await
        .unwrap_err();
    assert!(
        prov_err.to_string().contains("explicitly configured"),
        "unexpected provider err: {}",
        prov_err
    );

    // Consumer without explicit serialization must fail fast at build
    let cons_err = match ConsumerBuilder::new()
        .application("no-ser-consumer")
        .url("127.0.0.1:15091", None)
        .reference::<dyn MathServiceRef>()
        .build()
        .await
    {
        Ok(_) => panic!("expected consumer build to fail without explicit serialization"),
        Err(e) => e,
    };
    assert!(
        cons_err.to_string().contains("explicitly configured"),
        "unexpected consumer err: {}",
        cons_err
    );
}

#[cfg(all(feature = "fastjson", feature = "fastjson2", feature = "protobuf"))]
#[tokio::test]
async fn test_provider_multi_serialization_whitelist_allows_configured_and_rejects_unlisted() {
    let port = 15092;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    // Provider explicitly allows ONLY [Fastjson2, Protobuf] (Fastjson is compiled in, but NOT allowed!)
    let server_handle = tokio::spawn(async move {
        ProviderBuilder::new()
            .service(MathServiceImpl)
            .application("multi-ser-provider")
            .host("127.0.0.1")
            .port(port)
            .prefer_serialization([Serialize::Fastjson2, Serialize::Protobuf])
            .access_log(false)
            .start_with_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    // 1. Fastjson2 client -> ALLOWED
    let c_fj2 = ConsumerBuilder::new()
        .application("c-fj2")
        .url(&format!("127.0.0.1:{}", port), None)
        .serialization(Serialize::Fastjson2)
        .access_log(false)
        .reference::<dyn MathServiceRef>()
        .build()
        .await
        .unwrap();
    assert_eq!(
        c_fj2.get_reference::<dyn MathServiceRef>().unwrap().add(10, 20).await.unwrap(),
        30
    );

    // 2. Protobuf client -> ALLOWED (same provider simultaneously serves both!)
    let c_pb = ConsumerBuilder::new()
        .application("c-pb")
        .url(&format!("127.0.0.1:{}", port), None)
        .serialization(Serialize::Protobuf)
        .access_log(false)
        .reference::<dyn MathServiceRef>()
        .build()
        .await
        .unwrap();
    assert_eq!(
        c_pb.get_reference::<dyn MathServiceRef>().unwrap().add(100, 23).await.unwrap(),
        123
    );

    // 3. Fastjson client -> REJECTED by provider whitelist even though `fastjson` feature is enabled!
    let c_json = ConsumerBuilder::new()
        .application("c-json")
        .url(&format!("127.0.0.1:{}", port), None)
        .serialization(Serialize::Fastjson)
        .access_log(false)
        .reference::<dyn MathServiceRef>()
        .build()
        .await
        .unwrap();
    let err = c_json
        .get_reference::<dyn MathServiceRef>()
        .unwrap()
        .add(1, 2)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("not allowed by provider"),
        "expected whitelist rejection error, got: {}",
        err
    );

    let _ = shutdown_tx.send(());
    server_handle.await.unwrap();
}

#[cfg(feature = "fastjson2")]
#[tokio::test]
async fn test_dubbo_protocol_fastjson2_e2e_and_protobuf_rejected() {
    let port = 20891;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    // Protocol::Dubbo + Protobuf must be rejected at startup
    #[cfg(feature = "protobuf")]
    {
        let err = ProviderBuilder::new()
            .service(MathServiceImpl)
            .protocol(rubbo::Protocol::Dubbo)
            .serialization(Serialize::Protobuf)
            .start_with_shutdown(async {})
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Protocol::Triple"),
            "expected Triple-only error for Protobuf on Dubbo protocol, got: {}",
            err
        );
    }

    let server_handle = tokio::spawn(async move {
        ProviderBuilder::new()
            .service(MathServiceImpl)
            .application("dubbo2-fj2-provider")
            .protocol(rubbo::Protocol::Dubbo)
            .serialization(Serialize::Fastjson2)
            .host("127.0.0.1")
            .port(port)
            .access_log(false)
            .start_with_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    let consumer = ConsumerBuilder::new()
        .application("dubbo2-fj2-consumer")
        .protocol(rubbo::Protocol::Dubbo)
        .url(&format!("127.0.0.1:{}", port), None)
        .serialization(Serialize::Fastjson2)
        .access_log(false)
        .reference::<dyn MathServiceRef>()
        .build()
        .await
        .unwrap();

    let math = consumer.get_reference::<dyn MathServiceRef>().unwrap();
    assert_eq!(math.add(19, 23).await.unwrap(), 42);
    let neg_err = math.add(-10, 55).await.unwrap_err();
    assert!(neg_err.to_string().contains("negative inputs not allowed"));

    let _ = shutdown_tx.send(());
    server_handle.await.unwrap();
}
