use async_trait::async_trait;
use bytes::{BufMut, Bytes, BytesMut};
use rubbo_core::{Error, Invoker, Request, Response, Result, RpcProtocol, Url};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use prost::Message;
use tokio::net::TcpListener;
use tokio::sync::{watch, Semaphore};
use tonic::client::Grpc;
use tonic::server::UnaryService;
use tonic::transport::Channel;
use tonic::{Code, Status};
use tower::Service;
use hyper::server::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;

pub mod codec;
use codec::BytesCodec;

/// Inline Protobuf definitions matching `proto/triple_wrapper.proto`
/// (avoids external `protoc` build dependency while preserving exact wire format).
pub mod proto {
    use bytes::Bytes;

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct TripleRequestWrapper {
        #[prost(string, tag = "1")]
        pub serialize_type: ::prost::alloc::string::String,
        #[prost(bytes = "bytes", repeated, tag = "2")]
        pub args: ::prost::alloc::vec::Vec<Bytes>,
        #[prost(string, repeated, tag = "3")]
        pub arg_types: ::prost::alloc::vec::Vec<::prost::alloc::string::String>,
    }

    #[derive(Clone, PartialEq, ::prost::Message)]
    pub struct TripleResponseWrapper {
        #[prost(string, tag = "1")]
        pub serialize_type: ::prost::alloc::string::String,
        #[prost(bytes = "bytes", tag = "2")]
        pub data: Bytes,
        #[prost(string, tag = "3")]
        pub r#type: ::prost::alloc::string::String,
    }
}
use proto::{TripleRequestWrapper, TripleResponseWrapper};

const DEFAULT_MAX_CONNECTIONS: usize = 4096;
const DEFAULT_MAX_CONCURRENT_STREAMS: u32 = 256;
const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 5;

pub struct TripleProtocol;

#[async_trait]
impl RpcProtocol for TripleProtocol {
    type Invoker = TripleInvoker;

    async fn export(&self, invoker: Arc<dyn Invoker>) -> Result<()> {
        let (_tx, rx) = watch::channel(false);
        // Keep sender alive indefinitely for legacy `export` calls without shutdown signal.
        std::mem::forget(_tx);
        self.export_with_shutdown(invoker, rx).await
    }

    async fn export_with_shutdown(
        &self,
        invoker: Arc<dyn Invoker>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<()> {
        let url = invoker.url();
        let addr_str = if url.host.contains(':') && !url.host.starts_with('[') {
            format!("[{}]:{}", url.host, url.port)
        } else {
            format!("{}:{}", url.host, url.port)
        };
        let addr: SocketAddr = addr_str
            .parse()
            .map_err(|e| Error::InvalidArgument(format!("Parse addr error '{}': {}", addr_str, e)))?;

        let max_conns = url
            .get_param("max_connections")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(DEFAULT_MAX_CONNECTIONS);

        tracing::debug!("Exporting service on Triple protocol: {}", addr);

        let listener = TcpListener::bind(addr)
            .await
            .map_err(Error::Io)?;
        let conn_semaphore = Arc::new(Semaphore::new(max_conns));

        // Pre-parse provider serialization whitelist once at startup (zero-alloc on hot path).
        let mut allowed_list: Vec<String> = Vec::new();
        if let Some(pref) = url.get_param("prefer.serialization") {
            for s in pref.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !allowed_list.iter().any(|x| x == s) {
                    allowed_list.push(s.to_string());
                }
            }
        }
        if let Some(primary) = url.get_param("serialization").map(|s| s.trim()).filter(|s| !s.is_empty())
            && !allowed_list.iter().any(|x| x == primary)
        {
            allowed_list.push(primary.to_string());
        }
        let allowed_serializations = Arc::new(allowed_list);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            tracing::info!("Triple server on {} shutting down", addr);
                            break;
                        }
                    }
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, peer_addr)) => {
                                let _ = stream.set_nodelay(true);
                                let Ok(permit) = conn_semaphore.clone().try_acquire_owned() else {
                                    tracing::warn!("Triple server max connections ({}) reached, dropping {}", max_conns, peer_addr);
                                    drop(stream);
                                    continue;
                                };
                                let io = TokioIo::new(stream);
                                let service = TripleServer {
                                    invoker: invoker.clone(),
                                    allowed_serializations: allowed_serializations.clone(),
                                };

                                tokio::spawn(async move {
                                    let _permit = permit;
                                    let hyper_service = TowerToHyperService::new(service);
                                    let mut builder = http2::Builder::new(TokioExecutor::new());
                                    builder.max_concurrent_streams(DEFAULT_MAX_CONCURRENT_STREAMS);
                                    if let Err(err) = builder.serve_connection(io, hyper_service).await {
                                        tracing::debug!("Triple connection closed ({}): {:?}", peer_addr, err);
                                    }
                                });
                            }
                            Err(e) => {
                                tracing::error!("Triple accept error: {}", e);
                            }
                        }
                    }
                }
            }
        });

        Ok(())
    }

    async fn refer(&self, url: Url) -> Result<Arc<Self::Invoker>> {
        let scheme = if url.get_param("tls").is_some_and(|v| v == "true") {
            "https"
        } else {
            "http"
        };
        let host = if url.host.contains(':') && !url.host.starts_with('[') {
            format!("[{}]", url.host)
        } else {
            url.host.clone()
        };
        let endpoint = format!("{}://{}:{}", scheme, host, url.port);
        let channel = tonic::transport::Endpoint::from_shared(endpoint)
            .map_err(|e| Error::InvalidArgument(e.to_string()))?
            .connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS))
            .tcp_nodelay(true)
            .connect_lazy();

        Ok(Arc::new(TripleInvoker { url, channel }))
    }
}

