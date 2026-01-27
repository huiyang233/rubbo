use async_trait::async_trait;
use rubbo_core::{RpcProtocol, Invoker, Url, Request, Response, Result, Error};
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
use dashmap::DashMap;
use tokio::sync::{oneshot, mpsc};
use tokio::net::{TcpStream, TcpListener};
use tokio_util::codec::Framed;
use futures::{SinkExt, StreamExt};
use super::codec::{DubboCodec, Header, FLAG_REQUEST, FLAG_TWOWAY};
use std::net::SocketAddr;
use serde_json::Value;
use rubbo_serialization::{self};
use serde::ser::Error as _; // Import trait for custom error

// Global Request ID generator
static REQUEST_ID: AtomicU64 = AtomicU64::new(0);

pub struct DubboProtocol;

#[async_trait]
impl RpcProtocol for DubboProtocol {
    type Invoker = DubboInvoker;

    async fn export(&self, invoker: Arc<Box<dyn Invoker>>) -> Result<()> {
        let url = invoker.url();
        let addr_str = format!("{}:{}", url.host, url.port);
        let addr: SocketAddr = addr_str.parse().map_err(|e| Error::Other(format!("Parse addr error: {}", e)))?;

        tracing::info!("Exporting service on Dubbo protocol: {}", addr);
        
        let listener = TcpListener::bind(addr).await.map_err(|e| Error::Other(format!("Bind error: {}", e)))?;

        tokio::spawn(async move {
            loop {
                if let Ok((stream, _)) = listener.accept().await {
                    let invoker = invoker.clone();
                    tokio::spawn(async move {
                        if let Err(e) = process_connection(stream, invoker).await {
                            tracing::error!("Dubbo connection error: {}", e);
                        }
                    });
                }
            }
        });

        Ok(())
    }

    async fn refer(&self, url: Url) -> Result<Arc<Self::Invoker>> {
        let serialization = url.get_param("serialization").cloned().unwrap_or_else(|| "hessian2".to_string());
        let client = DubboClient::connect(&url, serialization).await?;
        Ok(Arc::new(DubboInvoker {
            url,
            client,
        }))
    }
}

