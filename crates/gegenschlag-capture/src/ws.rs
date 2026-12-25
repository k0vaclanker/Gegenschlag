//! Minimal local-only WebSocket (RFC 6455) client and obs-websocket v5
//! handshake/RPC helper.
//!
//! Only what this sidecar needs: JSON text frames, masking, ping/pong, close,
//! request/response correlation and obs-websocket v5 SHA-256 challenge auth.
//! The WebSocket server is expected on loopback (`127.0.0.1`).

use crate::error::{CaptureError, CaptureResult};
use base64::Engine as _;
use serde_json::{json, Value};
use sha1::{Digest as Sha1Digest, Sha1};
use sha2::Sha256;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_WS_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;
const MAX_WS_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

/// Decoded WebSocket message relevant to OBS RPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsMessage {
    /// UTF-8 text message.
    Text(String),
    /// Binary message.
    Binary(Vec<u8>),
    /// Close frame with optional code/reason.
    Close {
        /// Close status code (if present).
        code: Option<u16>,
        /// Close reason.
        reason: String,
    },
}

/// Role of a local WebSocket endpoint (controls RFC 6455 masking rules).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WsRole {
    /// Local socket speaks as a client: outgoing frames MUST be masked,
    /// incoming frames MUST be unmasked.
    Client,
    /// Local socket speaks as a server: outgoing frames MUST be unmasked,
    /// incoming frames MUST be masked.
    Server,
}

/// A connected WebSocket transport (client or server side).
pub(crate) struct WsConn {
    stream: TcpStream,
    buf: Vec<u8>,
    pos: usize,
    role: WsRole,
}

impl WsConn {
    fn new(stream: TcpStream, leftover: Vec<u8>, role: WsRole) -> Self {
        Self {
            stream,
            buf: leftover,
            pos: 0,
            role,
        }
    }

    async fn fill_at_least(&mut self, n: usize) -> CaptureResult<()> {
        while self.buf.len().saturating_sub(self.pos) < n {
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            let mut tmp = [0u8; 8192];
            let read = self.stream.read(&mut tmp).await?;
            if read == 0 {
                return Err(CaptureError::ObsProtocol(
                    "OBS WebSocket connection closed unexpectedly".to_string(),
                ));
            }
            self.buf.extend_from_slice(&tmp[..read]);
        }
        Ok(())
    }

    async fn take(&mut self, n: usize) -> CaptureResult<Vec<u8>> {
        self.fill_at_least(n).await?;
        let out = self.buf[self.pos..self.pos + n].to_vec();
        self.pos += n;
        if self.pos >= self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        Ok(out)
    }

    async fn write_raw(&mut self, bytes: &[u8]) -> CaptureResult<()> {
        self.stream.write_all(bytes).await?;
        self.stream.flush().await?;
        Ok(())
    }

