use async_trait::async_trait;
use bytes::Bytes;
use dashmap::DashMap;
use futures::{SinkExt, StreamExt};
use rubbo_core::{Error, Invoker, Request, Response, Result, RpcProtocol, Url};
use serde_json::Value;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch, RwLock, Semaphore};
use tokio_util::codec::Framed;
use super::codec::{
    DubboCodec, Header, FLAG_EVENT, FLAG_REQUEST, FLAG_TWOWAY, SERIALIZATION_MASK,
};

const DEFAULT_MAX_CONNECTIONS: usize = 4096;
const DEFAULT_MAX_INFLIGHT_PER_CONN: usize = 256;
const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 5;
const SERIALIZATION_HESSIAN2: u8 = 0x02;
const SERIALIZATION_FASTJSON: u8 = 0x06;

// Global Request ID generator
static REQUEST_ID: AtomicU64 = AtomicU64::new(1);

pub struct DubboProtocol;

#[async_trait]
impl RpcProtocol for DubboProtocol {
    type Invoker = DubboInvoker;

    async fn export(&self, invoker: Arc<dyn Invoker>) -> Result<()> {
        let (_tx, rx) = watch::channel(false);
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

        tracing::info!("Exporting service on Dubbo protocol: {}", addr);

        let listener = TcpListener::bind(addr).await.map_err(Error::Io)?;
        let conn_semaphore = Arc::new(Semaphore::new(max_conns));

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            tracing::info!("Dubbo server on {} shutting down", addr);
                            break;
                        }
                    }
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, peer_addr)) => {
                                let _ = stream.set_nodelay(true);
                                let Ok(permit) = conn_semaphore.clone().try_acquire_owned() else {
                                    tracing::warn!("Dubbo server max connections ({}) reached, dropping {}", max_conns, peer_addr);
                                    drop(stream);
                                    continue;
                                };
                                let invoker = invoker.clone();
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    if let Err(e) = process_connection(stream, invoker).await {
                                        tracing::debug!("Dubbo connection closed ({}): {}", peer_addr, e);
                                    }
                                });
                            }
                            Err(e) => {
                                tracing::error!("Dubbo accept error: {}", e);
                            }
                        }
                    }
                }
            }
        });

        Ok(())
    }

    async fn refer(&self, url: Url) -> Result<Arc<Self::Invoker>> {
        let serialization = url
            .get_param("serialization")
            .cloned()
            .unwrap_or_else(|| "hessian2".to_string());
        let client = DubboClient::connect(&url, serialization).await?;
        Ok(Arc::new(DubboInvoker { url, client }))
    }
}

/// Count number of arguments encoded in a JVM method parameter descriptor (e.g. `Ljava/lang/String;I`).
fn count_jvm_args(sig: &str) -> Option<usize> {
    if sig.is_empty() {
        return None;
    }
    let bytes = sig.as_bytes();
    let mut i = 0;
    let mut count = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'L' => {
                let end = sig[i..].find(';')?;
                i += end + 1;
                count += 1;
            }
            b'[' => {
                i += 1; // Array prefix belongs to next type
            }
            b'I' | b'J' | b'F' | b'D' | b'Z' | b'B' | b'S' | b'C' => {
                i += 1;
                count += 1;
            }
            _ => return None,
        }
    }
    Some(count)
}

