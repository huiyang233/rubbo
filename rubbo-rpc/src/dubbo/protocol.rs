use async_trait::async_trait;
use bytes::{BufMut, Bytes, BytesMut};
use dashmap::DashMap;
use futures::{SinkExt, StreamExt};
use rubbo_core::{Error, Invoker, Request, Response, Result, RpcContext, RpcProtocol, Url};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
const DEFAULT_CLIENT_POOL_SIZE: usize = 4;
const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 5;

const SERIALIZATION_FASTJSON: u8 = 0x06;
/// Apache Dubbo 3.x `Constants.FASTJSON2_SERIALIZATION_ID = 23`
const SERIALIZATION_FASTJSON2: u8 = 23;

const RESPONSE_WITH_EXCEPTION: i8 = 0;
const RESPONSE_VALUE: i8 = 1;
const RESPONSE_NULL_VALUE: i8 = 2;
const RESPONSE_WITH_EXCEPTION_WITH_ATTACHMENTS: i8 = 3;
const RESPONSE_VALUE_WITH_ATTACHMENTS: i8 = 4;
const RESPONSE_NULL_VALUE_WITH_ATTACHMENTS: i8 = 5;

const DUBBO_PROTOCOL_VERSION: &str = "2.0.2";
/// Apache Dubbo 3.3.6 FastJson2 heartbeat payload: 4-byte length (1) + JSONB `BC_NULL` (`0xAF`).
const FASTJSON2_NULL_FRAME: &[u8] = &[0, 0, 0, 1, 0xAF];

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
        let addr: SocketAddr = addr_str.parse().map_err(|e| {
            Error::InvalidArgument(format!("Parse addr error '{}': {}", addr_str, e))
        })?;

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
            .unwrap_or_else(|| "fastjson2".to_string());
        let client = DubboClient::connect(&url, serialization).await?;
        Ok(Arc::new(DubboInvoker { url, client }))
    }
}

/// Count number of arguments encoded in a JVM method parameter descriptor (e.g. `Ljava/lang/String;I`).
fn count_jvm_args(sig: &str) -> Option<usize> {
    if sig.is_empty() {
        return Some(0);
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
                i += 1;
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

// ============================================================================
// Apache Dubbo 3.3.6 FastJson2ObjectOutput / FastJson2ObjectInput Framing
// Each value is encoded as: [4-byte big-endian length][JSONB bytes]
// ============================================================================

fn write_len_prefixed_frame(buf: &mut BytesMut, payload: &[u8]) {
    buf.put_i32(payload.len() as i32);
    buf.extend_from_slice(payload);
}

fn write_jsonb_frame<T: serde::Serialize>(buf: &mut BytesMut, value: &T) -> Result<()> {
    let encoded = rubbo_jsonb::to_vec(value)
        .map_err(|e| Error::Serialization(format!("FastJson2 JSONB encode error: {}", e)))?;
    write_len_prefixed_frame(buf, &encoded);
    Ok(())
}

fn read_len_prefixed_frame<'a>(cursor: &mut &'a [u8]) -> Result<&'a [u8]> {
    if cursor.len() < 4 {
        return Err(Error::Protocol(
            "FastJson2 frame truncated: missing 4-byte length prefix".to_string(),
        ));
    }
    let len = i32::from_be_bytes([cursor[0], cursor[1], cursor[2], cursor[3]]);
    if len < 0 || (len as usize) > cursor.len() - 4 {
        return Err(Error::Protocol(format!(
            "FastJson2 frame invalid length {} (remaining {})",
            len,
            cursor.len() - 4
        )));
    }
    let len = len as usize;
    let payload = &cursor[4..4 + len];
    *cursor = &cursor[4 + len..];
    Ok(payload)
}

fn read_jsonb_frame<T: serde::de::DeserializeOwned>(cursor: &mut &[u8]) -> Result<T> {
    let payload = read_len_prefixed_frame(cursor)?;
    rubbo_jsonb::from_slice(payload)
        .map_err(|e| Error::Serialization(format!("FastJson2 JSONB decode error: {}", e)))
}

