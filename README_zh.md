[English](README.md) | [中文](README_zh.md)

# Rubbo 🦀🚀

Rubbo 是一个高性能的 Rust RPC 框架，旨在与 [Dubbo 3.0](https://dubbo.apache.org/) 生态系统完全兼容。它利用 Triple 协议（基于 gRPC/HTTP2），并支持使用 Nacos 进行服务发现，实现与 Java Dubbo 应用的无缝互操作。

## 特性

- **Triple 协议**：完全兼容 Dubbo 3.0 Triple 协议。
- **服务发现**：内置 Nacos 注册中心支持。
- **宏支持**：易于使用的属性宏，用于定义服务和引用。
- **高性能**：基于 `tokio` 和 `hyper` 构建，实现异步 I/O。
- **互操作性**：开箱即用，支持与 Java Dubbo 提供者和消费者互通。
- **负载均衡**：可插拔的负载均衡策略（默认：轮询 RoundRobin）。

## 支持的协议与序列化

| 类别 | 类型 | 说明 | Feature Flag |
| :--- | :--- | :--- | :--- |
| **协议** | **Triple** | 基于 HTTP/2 和 gRPC，完全兼容 Dubbo 3.0。 | - |
| **序列化** | **FastJSON** | 默认的文本 JSON 序列化。 | `fastjson` (默认开启) |
| **序列化** | **FastJSON2** | 高性能二进制 JSONB 格式（Dubbo 3 默认推荐）。 | `fastjson2` |
| **序列化** | **Hessian2** | 标准二进制序列化。 | `hessian2` |
| **序列化** | **Protobuf** | 零 `.proto` 自动映射标准 Protobuf3 二进制格式（适合 Rust ↔ Rust Triple RPC）。 | `protobuf` |

> **关于旧版 Dubbo 2 协议**：`main` 分支仅维护 **Apache Dubbo 3（Triple 协议）**。如仍需兼容已停止维护的 **Dubbo 2** 协议，请切换至归档分支 [`dubbo2`](https://github.com/huiyang233/rubbo/tree/dubbo2)（该分支已冻结，不再更新）。

## 快速开始

### 前置条件

- Rust（最新稳定版）
- Nacos Server（运行在 127.0.0.1:8848 或可配置）

> **Nacos 注册中心 URL 配置**：支持用户名密码鉴权、命名空间、分组以及集群多节点配置：
> `nacos://username:password@127.0.0.1:8848?namespace=xxxx&group=DEFAULT_GROUP`（也支持 `?username=...&password=...` 参数形式，密码包含特殊字符时请进行 URL 编码）。

### 定义服务

使用 `#[rubbo::service]` 宏定义你的服务接口：

```rust
#[rubbo::service]
trait HelloService {
    async fn say_hello(&self, name: String) -> String;
}
```

### 实现 Provider

实现服务并启动 Provider：

```rust
use rubbo::{ProviderBuilder, Registry, Protocol, Serialize};

struct HelloServiceImpl;

#[rubbo::service_impl(group = "test_group", version = "1.0.0", interface_name = "com.example.HelloService")]
impl HelloService for HelloServiceImpl {
    async fn say_hello(&self, name: String) -> String {
        format!("Hello, {}!", name)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();

    rubbo::ProviderBuilder::new()
        .service(HelloServiceImpl)
        .application("rubbo-provider-example")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .protocol(Protocol::Triple)
        .serialization(Serialize::Fastjson2)
        .port(50051)
        .start()
        .await?;
    Ok(())
}
```

### 实现 Consumer

创建 Consumer 以调用服务：

```rust
use rubbo::{ConsumerBuilder, Registry, Serialize};

#[rubbo::reference(interface_name = "com.example.HelloService", version = "1.0.0", group = "test_group")]
trait HelloService {
    async fn say_hello(&self, name: String) -> String;
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();

    let consumer = ConsumerBuilder::new()
        .application("rubbo-consumer-example")
        .registry(Registry::Nacos("nacos://127.0.0.1:8848".to_string()))
        .serialization(Serialize::Fastjson2)
        .reference::<dyn HelloService>()
        .build()
        .await?;

    let service = consumer.reference::<dyn HelloService>().await?;
    let response = service.say_hello("World".to_string()).await?;
    println!("Response: {}", response);
    Ok(())
}
```

## 基准测试 (Benchmark)

我们提供了一个内置的基准测试工具来衡量 Rubbo 的性能。

### 环境
- **操作系统**: macOS
- **协议**: Triple (HTTP/2)
- **注册中心**: Nacos (本地)
- **序列化**: FastJSON
- **机器**: 本地开发机

### 运行基准测试

1. **启动 Nacos Server**（确保运行在 8848 端口）
2. **启动 Benchmark Provider**:
   ```bash
   cargo run --release --example benchmark_provider
   ```
3. **运行 Benchmark Consumer**:
   ```bash
   BENCH_CONCURRENCY=50 BENCH_REQUESTS=20000 cargo run --release --example benchmark_consumer
   ```

### 结果

| 指标 | 值 |
|--------|-------|
| **并发数** | 50 线程 |
| **总请求数** | 20,000 |
| **QPS** | **~26,384** |
| **平均延迟** | **1.88 ms** |
| **成功率** | 100% |

*注意：结果可能因硬件和网络条件而异。*

## 许可证

MIT
