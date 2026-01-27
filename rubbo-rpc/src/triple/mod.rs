use async_trait::async_trait;
use rubbo_core::{RpcProtocol, Invoker, Url, Request, Response, Result, Error};
use std::sync::Arc;
use std::net::SocketAddr;
use tonic::transport::Channel;
use tonic::client::Grpc;
use tonic::server::UnaryService;
use tonic::Status;
use tower::Service;
use std::task::{Context, Poll};
use std::future::Future;
use std::pin::Pin;
use prost::Message;
use serde::ser::Error as _; // Import trait for custom error
use tokio::net::TcpListener;
use hyper_util::rt::TokioIo;
use hyper_util::rt::TokioExecutor;
use hyper_util::service::TowerToHyperService;
use hyper::server::conn::http2;

pub mod codec;
use codec::BytesCodec;

pub mod proto {
    tonic::include_proto!("triple");
}
use proto::{TripleRequestWrapper, TripleResponseWrapper};

pub struct TripleProtocol;

#[async_trait]
impl RpcProtocol for TripleProtocol {
    type Invoker = TripleInvoker;

    async fn export(&self, invoker: Arc<Box<dyn Invoker>>) -> Result<()> {
        let url = invoker.url();
        let addr_str = format!("{}:{}", url.host, url.port);
        let addr: SocketAddr = addr_str.parse().map_err(|e| Error::Other(format!("Parse addr error: {}", e)))?;

        tracing::debug!("Exporting service on Triple protocol: {}", addr);
        
        let listener = TcpListener::bind(addr).await.map_err(|e| Error::Other(format!("Bind error: {}", e)))?;

        // Use hyper directly to allow dynamic routing
        tokio::spawn(async move {
            loop {
                if let Ok((stream, _)) = listener.accept().await {
                    let io = TokioIo::new(stream);
                    let service = TripleServer {
                        invoker: invoker.clone(),
                    };
                    
                    tokio::spawn(async move {
                         let hyper_service = TowerToHyperService::new(service);
                         if let Err(err) = http2::Builder::new(TokioExecutor::new())
                             .serve_connection(io, hyper_service)
                             .await
                         {
                             tracing::error!("Error serving connection: {:?}", err);
                         }
                    });
                }
            }
        });
        
        Ok(())
    }

    async fn refer(&self, url: Url) -> Result<Arc<Self::Invoker>> {
        let endpoint = format!("http://{}:{}", url.host, url.port);
        let channel = tonic::transport::Endpoint::from_shared(endpoint)
            .map_err(|e| Error::Other(e.to_string()))?
            .connect_lazy();

        Ok(Arc::new(TripleInvoker {
            url,
            channel,
        }))
    }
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
        let path: http::uri::PathAndQuery = path_str.parse().map_err(|e: http::uri::InvalidUri| Error::Other(e.to_string()))?;

        let mut grpc_client = Grpc::new(self.channel.clone());
        
        grpc_client.ready().await.map_err(|e| Error::Rpc(e.to_string()))?;
        
        // Extract arg_types from context
        let arg_types: Vec<String> = if let Some(types_str) = req.context.attachments.get("arg_types") {
            types_str.split(',').map(|s| s.trim().to_string()).collect()
        } else {
            vec![]
        };

        let serialize_type = if let Some(s) = self.url.get_param("serialization") {
             s.clone()
        } else {
            return Err(Error::Serialization(serde_json::Error::custom("Unsupported serialization type".to_string())));
        };

        // Validate serialization type
        if !rubbo_serialization::is_supported(&serialize_type) {
            return Err(Error::Serialization(serde_json::Error::custom(format!("Unsupported serialization type: {}", serialize_type))));
        }

        tracing::debug!("Sending Triple Request: service={}, method={}, args_len={}, arg_types={:?}, serialize_type={}", 
                 req.service_name, req.method_name, req.args.len(), arg_types, serialize_type);