fn encode_fastjson2_request(req: &Request, url: &Url) -> Result<Bytes> {
    let mut buf = BytesMut::with_capacity(256);

    write_jsonb_frame(&mut buf, &DUBBO_PROTOCOL_VERSION)?;
    write_jsonb_frame(&mut buf, &req.service_name)?;
    write_jsonb_frame(&mut buf, &req.version)?;
    write_jsonb_frame(&mut buf, &req.method_name)?;
    write_jsonb_frame(&mut buf, &req.arg_types)?;

    // Each arg in `req.args` is already serialized as JSONB bytes by the Consumer stub!
    for arg in &req.args {
        write_len_prefixed_frame(&mut buf, arg);
    }

    let mut attachments: BTreeMap<String, String> = req.context.attachments.clone();
    attachments
        .entry("path".to_string())
        .or_insert_with(|| req.service_name.clone());
    attachments
        .entry("interface".to_string())
        .or_insert_with(|| req.service_name.clone());
    if !req.version.is_empty() && req.version != "0.0.0" {
        attachments
            .entry("version".to_string())
            .or_insert_with(|| req.version.clone());
    }
    if let Some(group) = url.get_param("group")
        && !group.is_empty()
    {
        attachments
            .entry("group".to_string())
            .or_insert_with(|| group.clone());
    }
    attachments
        .entry("dubbo".to_string())
        .or_insert_with(|| DUBBO_PROTOCOL_VERSION.to_string());

    write_jsonb_frame(&mut buf, &attachments)?;
    Ok(buf.freeze())
}

fn decode_fastjson2_request(body: &[u8]) -> Result<Request> {
    let mut cursor = body;
    let _dubbo_ver: String = read_jsonb_frame(&mut cursor)?;
    let service_name: String = read_jsonb_frame(&mut cursor)?;
    let version: String = read_jsonb_frame(&mut cursor)?;
    let method_name: String = read_jsonb_frame(&mut cursor)?;
    let arg_types: String = read_jsonb_frame(&mut cursor)?;

    let mut frames: Vec<&[u8]> = Vec::new();
    while !cursor.is_empty() {
        frames.push(read_len_prefixed_frame(&mut cursor)?);
    }

    let expected_args = count_jvm_args(&arg_types);
    let (arg_frames, att_frame) = match expected_args {
        Some(n) if n <= frames.len() => (&frames[..n], frames.get(n).copied()),
        _ => {
            if let Some((last, rest)) = frames.split_last() {
                (rest, Some(*last))
            } else {
                (&frames[..], None)
            }
        }
    };

    let args: Vec<Bytes> = arg_frames
        .iter()
        .map(|slice| Bytes::copy_from_slice(slice))
        .collect();

    let mut context = RpcContext::default();
    context
        .attachments
        .insert("serialization".to_string(), "fastjson2".to_string());

    if let Some(att_bytes) = att_frame
        && let Ok(map) = rubbo_jsonb::from_slice::<BTreeMap<String, Value>>(att_bytes)
    {
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                context.attachments.insert(k, s.to_string());
            } else if !v.is_null() {
                context.attachments.insert(k, v.to_string());
            }
        }
    }

    Ok(Request {
        service_name,
        method_name,
        version,
        arg_types,
        args,
        context,
    })
}

fn encode_fastjson2_response(resp: Response) -> Result<Bytes> {
    let mut buf = BytesMut::with_capacity(128);
    if let Some(err) = resp.exception {
        write_jsonb_frame(&mut buf, &RESPONSE_WITH_EXCEPTION_WITH_ATTACHMENTS)?;
        write_jsonb_frame(&mut buf, &err)?;
    } else if let Some(val) = resp.value
        && !val.is_empty()
    {
        write_jsonb_frame(&mut buf, &RESPONSE_VALUE_WITH_ATTACHMENTS)?;
        write_len_prefixed_frame(&mut buf, &val);
    } else {
        write_jsonb_frame(&mut buf, &RESPONSE_NULL_VALUE_WITH_ATTACHMENTS)?;
    }

    let mut attachments = resp.context.attachments;
    attachments
        .entry("dubbo".to_string())
        .or_insert_with(|| DUBBO_PROTOCOL_VERSION.to_string());
    write_jsonb_frame(&mut buf, &attachments)?;
    Ok(buf.freeze())
}