/// Split JVM descriptor string (e.g. `Ljava/lang/String;I`) into individual Triple arg type strings.
fn parse_jvm_arg_types(sig: &str) -> Vec<String> {
    let mut types = Vec::new();
    let bytes = sig.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'L' => {
                if let Some(end) = sig[i..].find(';') {
                    let class_name = sig[i + 1..i + end].replace('/', ".");
                    types.push(class_name);
                    i += end + 1;
                } else {
                    break;
                }
            }
            b'I' => { types.push("int".to_string()); i += 1; }
            b'J' => { types.push("long".to_string()); i += 1; }
            b'F' => { types.push("float".to_string()); i += 1; }
            b'D' => { types.push("double".to_string()); i += 1; }
            b'Z' => { types.push("boolean".to_string()); i += 1; }
            b'B' => { types.push("byte".to_string()); i += 1; }
            b'S' => { types.push("short".to_string()); i += 1; }
            b'C' => { types.push("char".to_string()); i += 1; }
            _ => { i += 1; }
        }
    }
    types
}

/// Strip 4-byte big-endian length prefix used by Dubbo 3 Triple FastJson/FastJson2.
/// Returns a zero-copy `Bytes` slice after validating bounds.
fn strip_length_prefix(raw: Bytes) -> Result<Bytes> {
    if raw.len() < 4 {
        return Ok(raw);
    }
    let declared = i32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
    if declared < 0 || (declared as usize) != raw.len() - 4 {
        // Fallback: if payload doesn't match length-prefix framing, return raw slice
        // only when it looks unprefixed; otherwise still slice 4.. for compat if positive & fits.
        if declared >= 0 && (declared as usize) <= raw.len() - 4 {
            return Ok(raw.slice(4..4 + declared as usize));
        }
        return Ok(raw.slice(4..));
    }
    Ok(raw.slice(4..))
}

fn add_length_prefix(data: &[u8]) -> Result<Bytes> {
    let len_i32 = i32::try_from(data.len())
        .map_err(|_| Error::Protocol(format!("Payload length {} exceeds i32::MAX", data.len())))?;
    let mut prefixed = BytesMut::with_capacity(4 + data.len());
    prefixed.put_i32(len_i32);
    prefixed.put_slice(data);
    Ok(prefixed.freeze())
}

#[derive(Clone)]
pub struct TripleInvoker {
    url: Url,
    channel: Channel,
}