        let args = if serialize_type == "fastjson" || serialize_type == "fastjson2" {
             // Dubbo 3 Triple with FastJson requires length prefix for arguments in wrapper
             let mut args_vec = Vec::new();
             for arg in &req.args {
                 let mut prefixed_bytes = Vec::with_capacity(4 + arg.len());
                 prefixed_bytes.extend_from_slice(&(arg.len() as i32).to_be_bytes());
                 prefixed_bytes.extend_from_slice(arg);
                 args_vec.push(prefixed_bytes);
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
        let mut req_bytes = Vec::new();
        wrapper.encode(&mut req_bytes).map_err(|e| Error::Serialization(serde_json::Error::custom(e.to_string())))?;

        let codec = BytesCodec;
        let mut request = tonic::Request::new(req_bytes);
        
        // Add Dubbo Triple headers
        let metadata = request.metadata_mut();
        if !req.version.is_empty()
             && let Ok(val) = tonic::metadata::MetadataValue::try_from(req.version.as_str()) {
                 metadata.insert("tri-service-version", val);
             }
        // Group is not explicitly in Request struct, usually in context or Nacos url?
        // For now, let's check context for group, or default to DEFAULT_GROUP if not present
        let group = req.context.attachments.get("group").map(|s| s.as_str()).unwrap_or("DEFAULT_GROUP");
        if let Ok(val) = tonic::metadata::MetadataValue::try_from(group) {
             metadata.insert("tri-service-group", val);
        }

        // Trace ID propagation
        if let Some(trace_id) = req.context.attachments.get("trace_id")
             && let Ok(val) = tonic::metadata::MetadataValue::try_from(trace_id.as_str()) {
                 metadata.insert("tri-trace-traceid", val.clone());
                 // Also support standard traceparent or other headers if needed
                 metadata.insert("trace-id", val);
             }

        let response = grpc_client.unary(request, path, codec).await;
        
        match response {
            Ok(resp) => {
                let inner = resp.into_inner();
                // Unwrap response
                let wrapper = TripleResponseWrapper::decode(&inner[..])
                    .map_err(|e| Error::Serialization(serde_json::Error::custom(e.to_string())))?;
                
                let data = if wrapper.serialize_type == "fastjson" || wrapper.serialize_type == "fastjson2" {
                     // Strip 4-byte length prefix if present
                     if wrapper.data.len() >= 4 {
                         wrapper.data[4..].to_vec()
                     } else {
                         wrapper.data
                     }
                } else {
                     wrapper.data
                };
                
                Ok(Response::ok(data))
            }
            Err(status) => {
                Ok(Response::error(status.message().to_string()))
            }
        }
    }

    fn url(&self) -> &Url {
        &self.url
    }
}

// Server implementation

#[derive(Clone)]
struct TripleServer {
    invoker: Arc<Box<dyn Invoker>>,
}

impl Service<http::Request<hyper::body::Incoming>> for TripleServer {
    type Response = http::Response<tonic::body::BoxBody>;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future = Pin<Box<dyn Future<Output = std::result::Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<std::result::Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<hyper::body::Incoming>) -> Self::Future {
        let invoker = self.invoker.clone();
        Box::pin(async move {
             let uri = req.uri();
             let path = uri.path();
             let parts: Vec<&str> = path.split('/').collect();
             
             // Simple path parsing logic
             let start_idx = if parts.first().map(|s: &&str| s.is_empty()).unwrap_or(false) { 1 } else { 0 };
             
             if parts.len() < start_idx + 2 {
                 return Ok(http::Response::builder().status(404).body(tonic::body::empty_body()).unwrap());
             }

             let service_name = parts[start_idx];
             let method_name = parts[start_idx + 1];
             
             let handler = GenericUnaryService {
                 invoker,
                 service_name: service_name.to_string(),
                 method_name: method_name.to_string(),
             };
             
             let mut grpc = tonic::server::Grpc::new(BytesCodec);
             let res = grpc.unary(handler, req).await;
             
             Ok(res)
        })
    }
}

struct GenericUnaryService {
    invoker: Arc<Box<dyn Invoker>>,
    service_name: String,
    method_name: String,
}

impl UnaryService<Vec<u8>> for GenericUnaryService {
    type Response = Vec<u8>;
    type Future = Pin<Box<dyn Future<Output = std::result::Result<tonic::Response<Self::Response>, Status>> + Send>>;

    fn call(&mut self, request: tonic::Request<Vec<u8>>) -> Self::Future {
        let invoker = self.invoker.clone();
        let service_name = self.service_name.clone();
        let method_name = self.method_name.clone();
        
        // Extract metadata before consuming request
        let metadata = request.metadata().clone();
        let req_bytes = request.into_inner();

        Box::pin(async move {
            // Unwrap request
            let wrapper = TripleRequestWrapper::decode(&req_bytes[..])
                .map_err(|e| Status::internal(format!("Decode wrapper error: {}", e)))?;
            
            // Process all arguments
            let args = if wrapper.serialize_type == "fastjson" || wrapper.serialize_type == "fastjson2" {
                 wrapper.args.into_iter().map(|raw_arg| {
                     if raw_arg.len() >= 4 {
                         raw_arg[4..].to_vec()
                     } else {
                         raw_arg
                     }
                 }).collect()
            } else {
                 wrapper.args
            };
            
            let mut context = rubbo_core::RpcContext::default();
            context.attachments.insert("serialization".to_string(), wrapper.serialize_type.clone());
            if !wrapper.arg_types.is_empty() {
                 context.attachments.insert("arg_types".to_string(), wrapper.arg_types.join(","));
            }

            // Extract Trace ID
            if let Some(val) = metadata.get("tri-trace-traceid").or_else(|| metadata.get("trace-id"))
                && let Ok(trace_id) = val.to_str() {
                    context.attachments.insert("trace_id".to_string(), trace_id.to_string());
                }

            let req = Request {
                service_name,
                method_name,
                version: "1.0.0".to_string(), 
                arg_types: wrapper.arg_types.join(""),
                args,
                context, 
            };
            
            match invoker.invoke(req).await {
                Ok(resp) => {
                    if let Some(val) = resp.value {
                        // Wrap response
                        let data = if wrapper.serialize_type == "fastjson" || wrapper.serialize_type == "fastjson2" {
                             let mut prefixed = Vec::with_capacity(4 + val.len());
                             prefixed.extend_from_slice(&(val.len() as i32).to_be_bytes());
                             prefixed.extend_from_slice(&val);
                             prefixed
                        } else {
                             val
                        };

                        let wrapper = TripleResponseWrapper {
                            serialize_type: wrapper.serialize_type, // Use same serialization as request
                            data,
                            r#type: "".to_string(), // Return type name?
                        };
                        let mut resp_bytes = Vec::new();
                        wrapper.encode(&mut resp_bytes).map_err(|e| Status::internal(e.to_string()))?;
                        Ok(tonic::Response::new(resp_bytes))
                    } else if let Some(exc) = resp.exception {
                        Err(Status::internal(exc))
                    } else {
                        // Empty response
                        let wrapper = TripleResponseWrapper {
                            serialize_type: wrapper.serialize_type, // Use same serialization as request
                            data: vec![],
                            r#type: "".to_string(),
                        };
                        let mut resp_bytes = Vec::new();
                        wrapper.encode(&mut resp_bytes).map_err(|e| Status::internal(e.to_string()))?;
                        Ok(tonic::Response::new(resp_bytes))
                    }
                }
                Err(e) => Err(Status::internal(e.to_string())),
            }
        })
    }
}