fn decode_fastjson2_response(body: &[u8]) -> Result<Response> {
    let mut cursor = body;
    let flag: i8 = read_jsonb_frame(&mut cursor)?;
    match flag {
        RESPONSE_VALUE | RESPONSE_VALUE_WITH_ATTACHMENTS => {
            let val_slice = read_len_prefixed_frame(&mut cursor)?;
            let value = Bytes::copy_from_slice(val_slice);
            let mut context = RpcContext::default();
            if flag == RESPONSE_VALUE_WITH_ATTACHMENTS
                && !cursor.is_empty()
                && let Ok(att_slice) = read_len_prefixed_frame(&mut cursor)
                && let Ok(map) = rubbo_jsonb::from_slice::<BTreeMap<String, Value>>(att_slice)
            {
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        context.attachments.insert(k, s.to_string());
                    }
                }
            }
            Ok(Response {
                value: Some(value),
                exception: None,
                context,
            })
        }
        RESPONSE_NULL_VALUE | RESPONSE_NULL_VALUE_WITH_ATTACHMENTS => Ok(Response {
            value: None,
            exception: None,
            context: RpcContext::default(),
        }),
        RESPONSE_WITH_EXCEPTION | RESPONSE_WITH_EXCEPTION_WITH_ATTACHMENTS => {
            let err_msg = read_len_prefixed_frame(&mut cursor)
                .ok()
                .and_then(|slice| {
                    rubbo_jsonb::from_slice::<String>(slice)
                        .ok()
                        .or_else(|| rubbo_jsonb::from_slice::<Value>(slice).ok().map(|v| v.to_string()))
                })
                .unwrap_or_else(|| "Remote Dubbo exception".to_string());
            Err(Error::Rpc(err_msg))
        }
        other => Err(Error::Protocol(format!(
            "Unknown Dubbo FastJson2 response flag: {}",
            other
        ))),
    }
}

// ============================================================================
// Server Connection Loop
// ============================================================================

