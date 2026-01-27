use std::collections::BTreeMap;
use std::sync::Arc;
use async_trait::async_trait;
use crate::error::Result;
use crate::url::Url;

/// RpcContext passing through the invocation chain
#[derive(Debug, Clone, Default)]
pub struct RpcContext {
    pub attachments: BTreeMap<String, String>,
}

/// Generic RPC Request
#[derive(Debug, Clone)]
pub struct Request {
    pub service_name: String,
    pub method_name: String,
    pub version: String,
    pub arg_types: String, // Java type signature (e.g., "Ljava/lang/String;")
    pub args: Vec<Vec<u8>>, // Serialized arguments
    pub context: RpcContext,
}

impl Request {
    pub fn new(method_name: String) -> Self {
        Self {
            service_name: String::new(),
            method_name,
            version: "0.0.0".to_string(),
            arg_types: String::new(),
            args: Vec::new(),
            context: RpcContext::default(),
        }
    }
}

/// Generic RPC Response
#[derive(Debug, Clone)]
pub struct Response {
    pub value: Option<Vec<u8>>, // Serialized return value
    pub exception: Option<String>,
    pub context: RpcContext,
}

impl Response {
    pub fn ok(value: Vec<u8>) -> Self {
        Self {
            value: Some(value),
            exception: None,
            context: RpcContext::default(),
        }
    }

    pub fn error(msg: String) -> Self {
        Self {
            value: None,
            exception: Some(msg),
            context: RpcContext::default(),
        }
    }
}

/// Invoker trait - the core concept in Dubbo
#[async_trait]
pub trait Invoker: Send + Sync {
    async fn invoke(&self, req: Request) -> Result<Response>;
    fn url(&self) -> &Url;
}

#[async_trait]
impl<T: Invoker + ?Sized> Invoker for Arc<T> {
    async fn invoke(&self, req: Request) -> Result<Response> {
        (**self).invoke(req).await
    }
    fn url(&self) -> &Url {
        (**self).url()
    }
}