#[async_trait]
impl Invoker for TripleInvoker {
    async fn invoke(&self, req: Request) -> Result<Response> {
        let path_str = format!("/{}/{}", req.service_name, req.method_name);
        let path: http::uri::PathAndQuery = path_str
            .parse()
            .map_err(|e: http::uri::InvalidUri| Error::InvalidArgument(e.to_string()))?;

        let mut grpc_client = Grpc::new(self.channel.clone());
        grpc_client
            .ready()
            .await
            .map_err(|e| Error::Rpc(e.to_string()))?;

        // Extract arg_types from context attachment or fallback to req.arg_types JVM signature
        let arg_types: Vec<String> = if let Some(types_str) = req.context.attachments.get("arg_types") {
            types_str
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        } else if !req.arg_types.is_empty() {
            parse_jvm_arg_types(&req.arg_types)
        } else {
            vec![]
        };

        let serialize_type = self
            .url
            .get_param("serialization")
            .cloned()
            .or_else(|| req.context.attachments.get("serialization").cloned())
            .ok_or_else(|| Error::Serialization("Missing serialization type".to_string()))?;

        if !rubbo_serialization::is_supported(&serialize_type) {
            return Err(Error::Serialization(format!(
                "Unsupported serialization type: {}",
                serialize_type
            )));
        }

        tracing::debug!(
            "Sending Triple Request: service={}, method={}, args_len={}, arg_types={:?}, serialize_type={}",
            req.service_name,
            req.method_name,
            req.args.len(),
            arg_types,
            serialize_type
        );

        let args = if serialize_type == "fastjson" || serialize_type == "fastjson2" {
            let mut args_vec = Vec::with_capacity(req.args.len());
            for arg in &req.args {
                args_vec.push(add_length_prefix(arg)?);
            }
            args_vec
        } else {
            req.args
        };

        let wrapper = TripleRequestWrapper {
            serialize_type: serialize_type.clone(),
            args,
            arg_types,
        };
        let mut req_buf = BytesMut::with_capacity(wrapper.encoded_len());
        wrapper
            .encode(&mut req_buf)
            .map_err(|e| Error::Serialization(e.to_string()))?;

        let codec = BytesCodec;
        let mut request = tonic::Request::new(req_buf.freeze());

        // Add Dubbo Triple headers
        let metadata = request.metadata_mut();
        if !req.version.is_empty()
            && let Ok(val) = tonic::metadata::MetadataValue::try_from(req.version.as_str())
        {
            metadata.insert("tri-service-version", val);
        }
        let group = req
            .context
            .attachments
            .get("group")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("DEFAULT_GROUP");
        if let Ok(val) = tonic::metadata::MetadataValue::try_from(group) {
            metadata.insert("tri-service-group", val);
        }

        // Trace ID & W3C traceparent propagation
        if let Some(trace_id) = req.context.attachments.get("trace_id")
            && let Ok(val) = tonic::metadata::MetadataValue::try_from(trace_id.as_str())
        {
            metadata.insert("tri-trace-traceid", val.clone());
            metadata.insert("trace-id", val);
        }
        if let Some(traceparent) = req.context.attachments.get("traceparent")
            && let Ok(val) = tonic::metadata::MetadataValue::try_from(traceparent.as_str())
        {
            metadata.insert("traceparent", val);
        }

        let response = grpc_client.unary(request, path, codec).await;

        match response {
            Ok(resp) => {
                let inner = resp.into_inner();
                let wrapper = TripleResponseWrapper::decode(inner)
                    .map_err(|e| Error::Serialization(e.to_string()))?;

                let data = if wrapper.serialize_type == "fastjson"
                    || wrapper.serialize_type == "fastjson2"
                {
                    strip_length_prefix(wrapper.data)?
                } else {
                    wrapper.data
                };

                Ok(Response::ok(data))
            }
            Err(status) => match status.code() {
                Code::DeadlineExceeded => Err(Error::Timeout(status.message().to_string())),
                Code::Unavailable | Code::Cancelled | Code::Aborted | Code::ResourceExhausted => {
                    Err(Error::Rpc(format!("gRPC transport error ({:?}): {}", status.code(), status.message())))
                }
                _ => Ok(Response::error(status.message().to_string())),
            },
        }
    }

    fn url(&self) -> &Url {
        &self.url
    }
}

// Server implementation

#[derive(Clone)]
struct TripleServer {
    invoker: Arc<dyn Invoker>,
    allowed_serializations: Arc<Vec<String>>,
}

impl Service<http::Request<hyper::body::Incoming>> for TripleServer {
    type Response = http::Response<tonic::body::BoxBody>;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<std::result::Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<hyper::body::Incoming>) -> Self::Future {
        let invoker = self.invoker.clone();
        let allowed_serializations = self.allowed_serializations.clone();
        Box::pin(async move {
            let path = req.uri().path();
            let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();

            if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
                return Ok(http::Response::builder()
                    .status(404)
                    .body(tonic::body::empty_body())
                    .expect("valid 404 response"));
            }

            let handler = GenericUnaryService {
                invoker,
                allowed_serializations,
                service_name: parts[0].to_string(),
                method_name: parts[1].to_string(),
            };

            let mut grpc = tonic::server::Grpc::new(BytesCodec);
            let res = grpc.unary(handler, req).await;
            Ok(res)
        })
    }
}

struct GenericUnaryService {
    invoker: Arc<dyn Invoker>,
    allowed_serializations: Arc<Vec<String>>,
    service_name: String,
    method_name: String,
}