async fn process_connection(stream: TcpStream, invoker: Arc<dyn Invoker>) -> Result<()> {
    let (mut sink, mut reader) = Framed::new(stream, DubboCodec::new()).split();
    let (resp_tx, mut resp_rx) = mpsc::channel::<(Header, Bytes)>(DEFAULT_MAX_INFLIGHT_PER_CONN);

    // Dedicated writer task with batch flush to eliminate HOL blocking
    let writer_handle = tokio::spawn(async move {
        while let Some(msg) = resp_rx.recv().await {
            if let Err(e) = sink.feed(msg).await {
                tracing::debug!("Dubbo server write error: {}", e);
                break;
            }
            while let Ok(more) = resp_rx.try_recv() {
                if let Err(e) = sink.feed(more).await {
                    tracing::debug!("Dubbo server write error: {}", e);
                    return;
                }
            }
            if let Err(e) = sink.flush().await {
                tracing::debug!("Dubbo server flush error: {}", e);
                break;
            }
        }
    });

    let inflight = Arc::new(Semaphore::new(DEFAULT_MAX_INFLIGHT_PER_CONN));

    while let Some(msg) = reader.next().await {
        match msg {
            Ok((header, body)) => {
                // Handle heartbeat / event frames
                if header.flag & FLAG_EVENT != 0 {
                    if header.flag & FLAG_REQUEST != 0 && header.flag & FLAG_TWOWAY != 0 {
                        let mut resp_header = header;
                        resp_header.flag &= !FLAG_REQUEST;
                        resp_header.status = 20;
                        let _ = resp_tx.send((resp_header, Bytes::from_static(b"null"))).await;
                    }
                    continue;
                }

                if header.flag & FLAG_REQUEST == 0 {
                    continue;
                }

                let permit = match inflight.clone().acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let invoker = invoker.clone();
                let resp_tx = resp_tx.clone();

                // Process each request concurrently on the multiplexed connection
                tokio::spawn(async move {
                    let _permit = permit;
                    let ser_id = header.flag & SERIALIZATION_MASK;
                    let result = handle_dubbo_request(ser_id, &body, &invoker).await;

                    if header.flag & FLAG_TWOWAY != 0 {
                        let (status, resp_data) = match result {
                            Ok(data) => (20u8, data),
                            Err(e) => {
                                let err_msg = format!("Rpc Error: {}", e);
                                let encoded = serde_json::to_vec(&err_msg).unwrap_or_default();
                                (70u8, Bytes::from(encoded))
                            }
                        };

                        let mut resp_header = header;
                        resp_header.flag &= !FLAG_REQUEST;
                        resp_header.status = status;
                        let _ = resp_tx.send((resp_header, resp_data)).await;
                    }
                });
            }
            Err(e) => {
                drop(resp_tx);
                let _ = writer_handle.await;
                return Err(Error::Io(e));
            }
        }
    }

    drop(resp_tx);
    let _ = writer_handle.await;
    Ok(())
}

async fn handle_dubbo_request(
    ser_id: u8,
    body: &[u8],
    invoker: &Arc<dyn Invoker>,
) -> Result<Bytes> {
    let serialization_name = match ser_id {
        SERIALIZATION_HESSIAN2 => "hessian2",
        SERIALIZATION_FASTJSON => "fastjson",
        _ => "fastjson",
    };

    if serialization_name != "fastjson" {
        return Err(Error::Protocol(format!(
            "Dubbo server currently only supports fastjson request decoding (got serialization id 0x{:02x})",
            ser_id
        )));
    }

    let params: Vec<Value> = serde_json::from_slice(body)?;
    if params.len() < 5 {
        return Err(Error::Protocol("Invalid Dubbo request body length".to_string()));
    }

    // [dubbo_ver, service_name, service_ver, method_name, types, args..., attachments]
    let service_name = params.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let version = params.get(2).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let method_name = params.get(3).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let arg_types = params.get(4).and_then(|v| v.as_str()).unwrap_or("").to_string();

    let remaining = &params[5..];
    let expected_args = count_jvm_args(&arg_types);

    let (arg_slice, attachments_val) = match expected_args {
        Some(n) if n <= remaining.len() => (&remaining[..n], remaining.get(n)),
        _ => {
            // Heuristic fallback: if last item is a JSON object with Dubbo attachment keys, split it
            if let Some((last, rest)) = remaining.split_last()
                && last.as_object().is_some_and(|m| {
                    m.contains_key("path")
                        || m.contains_key("interface")
                        || m.contains_key("version")
                        || m.contains_key("group")
                })
            {
                (rest, Some(last))
            } else {
                (remaining, None)
            }
        }
    };

    let mut args = Vec::with_capacity(arg_slice.len());
    for item in arg_slice {
        args.push(Bytes::from(serde_json::to_vec(item)?));
    }

    let mut context = rubbo_core::RpcContext::default();
    context
        .attachments
        .insert("serialization".to_string(), serialization_name.to_string());
    if let Some(att_obj) = attachments_val.and_then(|v| v.as_object()) {
        for (k, v) in att_obj {
            if let Some(s) = v.as_str() {
                context.attachments.insert(k.clone(), s.to_string());
            }
        }
    }

    let req = Request {
        service_name,
        method_name,
        version,
        arg_types,
        args,
        context,
    };

    let response = invoker.invoke(req).await?;
    if let Some(err) = response.exception {
        return Err(Error::Rpc(err));
    }

    Ok(response.value.unwrap_or_default())
}

struct DubboConnection {
    tx: mpsc::Sender<(Header, Bytes)>,
    pending: Arc<DashMap<u64, oneshot::Sender<Result<Bytes>>>>,
    alive: Arc<AtomicBool>,
}