    pub(crate) async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> CaptureResult<()> {
        let mask = self.role == WsRole::Client;
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | (opcode & 0x0F));
        let len = payload.len();
        let mask_bit = if mask { 0x80 } else { 0 };
        if len < 126 {
            frame.push(mask_bit | len as u8);
        } else if len <= u16::MAX as usize {
            frame.push(mask_bit | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(mask_bit | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        if mask {
            let mut key = [0u8; 4];
            let _ = getrandom::fill(&mut key);
            frame.extend_from_slice(&key);
            for (i, byte) in payload.iter().enumerate() {
                frame.push(byte ^ key[i % 4]);
            }
        } else {
            frame.extend_from_slice(payload);
        }
        self.write_raw(&frame).await
    }

    pub(crate) async fn write_text(&mut self, text: &str) -> CaptureResult<()> {
        self.write_frame(0x1, text.as_bytes()).await
    }

    pub(crate) async fn write_ping(&mut self, payload: &[u8]) -> CaptureResult<()> {
        self.write_frame(0x9, payload).await
    }

    pub(crate) async fn write_close(&mut self, code: u16, reason: &str) -> CaptureResult<()> {
        let mut payload = Vec::with_capacity(2 + reason.len());
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(reason.as_bytes());
        self.write_frame(0x8, &payload).await
    }

    async fn read_raw_frame(&mut self) -> CaptureResult<(bool, u8, Vec<u8>)> {
        let head = self.take(2).await?;
        let fin = (head[0] & 0x80) != 0;
        let opcode = head[0] & 0x0F;
        let masked = (head[1] & 0x80) != 0;
        let expected_masked = self.role == WsRole::Server;
        if masked != expected_masked {
            return Err(CaptureError::ObsProtocol(if expected_masked {
                "received unmasked WebSocket frame from client".to_string()
            } else {
                "received masked WebSocket frame from server".to_string()
            }));
        }
        let len_code = head[1] & 0x7F;
        let len = match len_code {
            0..=125 => len_code as usize,
            126 => {
                let ext = self.take(2).await?;
                u16::from_be_bytes([ext[0], ext[1]]) as usize
            }
            127 => {
                let ext = self.take(8).await?;
                let value = u64::from_be_bytes(ext.try_into().map_err(|_| {
                    CaptureError::ObsProtocol("invalid websocket length".to_string())
                })?);
                usize::try_from(value).map_err(|_| {
                    CaptureError::ObsProtocol("websocket payload length overflow".to_string())
                })?
            }
            _ => unreachable!(),
        };
        if len > MAX_WS_PAYLOAD_BYTES {
            return Err(CaptureError::ObsProtocol(format!(
                "websocket frame exceeds {MAX_WS_PAYLOAD_BYTES} byte limit"
            )));
        }
        let mask_key = if masked {
            Some(self.take(4).await?)
        } else {
            None
        };
        let mut payload = self.take(len).await?;
        if let Some(key) = mask_key {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= key[i % 4];
            }
        }
        Ok((fin, opcode, payload))
    }

    /// Read one complete text/binary/close message, auto-ponging pings and
    /// handling continuation frames.
    pub(crate) async fn read_message(&mut self) -> CaptureResult<WsMessage> {
        let mut assembled_opcode: Option<u8> = None;
        let mut assembled: Vec<u8> = Vec::new();
        loop {
            let (fin, opcode, payload) = self.read_raw_frame().await?;
            match opcode {
                0x9 => {
                    // Ping -> Pong (masked when local endpoint is the client).
                    self.write_frame(0xA, &payload).await?;
                    continue;
                }
                0xA => continue,
                0x8 => {
                    let code = if payload.len() >= 2 {
                        Some(u16::from_be_bytes([payload[0], payload[1]]))
                    } else {
                        None
                    };
                    let reason = if payload.len() > 2 {
                        String::from_utf8_lossy(&payload[2..]).to_string()
                    } else {
                        String::new()
                    };
                    return Ok(WsMessage::Close { code, reason });
                }
                0x1 | 0x2 => {
                    if assembled_opcode.is_some() {
                        return Err(CaptureError::ObsProtocol(
                            "nested websocket data frame".to_string(),
                        ));
                    }
                    if fin {
                        return decode_data_message(opcode, payload);
                    }
                    assembled_opcode = Some(opcode);
                    assembled = payload;
                    if assembled.len() > MAX_WS_MESSAGE_BYTES {
                        return Err(CaptureError::ObsProtocol(
                            "websocket message too large".to_string(),
                        ));
                    }
                }
                0x0 => {
                    let Some(assembled_code) = assembled_opcode else {
                        return Err(CaptureError::ObsProtocol(
                            "unexpected websocket continuation frame".to_string(),
                        ));
                    };
                    if assembled.len() + payload.len() > MAX_WS_MESSAGE_BYTES {
                        return Err(CaptureError::ObsProtocol(
                            "websocket message too large".to_string(),
                        ));
                    }
                    assembled.extend_from_slice(&payload);
                    if fin {
                        let code = assembled_code;
                        let data = std::mem::take(&mut assembled);
                        return decode_data_message(code, data);
                    }
                }
                other => {
                    return Err(CaptureError::ObsProtocol(format!(
                        "unsupported websocket opcode {other}"
                    )));
                }
            }
        }
    }

    /// Client-side HTTP WebSocket upgrade handshake.
    pub(crate) async fn connect(
        host: &str,
        port: u16,
        timeout: Duration,
        subprotocol: &str,
    ) -> CaptureResult<Self> {
        let connect = async {
            let stream = TcpStream::connect((host, port)).await.map_err(|err| {
                CaptureError::ObsConnectFailed(format!("connect {host}:{port}: {err}"))
            })?;
            let _ = stream.set_nodelay(true);
            let mut key_bytes = [0u8; 16];
            let _ = getrandom::fill(&mut key_bytes);
            let key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
            let request = format!(
                "GET / HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {subprotocol}\r\n\r\n"
            );
            stream
                .writable()
                .await
                .map_err(|err| CaptureError::ObsConnectFailed(err.to_string()))?;
            let mut stream = stream;
            stream.write_all(request.as_bytes()).await?;
            stream.flush().await?;
            let (head, leftover) = read_http_head(&mut stream).await?;
            let mut lines = head.split("\r\n");
            let status = lines.next().unwrap_or("");
            if !status.contains(" 101") {
                return Err(CaptureError::ObsConnectFailed(format!(
                    "unexpected WebSocket upgrade response: {status}"
                )));
            }
            let mut accept = None;
            for line in lines {
                if let Some((name, value)) = line.split_once(':') {
                    if name.trim().eq_ignore_ascii_case("sec-websocket-accept") {
                        accept = Some(value.trim().to_string());
                    }
                }
            }
            let expected = ws_accept_value(&key);
            if accept.as_deref() != Some(expected.as_str()) {
                return Err(CaptureError::ObsConnectFailed(
                    "invalid WebSocket upgrade accept key".to_string(),
                ));
            }
            Ok(Self::new(stream, leftover, WsRole::Client))
        };
        match tokio::time::timeout(timeout, connect).await {
            Ok(result) => result,
            Err(_) => Err(CaptureError::ObsConnectFailed(format!(
                "timed out connecting to WebSocket {host}:{port}"
            ))),
        }
    }

    /// Server-side HTTP WebSocket upgrade handshake (used by mock server/tests).
    pub(crate) async fn accept(
        mut stream: TcpStream,
        timeout: Duration,
        subprotocol: &str,
    ) -> CaptureResult<Self> {
        let _ = stream.set_nodelay(true);
        let handshake = async {
            let (head, leftover) = read_http_head(&mut stream).await?;
            let mut key = None;
            let mut wants_protocol = false;
            for line in head.split("\r\n").skip(1) {
                if let Some((name, value)) = line.split_once(':') {
                    let name = name.trim();
                    let value = value.trim();
                    if name.eq_ignore_ascii_case("sec-websocket-key") {
                        key = Some(value.to_string());
                    } else if name.eq_ignore_ascii_case("sec-websocket-protocol")
                        && value
                            .split(',')
                            .any(|p| p.trim().eq_ignore_ascii_case(subprotocol))
                    {
                        wants_protocol = true;
                    }
                }
            }
            let key = key.ok_or_else(|| {
                CaptureError::ObsProtocol("missing Sec-WebSocket-Key".to_string())
            })?;
            let accept = ws_accept_value(&key);
            let protocol_header = if wants_protocol {
                format!("Sec-WebSocket-Protocol: {subprotocol}\r\n")
            } else {
                String::new()
            };
            let response = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n{protocol_header}\r\n"
            );
            stream.write_all(response.as_bytes()).await?;
            stream.flush().await?;
            Ok(Self::new(stream, leftover, WsRole::Server))
        };
        match tokio::time::timeout(timeout, handshake).await {
            Ok(result) => result,
            Err(_) => Err(CaptureError::ObsProtocol(
                "timed out during server WebSocket handshake".to_string(),
            )),
        }
    }
}