impl UnaryService<Bytes> for GenericUnaryService {
    type Response = Bytes;
    type Future = Pin<
        Box<dyn Future<Output = std::result::Result<tonic::Response<Self::Response>, Status>> + Send>,
    >;

    fn call(&mut self, request: tonic::Request<Bytes>) -> Self::Future {
        let invoker = self.invoker.clone();
        let allowed_serializations = self.allowed_serializations.clone();
        let service_name = self.service_name.clone();
        let method_name = self.method_name.clone();

        let metadata = request.metadata().clone();
        let req_bytes = request.into_inner();

        Box::pin(async move {
            let wrapper = TripleRequestWrapper::decode(req_bytes)
                .map_err(|e| Status::internal(format!("Decode wrapper error: {}", e)))?;

            if !allowed_serializations.is_empty()
                && !allowed_serializations.iter().any(|s| s == &wrapper.serialize_type)
            {
                return Err(Status::invalid_argument(format!(
                    "Serialization '{}' is not allowed by provider (allowed: {})",
                    wrapper.serialize_type,
                    allowed_serializations.join(", ")
                )));
            }

            let args = if wrapper.serialize_type == "fastjson"
                || wrapper.serialize_type == "fastjson2"
            {
                let mut decoded_args = Vec::with_capacity(wrapper.args.len());
                for raw_arg in wrapper.args {
                    let stripped = strip_length_prefix(raw_arg)
                        .map_err(|e| Status::invalid_argument(e.to_string()))?;
                    decoded_args.push(stripped);
                }
                decoded_args
            } else {
                wrapper.args
            };

            let mut context = rubbo_core::RpcContext::default();
            context
                .attachments
                .insert("serialization".to_string(), wrapper.serialize_type.clone());
            if !wrapper.arg_types.is_empty() {
                context
                    .attachments
                    .insert("arg_types".to_string(), wrapper.arg_types.join(","));
            }

            // Extract version and group from Triple metadata headers
            let version = metadata
                .get("tri-service-version")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            if let Some(group) = metadata
                .get("tri-service-group")
                .and_then(|v| v.to_str().ok())
                && !group.is_empty()
            {
                context
                    .attachments
                    .insert("group".to_string(), group.to_string());
            }

            // Extract Trace ID & W3C traceparent
            if let Some(tp_val) = metadata.get("traceparent")
                && let Ok(tp) = tp_val.to_str()
            {
                context
                    .attachments
                    .insert("traceparent".to_string(), tp.to_string());
            }
            if let Some(val) = metadata
                .get("tri-trace-traceid")
                .or_else(|| metadata.get("trace-id"))
                && let Ok(trace_id) = val.to_str()
            {
                context
                    .attachments
                    .insert("trace_id".to_string(), trace_id.to_string());
            } else if let Some(tp) = context.attachments.get("traceparent")
                && let Some(parsed) = rubbo_core::context::parse_traceparent(tp)
            {
                context.attachments.insert("trace_id".to_string(), parsed);
            }

            let req = Request {
                service_name,
                method_name,
                version,
                arg_types: wrapper.arg_types.join(""),
                args,
                context,
            };

            match invoker.invoke(req).await {
                Ok(resp) => {
                    if let Some(val) = resp.value {
                        let data = if wrapper.serialize_type == "fastjson"
                            || wrapper.serialize_type == "fastjson2"
                        {
                            add_length_prefix(&val).map_err(|e| Status::internal(e.to_string()))?
                        } else {
                            val
                        };

                        let resp_wrapper = TripleResponseWrapper {
                            serialize_type: wrapper.serialize_type,
                            data,
                            r#type: String::new(),
                        };
                        let mut resp_buf = BytesMut::with_capacity(resp_wrapper.encoded_len());
                        resp_wrapper
                            .encode(&mut resp_buf)
                            .map_err(|e| Status::internal(e.to_string()))?;
                        Ok(tonic::Response::new(resp_buf.freeze()))
                    } else if let Some(exc) = resp.exception {
                        Err(Status::internal(exc))
                    } else {
                        let resp_wrapper = TripleResponseWrapper {
                            serialize_type: wrapper.serialize_type,
                            data: Bytes::new(),
                            r#type: String::new(),
                        };
                        let mut resp_buf = BytesMut::with_capacity(resp_wrapper.encoded_len());
                        resp_wrapper
                            .encode(&mut resp_buf)
                            .map_err(|e| Status::internal(e.to_string()))?;
                        Ok(tonic::Response::new(resp_buf.freeze()))
                    }
                }
                Err(e) => Err(Status::internal(e.to_string())),
            }
        })
    }
}