impl DubboConnection {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.tx.is_closed()
    }
}

/// RAII guard that removes a request ID from `pending` if the future is dropped/cancelled
/// before a response arrives (prevents memory leaks on timeout or send error).
struct PendingGuard {
    pending: Arc<DashMap<u64, oneshot::Sender<Result<Bytes>>>>,
    id: u64,
    armed: bool,
}

impl PendingGuard {
    fn new(pending: Arc<DashMap<u64, oneshot::Sender<Result<Bytes>>>>, id: u64) -> Self {
        Self {
            pending,
            id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if self.armed {
            self.pending.remove(&self.id);
        }
    }
}

fn fail_all_pending(pending: &DashMap<u64, oneshot::Sender<Result<Bytes>>>, reason: &str) {
    let keys: Vec<u64> = pending.iter().map(|entry| *entry.key()).collect();
    for k in keys {
        if let Some((_, sender)) = pending.remove(&k) {
            let _ = sender.send(Err(Error::Io(io::Error::new(
                io::ErrorKind::ConnectionReset,
                reason.to_string(),
            ))));
        }
    }
}

#[derive(Clone)]
pub struct DubboClient {
    addr: String,
    serialization: String,
    conn: Arc<RwLock<Option<Arc<DubboConnection>>>>,
}

impl DubboClient {
    pub async fn connect(url: &Url, serialization: String) -> Result<Self> {
        let addr = if url.host.contains(':') && !url.host.starts_with('[') {
            format!("[{}]:{}", url.host, url.port)
        } else {
            format!("{}:{}", url.host, url.port)
        };
        let initial = Self::establish_connection(&addr, &serialization).await?;
        Ok(Self {
            addr,
            serialization,
            conn: Arc::new(RwLock::new(Some(initial))),
        })
    }