fn decode_data_message(opcode: u8, payload: Vec<u8>) -> CaptureResult<WsMessage> {
    match opcode {
        0x1 => {
            let text = String::from_utf8(payload).map_err(|_| {
                CaptureError::ObsProtocol("invalid UTF-8 websocket text frame".to_string())
            })?;
            Ok(WsMessage::Text(text))
        }
        0x2 => Ok(WsMessage::Binary(payload)),
        _ => Err(CaptureError::ObsProtocol(format!(
            "not a data opcode: {opcode}"
        ))),
    }
}

fn ws_accept_value(key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(WS_GUID.as_bytes());
    let digest = hasher.finalize();
    base64::engine::general_purpose::STANDARD.encode(digest)
}

async fn read_http_head(stream: &mut TcpStream) -> CaptureResult<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        let read = stream.read(&mut tmp).await?;
        if read == 0 {
            return Err(CaptureError::ObsConnectFailed(
                "connection closed during WebSocket handshake".to_string(),
            ));
        }
        buf.extend_from_slice(&tmp[..read]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let leftover = buf[pos + 4..].to_vec();
            return Ok((head, leftover));
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err(CaptureError::ObsConnectFailed(
                "WebSocket handshake headers too large".to_string(),
            ));
        }
    }
}

/// Obs-websocket v5 `Hello` metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObsHello {
    /// `obsStudioVersion` reported by OBS.
    pub obs_studio_version: String,
    /// `obsWebSocketVersion` reported by OBS.
    pub obs_web_socket_version: String,
    /// `rpcVersion` requested by the server.
    pub rpc_version: u64,
}