async fn process_connection(stream: TcpStream, invoker: Arc<dyn Invoker>) -> Result<()> {
    let (mut sink, mut reader) = Framed::new(stream, DubboCodec::new()).split();
    let (resp_tx, mut resp_rx) = mpsc::channel::<(Header, Bytes)>(DEFAULT_MAX_INFLIGHT_PER_CONN);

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
                let ser_id = header.flag & SERIALIZATION_MASK;

                // Handle heartbeat / event frames
                if header.flag & FLAG_EVENT != 0 {
                    if header.flag & FLAG_REQUEST != 0 && header.flag & FLAG_TWOWAY != 0 {
                        let mut resp_header = header;
                        resp_header.flag &= !FLAG_REQUEST;
                        resp_header.status = 20;
                        let payload = if ser_id == SERIALIZATION_FASTJSON2 {
                            Bytes::from_static(FASTJSON2_NULL_FRAME)
                        } else {
                            Bytes::from_static(b"null")
                        };
                        let _ = resp_tx.send((resp_header, payload)).await;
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

                tokio::spawn(async move {
                    let _permit = permit;
                    let result = handle_dubbo_request(ser_id, &body, &invoker).await;

                    if header.flag & FLAG_TWOWAY != 0 {
                        let (status, resp_data) = match result {
                            Ok(data) => (20u8, data),
                            Err(e) => {
                                let err_msg = format!("Rpc Error: {}", e);
                                let encoded = if ser_id == SERIALIZATION_FASTJSON2 {
                                    let mut b = BytesMut::new();
                                    let _ = write_jsonb_frame(&mut b, &err_msg);
                                    b.freeze()
                                } else {
                                    Bytes::from(serde_json::to_vec(&err_msg).unwrap_or_default())
                                };
                                (70u8, encoded)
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
    match ser_id {
        SERIALIZATION_FASTJSON2 => {
            let req = decode_fastjson2_request(body)?;
            let resp = invoker.invoke(req).await?;
            encode_fastjson2_response(resp)
        }
        SERIALIZATION_FASTJSON => {
            let params: Vec<Value> = serde_json::from_slice(body)?;
            if params.len() < 5 {
                return Err(Error::Protocol(
                    "Invalid Dubbo fastjson request body length".to_string(),
                ));
            }

            let service_name = params
                .get(1)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let version = params
                .get(2)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let method_name = params
                .get(3)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let arg_types = params
                .get(4)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let remaining = &params[5..];
            let expected_args = count_jvm_args(&arg_types);

            let (arg_slice, attachments_val) = match expected_args {
                Some(n) if n <= remaining.len() => (&remaining[..n], remaining.get(n)),
                _ => {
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

            let mut context = RpcContext::default();
            context
                .attachments
                .insert("serialization".to_string(), "fastjson".to_string());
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
        other => Err(Error::Protocol(format!(
            "Unsupported Dubbo serialization id 0x{:02x} (supported: fastjson2=23, fastjson=6)",
            other
        ))),
    }
}

// ============================================================================
// Client Connection & Invoker
// ============================================================================

struct DubboConnection {
    tx: mpsc::Sender<(Header, Bytes)>,
    pending: Arc<DashMap<u64, oneshot::Sender<Result<(u8, Bytes)>>>>,
    alive: Arc<AtomicBool>,
}

impl DubboConnection {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.tx.is_closed()
    }
}

struct PendingGuard {
    pending: Arc<DashMap<u64, oneshot::Sender<Result<(u8, Bytes)>>>>,
    id: u64,
    armed: bool,
}

impl PendingGuard {
    fn new(pending: Arc<DashMap<u64, oneshot::Sender<Result<(u8, Bytes)>>>>, id: u64) -> Self {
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

fn fail_all_pending(
    pending: &DashMap<u64, oneshot::Sender<Result<(u8, Bytes)>>>,
    reason: &str,
) {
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
    pool: Arc<Vec<RwLock<Option<Arc<DubboConnection>>>>>,
    rr: Arc<AtomicUsize>,
}

impl DubboClient {
    pub async fn connect(url: &Url, serialization: String) -> Result<Self> {
        let addr = if url.host.contains(':') && !url.host.starts_with('[') {
            format!("[{}]:{}", url.host, url.port)
        } else {
            format!("{}:{}", url.host, url.port)
        };
        let pool_size = url
            .get_param("connections")
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n > 0 && n <= 64)
            .unwrap_or(DEFAULT_CLIENT_POOL_SIZE);

        let mut slots = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            slots.push(RwLock::new(None));
        }

        let client = Self {
            addr,
            serialization,
            pool: Arc::new(slots),
            rr: Arc::new(AtomicUsize::new(0)),
        };
        // Eagerly establish slot 0 so connection errors surface at connect time;
        // remaining pool slots connect lazily on demand.
        let _ = client.get_or_connect_slot(0).await?;
        Ok(client)
    }

    async fn get_or_connect(&self) -> Result<Arc<DubboConnection>> {
        let idx = self.rr.fetch_add(1, Ordering::Relaxed) % self.pool.len();
        self.get_or_connect_slot(idx).await
    }

    async fn get_or_connect_slot(&self, idx: usize) -> Result<Arc<DubboConnection>> {
        let slot = &self.pool[idx];
        {
            let guard = slot.read().await;
            if let Some(c) = guard.as_ref()
                && c.is_alive()
            {
                return Ok(c.clone());
            }
        }

        let mut guard = slot.write().await;
        if let Some(c) = guard.as_ref()
            && c.is_alive()
        {
            return Ok(c.clone());
        }

        let stream = tokio::time::timeout(
            Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS),
            TcpStream::connect(&self.addr),
        )
        .await
        .map_err(|_| Error::Timeout(format!("Connect to {} timed out", self.addr)))?
        .map_err(Error::Io)?;
        let _ = stream.set_nodelay(true);

        let (mut sink, mut reader) = Framed::new(stream, DubboCodec::new()).split();
        let (tx, mut rx) = mpsc::channel::<(Header, Bytes)>(DEFAULT_MAX_INFLIGHT_PER_CONN);
        let pending: Arc<DashMap<u64, oneshot::Sender<Result<(u8, Bytes)>>>> =
            Arc::new(DashMap::new());
        let alive = Arc::new(AtomicBool::new(true));

        let writer_alive = alive.clone();
        let writer_pending = pending.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if let Err(e) = sink.feed(msg).await {
                    tracing::debug!("Dubbo client write error: {}", e);
                    break;
                }
                while let Ok(more) = rx.try_recv() {
                    if let Err(e) = sink.feed(more).await {
                        tracing::debug!("Dubbo client write error: {}", e);
                        writer_alive.store(false, Ordering::Release);
                        fail_all_pending(&writer_pending, "Dubbo write failed");
                        return;
                    }
                }
                if let Err(e) = sink.flush().await {
                    tracing::debug!("Dubbo client flush error: {}", e);
                    break;
                }
            }
            writer_alive.store(false, Ordering::Release);
            fail_all_pending(&writer_pending, "Dubbo writer closed");
        });

        let reader_alive = alive.clone();
        let reader_pending = pending.clone();
        let reader_tx = tx.clone();
        tokio::spawn(async move {
            while let Some(frame) = reader.next().await {
                match frame {
                    Ok((header, body)) => {
                        let ser_id = header.flag & SERIALIZATION_MASK;
                        if header.flag & FLAG_EVENT != 0 {
                            if header.flag & FLAG_REQUEST != 0 && header.flag & FLAG_TWOWAY != 0 {
                                let mut resp_hdr = header;
                                resp_hdr.flag &= !FLAG_REQUEST;
                                resp_hdr.status = 20;
                                let payload = if ser_id == SERIALIZATION_FASTJSON2 {
                                    Bytes::from_static(FASTJSON2_NULL_FRAME)
                                } else {
                                    Bytes::from_static(b"null")
                                };
                                let _ = reader_tx.try_send((resp_hdr, payload));
                            }
                            continue;
                        }
                        if let Some((_, sender)) = reader_pending.remove(&header.request_id) {
                            let _ = sender.send(Ok((header.status, body.freeze())));
                        }
                    }
                    Err(e) => {
                        tracing::debug!("Dubbo client read error: {}", e);
                        break;
                    }
                }
            }
            reader_alive.store(false, Ordering::Release);
            fail_all_pending(&reader_pending, "Dubbo connection closed by peer");
        });

        let connection = Arc::new(DubboConnection { tx, pending, alive });
        *guard = Some(connection.clone());
        Ok(connection)
    }

    pub async fn send_request(&self, req: Request, url: &Url) -> Result<Response> {
        let conn = self.get_or_connect().await?;
        let req_id = REQUEST_ID.fetch_add(1, Ordering::Relaxed);

        let ser_name = req
            .context
            .attachments
            .get("serialization")
            .map(String::as_str)
            .unwrap_or(&self.serialization);

        let (ser_id, body) = match ser_name {
            "fastjson2" => (SERIALIZATION_FASTJSON2, encode_fastjson2_request(&req, url)?),
            "fastjson" | "json" => {
                let mut params: Vec<Value> = Vec::with_capacity(6 + req.args.len());
                params.push(Value::String(DUBBO_PROTOCOL_VERSION.to_string()));
                params.push(Value::String(req.service_name.clone()));
                params.push(Value::String(req.version.clone()));
                params.push(Value::String(req.method_name.clone()));
                params.push(Value::String(req.arg_types.clone()));
                for arg in &req.args {
                    let val: Value = serde_json::from_slice(arg)
                        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(arg).into_owned()));
                    params.push(val);
                }
                let mut att_map = serde_json::Map::new();
                for (k, v) in &req.context.attachments {
                    att_map.insert(k.clone(), Value::String(v.clone()));
                }
                att_map
                    .entry("path".to_string())
                    .or_insert_with(|| Value::String(req.service_name.clone()));
                att_map
                    .entry("interface".to_string())
                    .or_insert_with(|| Value::String(req.service_name.clone()));
                params.push(Value::Object(att_map));
                let encoded = serde_json::to_vec(&params)?;
                (SERIALIZATION_FASTJSON, Bytes::from(encoded))
            }
            "hessian2" => {
                return Err(Error::Serialization(
                    "Hessian2 wire encoding on Dubbo protocol is not implemented; use fastjson2 or fastjson".to_string(),
                ));
            }
            other => {
                return Err(Error::Serialization(format!(
                    "Unsupported serialization '{}' for Dubbo protocol",
                    other
                )));
            }
        };

        let is_oneway = req
            .context
            .attachments
            .get("return")
            .is_some_and(|v| v.eq_ignore_ascii_case("false"))
            || url
                .get_param(&format!("{}.return", req.method_name))
                .is_some_and(|v| v.eq_ignore_ascii_case("false"));

        let flag = if is_oneway {
            FLAG_REQUEST | (ser_id & SERIALIZATION_MASK)
        } else {
            FLAG_REQUEST | FLAG_TWOWAY | (ser_id & SERIALIZATION_MASK)
        };

        let header = Header {
            flag,
            status: 0,
            request_id: req_id,
            data_len: body.len() as u32,
            ..Header::default()
        };

        if is_oneway {
            conn.tx.send((header, body)).await.map_err(|_| {
                Error::Io(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Dubbo connection send channel closed",
                ))
            })?;
            return Ok(Response {
                value: None,
                exception: None,
                context: RpcContext::default(),
            });
        }

        let (resp_tx, resp_rx) = oneshot::channel();
        conn.pending.insert(req_id, resp_tx);
        let mut guard = PendingGuard::new(conn.pending.clone(), req_id);

        conn.tx.send((header, body)).await.map_err(|_| {
            Error::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "Dubbo connection send channel closed",
            ))
        })?;

        let timeout_ms = req
            .context
            .attachments
            .get("timeout")
            .and_then(|v| v.parse::<u64>().ok())
            .or_else(|| url.get_param("timeout").and_then(|v| v.parse::<u64>().ok()))
            .unwrap_or(10_000);

        let (status, resp_bytes) = tokio::time::timeout(Duration::from_millis(timeout_ms), resp_rx)
            .await
            .map_err(|_| Error::Timeout(format!("Dubbo RPC request {} timed out", req_id)))?
            .map_err(|_| Error::Protocol("Dubbo response channel cancelled".to_string()))??;

        guard.disarm();

        if status != 20 {
            let err_msg = if ser_id == SERIALIZATION_FASTJSON2 {
                let mut cur = resp_bytes.as_ref();
                read_jsonb_frame::<String>(&mut cur)
                    .unwrap_or_else(|_| format!("Dubbo status {}", status))
            } else {
                serde_json::from_slice::<String>(&resp_bytes)
                    .unwrap_or_else(|_| String::from_utf8_lossy(&resp_bytes).into_owned())
            };
            return Err(Error::Rpc(err_msg));
        }

        if ser_id == SERIALIZATION_FASTJSON2 {
            decode_fastjson2_response(&resp_bytes)
        } else {
            Ok(Response::ok(resp_bytes))
        }
    }
}