async fn process_connection(stream: TcpStream, invoker: Arc<Box<dyn Invoker>>) -> Result<()> {
    let mut framed = Framed::new(stream, DubboCodec);

    while let Some(msg) = framed.next().await {
        match msg {
            Ok((header, body)) => {
                if header.flag & FLAG_REQUEST != 0 {
                    // Handle Request
                    let result: Result<Vec<u8>> = async {
                        // Deserialize body as JSON Array
                        let params: Vec<Value> = serde_json::from_slice(&body).map_err(Error::Serialization)?;
                        
                        if params.len() < 4 {
                             return Err(Error::Protocol("Invalid Dubbo request body length".to_string()));
                        }

                        // [dubbo_ver, service_name, service_ver, method_name, types, args..., attachments]
                        let service_name = params.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let method_name = params.get(3).and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let version = params.get(2).and_then(|v| v.as_str()).unwrap_or("0.0.0").to_string();
                        let arg_types = params.get(4).and_then(|v| v.as_str()).unwrap_or("").to_string();
                        
                        // Parse Args
                        // params[4] is types string. params[5..] are args and attachments.
                        // For simplicity, we assume remaining items are args, last one might be attachments if it's a map.
                        // But strictly, we should parse types string to know how many args.
                        // Here we take all remaining as args for now (skipping types string).
                        let mut args = Vec::new();
                        for i in 5..params.len() {
                             // Check if it is attachments (last element and is object)
                             // This is a heuristic.
                             if i == params.len() - 1 && params[i].is_object() {
                                 // Maybe attachments? But args can be object too.
                                 // Let's assume strict argument count if we could parse types.
                                 // Without types parsing, we just pass everything.
                             }
                             let arg_bytes = serde_json::to_vec(&params[i]).map_err(Error::Serialization)?;
                             args.push(arg_bytes);
                        }

                        let req = Request {
                            service_name,
                            method_name,
                            version,
                            arg_types,
                            args,
                            context: Default::default(),
                        };

                        let response = invoker.invoke(req).await?;
                        
                        if let Some(err) = &response.exception {
                            tracing::error!("Dubbo invoker returned error: {:?}", err);
                        }

                        let resp_value = response.value.unwrap_or_default();
                        tracing::info!("Dubbo response value size: {}", resp_value.len());
                        if resp_value.is_empty() {
                            tracing::warn!("Dubbo response value is empty!");
                        }
                        // Serialize response value (assuming JSON)
                        Ok(resp_value)
                    }.await;

                    let (status, resp_data) = match result {
                        Ok(data) => (20u8, data),
                        Err(e) => {
                             let err_msg = format!("Rpc Error: {}", e);
                             (70u8, serde_json::to_vec(&err_msg).unwrap_or_default()) // 70 = Service Error
                        }
                    };

                    let mut resp_header = header;
                    resp_header.flag &= !FLAG_REQUEST; // Response
                    resp_header.status = status; 
                    
                    framed.send((resp_header, resp_data)).await.map_err(|e| Error::Io(e))?;
                }
            }
            Err(e) => return Err(Error::Io(e)),
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct DubboClient {
    tx: mpsc::Sender<(Header, Vec<u8>)>,
    pending: Arc<DashMap<u64, oneshot::Sender<Result<Vec<u8>>>>>,
    serialization: String,
}

impl DubboClient {
    pub async fn connect(url: &Url, serialization: String) -> Result<Self> {
        let addr_str = format!("{}:{}", url.host, url.port);
        let stream = TcpStream::connect(&addr_str).await.map_err(|e| Error::Io(e))?;
        let (mut sink, mut stream) = Framed::new(stream, DubboCodec).split();
        
        let (tx, mut rx) = mpsc::channel::<(Header, Vec<u8>)>(100);
        let pending = Arc::new(DashMap::<u64, oneshot::Sender<Result<Vec<u8>>>>::new());
        let pending_clone = pending.clone();
        let serialization_clone = serialization.clone();

        // Write Loop
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if let Err(e) = sink.send(msg).await {
                    tracing::error!("Failed to send dubbo msg: {}", e);
                    break;
                }
            }
        });

        // Read Loop
        tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
                match msg {
                    Ok((header, body)) => {
                        if header.flag & FLAG_REQUEST == 0 { // Response
                            if let Some((_, sender)) = pending_clone.remove(&header.request_id) {
                                if header.status == 20 {
                                    let _ = sender.send(Ok(body.to_vec()));
                                } else {
                                    let err_msg = if serialization_clone == "hessian2" {
                                         if let Some(serializer) = rubbo_serialization::get_serializer("hessian2") {
                                             serializer.deserialize::<String>(&body).unwrap_or_else(|_| format!("Dubbo error status: {}, raw body: {:?}", header.status, body))
                                         } else {
                                             format!("Dubbo error status: {}", header.status)
                                         }
                                    } else {
                                        // Assume simple string or JSON string
                                        String::from_utf8(body.to_vec()).unwrap_or_else(|_| format!("Dubbo error status: {}", header.status))
                                    };
                                    let _ = sender.send(Err(Error::Other(err_msg)));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        tracing::error!("Dubbo read error: {}", e);
                        break;
                    }
                }
            }
        });

        Ok(Self {
            tx,
            pending,
            serialization,
        })
    }

    pub async fn send(&self, req: Request) -> Result<Response> {
        let id = REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        let (resp_tx, resp_rx) = oneshot::channel();
        
        self.pending.insert(id, resp_tx);

        tracing::debug!("Dubbo Request: service={}, method={}, version={}, arg_types={}", 
            req.service_name, req.method_name, req.version, req.arg_types);

        let (flag_id, body) = if self.serialization == "hessian2" {
            let serializer = rubbo_serialization::get_serializer("hessian2")
                .ok_or_else(|| Error::Serialization(serde_json::Error::custom("Hessian2 serialization not supported")))?;
            
            let mut body_bytes = Vec::new();
            
            // 2.0.2
            body_bytes.extend(serializer.serialize(&"2.0.2")?);
            // service_name
            body_bytes.extend(serializer.serialize(&req.service_name)?);
            // version
            body_bytes.extend(serializer.serialize(&req.version)?);
            // method_name
            body_bytes.extend(serializer.serialize(&req.method_name)?);
            // types
            body_bytes.extend(serializer.serialize(&req.arg_types)?);

            // Args
            for arg_bytes in req.args {
                // Deserialize from JSON (proxy default) to Value, then Serialize to Hessian2
                let arg_val: Value = serde_json::from_slice(&arg_bytes).unwrap_or(Value::Null);
                body_bytes.extend(serializer.serialize(&arg_val)?);
            }

            // Attachments
            body_bytes.extend(serializer.serialize(&req.context.attachments)?);
            
            (0x02, body_bytes)
        } else {
            // Default to FastJson (0x06) logic
            let mut body_vec: Vec<Value> = Vec::new();
            body_vec.push(Value::String("2.0.2".to_string()));
            body_vec.push(Value::String(req.service_name.clone()));
            body_vec.push(Value::String(req.version.clone())); // version
            body_vec.push(Value::String(req.method_name.clone()));
            body_vec.push(Value::String(req.arg_types.clone())); // types
            
            for arg_bytes in req.args {
                 let arg_val: Value = serde_json::from_slice(&arg_bytes).unwrap_or(Value::Null);
                 body_vec.push(arg_val);
            }
            
            body_vec.push(serde_json::to_value(&req.context.attachments).unwrap_or(Value::Null));

            let body = serde_json::to_vec(&body_vec).map_err(Error::Serialization)?;
            (0x06, body)
        };

        let header = Header {
            magic: 0xdabb,
            flag: FLAG_REQUEST | FLAG_TWOWAY | flag_id,
            status: 0,
            request_id: id,
            data_len: 0, 
        };

        self.tx.send((header, body)).await.map_err(|_| Error::Other("Send channel closed".to_string()))?;

        match resp_rx.await {
            Ok(Ok(data)) => {
                if self.serialization == "hessian2" {
                     // Transcode Hessian2 response back to JSON for the proxy
                     let serializer = rubbo_serialization::get_serializer("hessian2")
                        .ok_or_else(|| Error::Serialization(serde_json::Error::custom("Hessian2 serialization not supported")))?;
                     
                     // We assume the response body is just the return value
                     // But wait, if it's a Result<T, E> (Dubbo response)?
                     // Dubbo protocol says if status is OK, body is return value.
                     // But return value could be null (empty bytes? Hessian2 null is 'N').
                     
                     if data.is_empty() {
                         Ok(Response::ok(vec![]))
                     } else {
                         let val: Value = serializer.deserialize(&data)?;
                         let json_bytes = serde_json::to_vec(&val).map_err(Error::Serialization)?;
                         Ok(Response::ok(json_bytes))
                     }
                } else {
                    // FastJson response is already JSON bytes (but might be wrapped in some way? No, usually raw JSON value)
                    Ok(Response::ok(data))
                }
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err(Error::Other("Response channel closed".to_string())),
        }
    }
}

#[derive(Clone)]
pub struct DubboInvoker {
    url: Url,
    client: DubboClient,
}

#[async_trait]
impl Invoker for DubboInvoker {
    async fn invoke(&self, req: Request) -> Result<Response> {
        self.client.send(req).await
    }

    fn url(&self) -> &Url {
        &self.url
    }
}