/// Compute the obs-websocket v5 authentication string:
/// `base64(sha256(base64(sha256(password + salt)) + challenge))`.
pub fn obs_auth_string(password: &str, salt: &str, challenge: &str) -> String {
    use sha2::Digest as _;
    let mut hasher = Sha256::new();
    hasher.update(password.as_bytes());
    hasher.update(salt.as_bytes());
    let secret = base64::engine::general_purpose::STANDARD.encode(hasher.finalize());
    let mut hasher2 = Sha256::new();
    hasher2.update(secret.as_bytes());
    hasher2.update(challenge.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(hasher2.finalize())
}

/// Connected obs-websocket v5 RPC client.
pub struct ObsWsClient {
    conn: WsConn,
    next_request_id: u64,
    hello: ObsHello,
}

impl ObsWsClient {
    /// Connect to `127.0.0.1:<port>`, perform Hello/Identify/Identified auth.
    pub async fn connect(port: u16, password: &str, timeout: Duration) -> CaptureResult<Self> {
        let conn = WsConn::connect("127.0.0.1", port, timeout, "obswebsocket.json").await?;
        let mut client = Self {
            conn,
            next_request_id: 1,
            hello: ObsHello::default(),
        };
        let handshake = async {
            let hello_msg = client.conn.read_message().await?;
            let WsMessage::Text(text) = hello_msg else {
                return Err(CaptureError::ObsProtocol(
                    "expected obs-websocket Hello text message".to_string(),
                ));
            };
            let value: Value = serde_json::from_str(&text).map_err(|err| {
                CaptureError::ObsProtocol(format!("invalid obs-websocket Hello JSON: {err}"))
            })?;
            if value.get("op").and_then(Value::as_u64) != Some(0) {
                return Err(CaptureError::ObsProtocol(
                    "expected obs-websocket opcode 0 Hello".to_string(),
                ));
            }
            let data = value.get("d").cloned().unwrap_or_else(|| json!({}));
            let hello = ObsHello {
                obs_studio_version: data
                    .get("obsStudioVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                obs_web_socket_version: data
                    .get("obsWebSocketVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                rpc_version: data.get("rpcVersion").and_then(Value::as_u64).unwrap_or(1),
            };
            let mut identify = json!({
                "rpcVersion": hello.rpc_version,
                "eventSubscriptions": 0,
            });
            if let Some(auth) = data.get("authentication") {
                let salt = auth.get("salt").and_then(Value::as_str).unwrap_or("");
                let challenge = auth.get("challenge").and_then(Value::as_str).unwrap_or("");
                if salt.is_empty() || challenge.is_empty() {
                    return Err(CaptureError::ObsProtocol(
                        "malformed obs-websocket authentication challenge".to_string(),
                    ));
                }
                if password.is_empty() {
                    return Err(CaptureError::ObsAuthFailed(
                        "OBS WebSocket requires authentication but no password is configured"
                            .to_string(),
                    ));
                }
                let auth_string = obs_auth_string(password, salt, challenge);
                identify["authentication"] = Value::String(auth_string);
            }
            let identify_msg = json!({"op": 1, "d": identify});
            client.conn.write_text(&identify_msg.to_string()).await?;
            // Wait for Identified (op 2); tolerate events but fail on close.
            loop {
                match client.conn.read_message().await? {
                    WsMessage::Text(text) => {
                        let value: Value = serde_json::from_str(&text).map_err(|err| {
                            CaptureError::ObsProtocol(format!(
                                "invalid obs-websocket Identify response JSON: {err}"
                            ))
                        })?;
                        match value.get("op").and_then(Value::as_u64) {
                            Some(2) => break,
                            Some(5) => continue,
                            Some(other) => {
                                return Err(CaptureError::ObsProtocol(format!(
                                    "unexpected opcode {other} before Identified"
                                )))
                            }
                            None => {
                                return Err(CaptureError::ObsProtocol(
                                    "missing opcode in obs-websocket response".to_string(),
                                ))
                            }
                        }
                    }
                    WsMessage::Binary(_) => {
                        return Err(CaptureError::ObsProtocol(
                            "unexpected binary message before Identified".to_string(),
                        ))
                    }
                    WsMessage::Close { code, reason } => {
                        return Err(match code {
                            Some(4009) => CaptureError::ObsAuthFailed(format!(
                                "OBS WebSocket authentication failed: {reason}"
                            )),
                            _ => CaptureError::ObsConnectFailed(format!(
                                "OBS WebSocket closed during Identify (code {code:?}): {reason}"
                            )),
                        })
                    }
                }
            }
            client.hello = hello;
            Ok(())
        };
        match tokio::time::timeout(timeout, handshake).await {
            Ok(result) => {
                result?;
                Ok(client)
            }
            Err(_) => Err(CaptureError::ObsConnectFailed(
                "timed out waiting for OBS WebSocket Hello/Identified".to_string(),
            )),
        }
    }

    /// Hello metadata recorded during connect.
    pub fn hello(&self) -> &ObsHello {
        &self.hello
    }

    /// Send an obs-websocket v5 request and await its correlated response.
    pub async fn request(
        &mut self,
        request_type: &str,
        request_data: Value,
        timeout: Duration,
    ) -> CaptureResult<Value> {
        let request_id = format!("gegenschlag-{}", self.next_request_id);
        self.next_request_id = self.next_request_id.saturating_add(1);
        let payload = json!({
            "op": 6,
            "d": {
                "requestType": request_type,
                "requestId": request_id,
                "requestData": request_data,
            }
        });
        let payload_text = payload.to_string();
        tracing::debug!(
            request = request_type,
            request_id = request_id.as_str(),
            bytes = payload_text.len(),
            "obs-websocket request send"
        );
        self.conn.write_text(&payload_text).await?;
        let exchange = async {
            loop {
                match self.conn.read_message().await? {
                    WsMessage::Text(text) => {
                        let value: Value = serde_json::from_str(&text).map_err(|err| {
                            CaptureError::ObsProtocol(format!(
                                "invalid obs-websocket response JSON: {err}"
                            ))
                        })?;
                        let op = value.get("op").and_then(Value::as_u64);
                        match op {
                            Some(7) => {
                                let data = value.get("d").cloned().unwrap_or_else(|| json!({}));
                                if data.get("requestId").and_then(Value::as_str)
                                    != Some(request_id.as_str())
                                {
                                    continue;
                                }
                                let status = data
                                    .get("requestStatus")
                                    .cloned()
                                    .unwrap_or_else(|| json!({}));
                                let ok = status
                                    .get("result")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                if ok {
                                    tracing::debug!(
                                        request = request_type,
                                        request_id = request_id.as_str(),
                                        "obs-websocket request ok"
                                    );
                                    return Ok(data
                                        .get("responseData")
                                        .cloned()
                                        .unwrap_or(Value::Null));
                                }
                                let code = status.get("code").and_then(Value::as_i64).unwrap_or(0);
                                let comment = status
                                    .get("comment")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                tracing::debug!(
                                    request = request_type,
                                    request_id = request_id.as_str(),
                                    code,
                                    comment = comment.as_str(),
                                    "obs-websocket request failed"
                                );
                                return Err(CaptureError::ObsRequestFailed {
                                    request: request_type.to_string(),
                                    code,
                                    comment,
                                });
                            }
                            Some(5) => continue,
                            Some(other) => {
                                return Err(CaptureError::ObsProtocol(format!(
                                    "unexpected opcode {other} while waiting for response"
                                )))
                            }
                            None => {
                                return Err(CaptureError::ObsProtocol(
                                    "missing opcode in obs-websocket response".to_string(),
                                ))
                            }
                        }
                    }
                    WsMessage::Binary(_) => {
                        return Err(CaptureError::ObsProtocol(
                            "unexpected binary obs-websocket message".to_string(),
                        ))
                    }
                    WsMessage::Close { code, reason } => {
                        return Err(CaptureError::ObsProtocol(format!(
                            "OBS WebSocket closed (code {code:?}): {reason}"
                        )))
                    }
                }
            }
        };
        match tokio::time::timeout(timeout, exchange).await {
            Ok(result) => result,
            Err(_) => Err(CaptureError::ObsProtocol(format!(
                "OBS request {request_type} timed out after {} ms",
                timeout.as_millis()
            ))),
        }
    }

    /// Best-effort close handshake: send masked Close (client role), briefly
    /// wait for the server Close response, then drop the socket.
    pub async fn close(mut self) {
        if self
            .conn
            .write_close(1000, "gegenschlag done")
            .await
            .is_err()
        {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                match self.conn.read_message().await {
                    Ok(WsMessage::Close { .. }) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obs_auth_matches_protocol_document_example_vector() {
        let auth = obs_auth_string(
            "supersecretpassword",
            "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=",
            "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS3PDaeY=",
        );
        assert_eq!(auth, "1Ct943GAT+6YQUUX47Ia/ncufilbe6+oD6lY+5kaCu4=");
    }

    #[test]
    fn ws_accept_matches_rfc6455_example() {
        assert_eq!(
            ws_accept_value("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[tokio::test]
    async fn ws_extended_lengths_masking_ping_and_close_round_trip() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut conn = WsConn::accept(stream, Duration::from_secs(3), "obswebsocket.json")
                .await
                .unwrap();
            for expected_len in [300usize, 70_000usize] {
                match conn.read_message().await.unwrap() {
                    WsMessage::Text(text) => assert_eq!(text.len(), expected_len),
                    other => panic!("unexpected message: {other:?}"),
                }
                let reply = "y".repeat(expected_len);
                conn.write_text(&reply).await.unwrap();
            }
            conn.write_ping(b"p").await.unwrap();
            match conn.read_message().await.unwrap() {
                WsMessage::Text(text) => assert_eq!(text, "after-ping"),
                other => panic!("unexpected message: {other:?}"),
            }
            conn.write_text("done").await.unwrap();
            match conn.read_message().await.unwrap() {
                WsMessage::Close {
                    code: Some(1000), ..
                } => {}
                other => panic!("expected masked close, got {other:?}"),
            }
        });
        let mut client = WsConn::connect(
            "127.0.0.1",
            addr.port(),
            Duration::from_secs(3),
            "obswebsocket.json",
        )
        .await
        .unwrap();
        for size in [300usize, 70_000usize] {
            let msg = "x".repeat(size);
            client.write_text(&msg).await.unwrap();
            match client.read_message().await.unwrap() {
                WsMessage::Text(reply) => assert_eq!(reply.len(), size),
                other => panic!("unexpected reply: {other:?}"),
            }
        }
        client.write_text("after-ping").await.unwrap();
        match client.read_message().await.unwrap() {
            WsMessage::Text(reply) => assert_eq!(reply, "done"),
            other => panic!("unexpected reply: {other:?}"),
        }
        client.write_close(1000, "done").await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn mock_server_accepts_masked_ping_pong_and_close() {
        let server = crate::mock::MockObsServer::start("pw").await.unwrap();
        server.enable_ping_after_identify();
        let mut client = ObsWsClient::connect(server.port(), "pw", Duration::from_secs(2))
            .await
            .unwrap();
        let data = client
            .request("GetVersion", json!({}), Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(data["obsVersion"], "33.0.3");
        client.close().await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let errors = server.errors();
        assert!(errors.is_empty(), "mock server protocol errors: {errors:?}");
    }

    #[tokio::test]
    async fn mock_server_rejects_unmasked_client_frame() {
        let server = crate::mock::MockObsServer::start("pw").await.unwrap();
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", server.port()))
            .await
            .unwrap();
        let (mut reader, mut writer) = stream.into_split();
        writer
            .write_all(
                b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            )
            .await
            .unwrap();
        writer.flush().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = reader.read(&mut buf).await.unwrap();
        // Deliberately invalid: client->server frame with mask bit clear.
        let payload = br#"{"op":1,"d":{"rpcVersion":1}}"#;
        let mut frame = vec![0x81, payload.len() as u8];
        frame.extend_from_slice(payload);
        writer.write_all(&frame).await.unwrap();
        writer.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let errors = server.errors();
        assert!(
            errors.iter().any(|e| e.contains("unmasked")),
            "expected masking error, got {errors:?}"
        );
    }

    #[tokio::test]
    async fn client_rejects_masked_server_frame() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut conn = WsConn::accept(stream, Duration::from_secs(3), "obswebsocket.json")
                .await
                .unwrap();
            // Deliberately invalid: server->client frame with mask bit set.
            let payload = b"{\"op\":0}";
            let key = [1u8, 2, 3, 4];
            let mut frame = vec![0x81, 0x80 | payload.len() as u8];
            frame.extend_from_slice(&key);
            for (i, byte) in payload.iter().enumerate() {
                frame.push(byte ^ key[i % 4]);
            }
            conn.write_raw(&frame).await.unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
        });
        let mut client = WsConn::connect(
            "127.0.0.1",
            addr.port(),
            Duration::from_secs(3),
            "obswebsocket.json",
        )
        .await
        .unwrap();
        let err = client.read_message().await.unwrap_err();
        assert!(matches!(err, CaptureError::ObsProtocol(_)), "{err:?}");
        assert!(err.to_string().contains("masked"), "{err}");
        server.await.unwrap();
    }
}