pub struct DubboInvoker {
    url: Url,
    client: DubboClient,
}

#[async_trait]
impl Invoker for DubboInvoker {
    async fn invoke(&self, req: Request) -> Result<Response> {
        self.client.send_request(req, &self.url).await
    }

    fn url(&self) -> &Url {
        &self.url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fastjson2_request_and_response_wire_roundtrip() {
        let mut req = Request::new("doInform".to_string());
        req.service_name = "com.zznode.itms.api.ACSServer".to_string();
        req.version = "1.0.0".to_string();
        req.arg_types = "Ljava/lang/String;J".to_string();
        req.args.push(Bytes::from(rubbo_jsonb::to_vec(&"SN001").unwrap()));
        req.args.push(Bytes::from(rubbo_jsonb::to_vec(&42i64).unwrap()));

        let mut url = Url::new("dubbo", "127.0.0.1", 20880);
        url.add_param("group", "itms-tr069adapter-10.1.19.23");

        let wire = encode_fastjson2_request(&req, &url).unwrap();
        let decoded = decode_fastjson2_request(&wire).unwrap();
        assert_eq!(decoded.service_name, "com.zznode.itms.api.ACSServer");
        assert_eq!(decoded.version, "1.0.0");
        assert_eq!(decoded.method_name, "doInform");
        assert_eq!(decoded.arg_types, "Ljava/lang/String;J");
        assert_eq!(decoded.args.len(), 2);
        assert_eq!(
            rubbo_jsonb::from_slice::<String>(&decoded.args[0]).unwrap(),
            "SN001"
        );
        assert_eq!(
            rubbo_jsonb::from_slice::<i64>(&decoded.args[1]).unwrap(),
            42
        );
        assert_eq!(
            decoded.context.attachments.get("group").map(String::as_str),
            Some("itms-tr069adapter-10.1.19.23")
        );

        let resp_wire =
            encode_fastjson2_response(Response::ok(rubbo_jsonb::to_vec(&"OK").unwrap())).unwrap();
        let decoded_resp = decode_fastjson2_response(&resp_wire).unwrap();
        assert_eq!(
            rubbo_jsonb::from_slice::<String>(decoded_resp.value.as_ref().unwrap()).unwrap(),
            "OK"
        );

        let null_wire = encode_fastjson2_response(Response {
            value: None,
            exception: None,
            context: RpcContext::default(),
        })
        .unwrap();
        let decoded_null = decode_fastjson2_response(&null_wire).unwrap();
        assert!(decoded_null.value.is_none());
    }
}