    async fn establish_connection(addr: &str, serialization: &str) -> Result<Arc<DubboConnection>> {
        let stream = tokio::time::timeout(
            Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            TcpStream::connect(addr),
        )
        .await
        .map_err(|_| Error::Timeout(format!("Dubbo connect timeout to {}", addr)))?
        .map_err(Error::Io)?;
        let _ = stream.set_nodelay(true);

        let (mut sink, mut stream) = Framed::new(stream, DubboCodec::new()).split();
        let (tx, mut rx) = mpsc::channel::<(Header, Bytes)>(1024);
        let pending = Arc::new(DashMap::<u64, oneshot::Sender<Result<Bytes>>>::new());
        let alive = Arc::new(AtomicBool::new(true));

        // Write Loop (batched feed + flush)
        let write_pending = pending.clone();
        let write_alive = alive.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if let Err(e) = sink.feed(msg).await {
                    tracing::error!("Failed to send dubbo msg: {}", e);
                    break;
                }
                while let Ok(more) = rx.try_recv() {
                    if let Err(e) = sink.feed(more).await {
                        tracing::error!("Failed to send dubbo msg: {}", e);
                        write_alive.store(false, Ordering::Release);
                        fail_all_pending(&write_pending, "Dubbo write stream failed");
                        return;
                    }
                }
                if let Err(e) = sink.flush().await {
                    tracing::error!("Failed to flush dubbo sink: {}", e);
                    break;
                }
            }
            write_alive.store(false, Ordering::Release);
            fail_all_pending(&write_pending, "Dubbo write loop closed");
        });

        // Read Loop
        let read_pending = pending.clone();
        let read_alive = alive.clone();
        let serialization_clone = serialization.to_string();
        tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
                match msg {
                    Ok((header, body)) => {
                        if header.flag & FLAG_EVENT != 0 {
                            continue;
                        }
                        if header.flag & FLAG_REQUEST == 0
                            && let Some((_, sender)) = read_pending.remove(&header.request_id)
                        {
                            if header.status == 20 {
                                let _ = sender.send(Ok(body.freeze()));
                            } else {
                                let err_msg = if serialization_clone == "hessian2" {
                                    if let Some(serializer) =
                                        rubbo_serialization::get_serializer("hessian2")
                                    {
                                        serializer
                                            .deserialize::<String>(&body)
                                            .unwrap_or_else(|_| {
                                                format!("Dubbo error status: {}", header.status)
                                            })
                                    } else {
                                        format!("Dubbo error status: {}", header.status)
                                    }
                                } else {
                                    String::from_utf8(body.to_vec()).unwrap_or_else(|_| {
                                        format!("Dubbo error status: {}", header.status)
                                    })
                                };
                                let _ = sender.send(Err(Error::Rpc(err_msg)));
                            }
                        }
                    }
                    Err(e) => {
                        tracing::error!("Dubbo read error: {}", e);
                        break;
                    }
                }
            }
            read_alive.store(false, Ordering::Release);
            fail_all_pending(&read_pending, "Dubbo connection closed by peer");
        });

        Ok(Arc::new(DubboConnection { tx, pending, alive }))
    }

    async fn get_or_reconnect(&self) -> Result<Arc<DubboConnection>> {
        {
            let guard = self.conn.read().await;
            if let Some(c) = guard.as_ref()
                && c.is_alive()
            {
                return Ok(c.clone());
            }
        }

        let mut guard = self.conn.write().await;
        if let Some(c) = guard.as_ref()
            && c.is_alive()
        {
            return Ok(c.clone());
        }

        tracing::info!("Reconnecting DubboClient to {}", self.addr);
        let new_conn = Self::establish_connection(&self.addr, &self.serialization).await?;
        *guard = Some(new_conn.clone());
        Ok(new_conn)
    }

    pub async fn send(&self, req: Request) -> Result<Response> {
        let conn = self.get_or_reconnect().await?;
        let id = REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        let (resp_tx, resp_rx) = oneshot::channel();

        conn.pending.insert(id, resp_tx);
        let mut guard = PendingGuard::new(conn.pending.clone(), id);

        tracing::debug!(
            "Dubbo Request: service={}, method={}, version={}, arg_types={}",
            req.service_name,
            req.method_name,
            req.version,
            req.arg_types
        );

        let (flag_id, body) = if self.serialization == "hessian2" {
            let serializer = rubbo_serialization::get_serializer("hessian2")
                .ok_or_else(|| Error::Serialization("Hessian2 serialization not supported".to_string()))?;

            let mut body_bytes = Vec::with_capacity(128);
            body_bytes.extend(serializer.serialize(&"2.0.2")?);
            body_bytes.extend(serializer.serialize(&req.service_name)?);
            body_bytes.extend(serializer.serialize(&req.version)?);
            body_bytes.extend(serializer.serialize(&req.method_name)?);
            body_bytes.extend(serializer.serialize(&req.arg_types)?);

            for arg_bytes in req.args {
                let arg_val: Value = serde_json::from_slice(&arg_bytes).unwrap_or(Value::Null);
                body_bytes.extend(serializer.serialize(&arg_val)?);
            }
            body_bytes.extend(serializer.serialize(&req.context.attachments)?);

            (SERIALIZATION_HESSIAN2, Bytes::from(body_bytes))
        } else {
            let mut body_vec: Vec<Value> = Vec::with_capacity(6 + req.args.len());
            body_vec.push(Value::String("2.0.2".to_string()));
            body_vec.push(Value::String(req.service_name));
            body_vec.push(Value::String(req.version));
            body_vec.push(Value::String(req.method_name));
            body_vec.push(Value::String(req.arg_types));

            for arg_bytes in req.args {
                let arg_val: Value = serde_json::from_slice(&arg_bytes).unwrap_or(Value::Null);
                body_vec.push(arg_val);
            }
            body_vec.push(serde_json::to_value(&req.context.attachments).unwrap_or(Value::Null));

            let body = serde_json::to_vec(&body_vec)?;
            (SERIALIZATION_FASTJSON, Bytes::from(body))
        };

        let header = Header {
            magic: super::codec::MAGIC,
            flag: FLAG_REQUEST | FLAG_TWOWAY | flag_id,
            status: 0,
            request_id: id,
            data_len: 0,
        };

        conn.tx
            .send((header, body))
            .await
            .map_err(|_| Error::Io(io::Error::new(io::ErrorKind::BrokenPipe, "Send channel closed")))?;

        let result = resp_rx.await;
        guard.disarm();

        match result {
            Ok(Ok(data)) => {
                if self.serialization == "hessian2" {
                    let serializer = rubbo_serialization::get_serializer("hessian2")
                        .ok_or_else(|| Error::Serialization("Hessian2 serialization not supported".to_string()))?;
                    if data.is_empty() {
                        Ok(Response::ok(Bytes::new()))
                    } else {
                        let val: Value = serializer.deserialize(&data)?;
                        let json_bytes = serde_json::to_vec(&val)?;
                        Ok(Response::ok(json_bytes))
                    }
                } else {
                    Ok(Response::ok(data))
                }
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err(Error::Io(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "Response channel closed",
            ))),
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
