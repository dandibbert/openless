//! Soniox real-time Speech-to-Text client.
//!
//! Uses the Soniox real-time WebSocket protocol
//! (`wss://stt-rt.soniox.com/transcribe-websocket`): the client authenticates
//! via the WebSocket handshake `Authorization: Bearer <api_key>` header, sends
//! a single JSON config message carrying the model + audio format (without
//! `api_key`), then a stream of binary 16 kHz / 16-bit / mono PCM chunks, then
//! an empty text frame (`""`) to signal end-of-audio. The server streams back
//! JSON responses describing an evolving token list (`tokens[].{text, is_final}`)
//! until `finished == true`.
//!
//! Structurally mirrors `bailian.rs` (DashScope realtime WebSocket) so it slots
//! into the same session / `DeferredAsrBridge` / credential infrastructure.
//!
//! Key protocol difference from DashScope: Soniox streams a *linear* token list
//! per response rather than sentence ids. Final tokens (`is_final == true`) are
//! guaranteed by the spec to be emitted exactly once and never repeated, so a
//! single `String` accumulator keyed only on final tokens is correct here — no
//! need for the `BTreeMap<sentence_id, _>` dedup used in `bailian.rs`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex as ParkingMutex;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::config::{TaskSpawner, TokioTaskSpawner};
use crate::ports::{TextStreamChunk, TextStreamSink};

use super::{AudioConsumer, RawTranscript};

pub const PROVIDER_ID: &str = "soniox";
pub const DEFAULT_ENDPOINT: &str = "wss://stt-rt.soniox.com/transcribe-websocket";
pub const DEFAULT_MODEL: &str = "stt-rt-v5";

/// 100 ms of 16 kHz / 16-bit / mono PCM.
pub const TARGET_AUDIO_CHUNK_BYTES: usize = 3_200;
const BYTES_PER_MS: u64 = 32;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;
type WsSink = futures_util::stream::SplitSink<WsStream, Message>;
type SharedWriter = Arc<AsyncMutex<Option<WsSink>>>;

#[derive(Clone, Debug)]
pub struct SonioxCredentials {
    pub api_key: String,
    pub endpoint: String,
    pub model: String,
    /// 用户词典启用短语，映射为 Soniox `context.terms`（领域/专有名词偏置）。
    pub terms: Vec<String>,
    /// 用户工作语言（原生名/代码/别名），规范化并去重后映射为 Soniox `language_hints`。
    pub language_hints: Vec<String>,
}

impl SonioxCredentials {
    pub fn normalized_endpoint(&self) -> String {
        if self.endpoint.trim().is_empty() {
            return DEFAULT_ENDPOINT.to_string();
        }
        self.endpoint.trim().to_string()
    }

    pub fn normalized_model(&self) -> String {
        let model = self.model.trim();
        if model.is_empty() {
            DEFAULT_MODEL.to_string()
        } else {
            model.to_string()
        }
    }
}

/// Soniox 实时 ASR 走 WebSocket 网关，接口地址只接受 ws:// 或 wss://。
/// 用户容易把控制台 https:// 地址粘进来——那是另一套 HTTP 协议，WebSocket
/// 握手必然失败且底层报错对用户不可读。在验证入口先拦下，前端据
/// `sonioxEndpointSchemeInvalid` 错误码给出可操作提示（与 `bailian` 同形）。
pub fn endpoint_scheme_is_websocket(endpoint: &str) -> bool {
    let lower = endpoint.trim().to_ascii_lowercase();
    lower.starts_with("wss://") || lower.starts_with("ws://")
}

#[derive(Debug, thiserror::Error)]
pub enum SonioxASRError {
    #[error("credentials missing")]
    CredentialsMissing,
    #[error("connection failed: {0}")]
    ConnectionFailed(String),
    #[error("send failed: {0}")]
    SendFailed(String),
    #[error("task failed: {0}")]
    TaskFailed(String),
    #[error("Soniox stream interrupted ({code}, {error_type}): {message}")]
    Server {
        code: u64,
        error_type: String,
        message: String,
    },
    #[error("Soniox stream ended before recording stopped; transcript is incomplete")]
    UnexpectedFinish,
    #[error("no final result")]
    NoFinalResult,
    #[error("final result timed out")]
    FinalResultTimeout,
}

impl SonioxASRError {
    pub fn backend_error(&self) -> crate::BackendError {
        let retryable = matches!(
            self,
            Self::ConnectionFailed(_)
                | Self::SendFailed(_)
                | Self::NoFinalResult
                | Self::FinalResultTimeout
                | Self::UnexpectedFinish
                | Self::Server {
                    code: 408 | 429 | 500..=599,
                    ..
                }
        );
        crate::BackendError::new(
            crate::BackendErrorCode::Provider,
            format!("Soniox ASR failed: {self}"),
        )
        .retryable(retryable)
    }
}

enum SendItem {
    Audio(Vec<u8>),
    Finish(oneshot::Sender<Result<(), SonioxASRError>>),
}

#[derive(Default)]
struct SyncState {
    pending_audio: Vec<u8>,
    audio_scratch: Vec<u8>,
    bytes_received: u64,
    bytes_written: u64,
    task_started: bool,
    task_finished: bool,
    start: Option<Instant>,
    final_tx: Option<oneshot::Sender<Result<RawTranscript, SonioxASRError>>>,
    send_tx: Option<mpsc::UnboundedSender<SendItem>>,
    /// 已完成的 final token 累积文本。Soniox 保证 final token 只发一次且不变，
    /// 因此直接追加即可，无需 sentence_id 去重（与 `bailian.rs` 的 BTreeMap 方案有意 diverge）。
    final_text: String,
    config_sent: bool,
    finish_requested: bool,
    finish_sent: bool,
}

pub struct SonioxStreamingASR {
    credentials: SonioxCredentials,
    task_spawner: Arc<dyn TaskSpawner>,
    state: ParkingMutex<SyncState>,
    writer: SharedWriter,
    final_rx: ParkingMutex<Option<oneshot::Receiver<Result<RawTranscript, SonioxASRError>>>>,
    partial_sink: ParkingMutex<Option<Arc<dyn TextStreamSink>>>,
}

impl SonioxStreamingASR {
    pub fn new(credentials: SonioxCredentials) -> Self {
        Self::with_task_spawner(credentials, Arc::new(TokioTaskSpawner))
    }

    pub fn with_task_spawner(
        credentials: SonioxCredentials,
        task_spawner: Arc<dyn TaskSpawner>,
    ) -> Self {
        Self {
            credentials,
            task_spawner,
            state: ParkingMutex::new(SyncState::default()),
            writer: Arc::new(AsyncMutex::new(None)),
            final_rx: ParkingMutex::new(None),
            partial_sink: ParkingMutex::new(None),
        }
    }

    pub fn set_partial_sink(&self, sink: Arc<dyn TextStreamSink>) {
        *self.partial_sink.lock() = Some(sink);
    }

    pub async fn open_session(self: &Arc<Self>) -> Result<(), SonioxASRError> {
        let endpoint = self.credentials.normalized_endpoint();
        let request = build_connect_request(&endpoint, &self.credentials.api_key)?;

        let (ws, _resp) = tokio::time::timeout(IO_TIMEOUT, connect_async(request))
            .await
            .map_err(|_| SonioxASRError::ConnectionFailed("handshake timed out".into()))?
            .map_err(|e| SonioxASRError::ConnectionFailed(e.to_string()))?;
        let (write, read) = ws.split();
        *self.writer.lock().await = Some(write);

        let (final_tx, final_rx) = oneshot::channel();
        let (send_tx, mut send_rx) = mpsc::unbounded_channel::<SendItem>();
        {
            let mut st = self.state.lock();
            *st = SyncState::default();
            st.start = Some(Instant::now());
            st.final_tx = Some(final_tx);
            st.send_tx = Some(send_tx);
        }
        *self.final_rx.lock() = Some(final_rx);

        let writer_for_worker = Arc::clone(&self.writer);
        let weak_self = Arc::downgrade(self);
        self.task_spawner.spawn(Box::pin(async move {
            let mut heartbeat = tokio::time::interval(KEEPALIVE_INTERVAL);
            let mut next_send = None;
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let item = tokio::select! {
                    biased;
                    item = send_rx.recv() => match item { Some(item) => item, None => break },
                    _ = heartbeat.tick() => {
                        let Some(this) = weak_self.upgrade() else { break; };
                        {
                            let state = this.state.lock();
                            if state.task_finished { break; }
                            if !state.config_sent { continue; }
                        }
                        if let Err(error) = send_text(&writer_for_worker, json!({"type": "keepalive"}).to_string()).await {
                            this.finish_error(error);
                            break;
                        }
                        continue;
                    }
                };
                let Some(this) = weak_self.upgrade() else { break; };
                if this.state.lock().task_finished { break; }
                match item {
                    SendItem::Audio(chunk) => {
                        super::streaming::pace_audio(&mut next_send, chunk.len()).await;
                        if this.state.lock().task_finished { break; }
                        let bytes = chunk.len() as u64;
                        if let Err(e) = send_binary(&writer_for_worker, chunk).await {
                            this.finish_error(e);
                            break;
                        }
                        this.state.lock().bytes_written += bytes;
                    }
                    SendItem::Finish(done) => {
                        this.state.lock().finish_sent = true;
                        let result = send_text(&writer_for_worker, String::new()).await;
                        if let Err(error) = &result {
                            this.finish_error(SonioxASRError::SendFailed(error.to_string()));
                        }
                        let _ = done.send(result);
                        break;
                    }
                }
            }
        }));

        // 配置消息必须在任何音频之前发出（认证已通过 WebSocket 握手头完成）。
        send_text(
            &self.writer,
            build_config_message(
                &self.credentials.normalized_model(),
                &self.credentials.terms,
                &self.credentials.language_hints,
            ),
        )
        .await
        .inspect_err(|error| {
            self.finish_error(SonioxASRError::SendFailed(error.to_string()));
        })?;
        self.state.lock().config_sent = true;

        let weak_self = Arc::downgrade(self);
        self.task_spawner.spawn(Box::pin(async move {
            let mut read = read;
            while let Some(msg) = read.next().await {
                let Some(this) = weak_self.upgrade() else {
                    break;
                };
                match msg {
                    Ok(Message::Text(text)) => {
                        if !this.handle_text_message(&text) {
                            break;
                        }
                    }
                    Ok(Message::Close(frame)) => {
                        log::warn!("[soniox-asr] peer closed stream before finished: {frame:?}");
                        this.finish_error(SonioxASRError::NoFinalResult);
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        log::error!("[soniox-asr] receive loop error: {e}");
                        this.finish_error(SonioxASRError::ConnectionFailed(e.to_string()));
                        break;
                    }
                }
            }
            if let Some(this) = weak_self.upgrade() {
                this.finish_error(SonioxASRError::NoFinalResult);
            }
        }));

        Ok(())
    }

    pub async fn send_last_frame(&self) -> Result<(), SonioxASRError> {
        // Soniox 没有 task-started 回执：config_sent 一置位音频即可送达，消费者
        // 也据 config_sent 放行（见 consume_pcm_chunk）。这里只把残留 audio_scratch
        // 一次性 flush 再发空字符串结束信号。
        let (send_tx, tail_chunks) = {
            let mut st = self.state.lock();
            if st.task_finished {
                // Preserve the original error already delivered to final_rx.
                return Ok(());
            }
            st.finish_requested = true;
            let send_tx = st.send_tx.clone();
            if !st.pending_audio.is_empty() {
                let pending = std::mem::take(&mut st.pending_audio);
                st.audio_scratch.extend_from_slice(&pending);
            }
            let tail = if st.audio_scratch.is_empty() {
                Vec::new()
            } else {
                vec![std::mem::take(&mut st.audio_scratch)]
            };
            (send_tx, tail)
        };
        if let Some(send_tx) = send_tx {
            for chunk in tail_chunks {
                let _ = send_tx.send(SendItem::Audio(chunk));
            }
            let (done_tx, done_rx) = oneshot::channel();
            send_tx
                .send(SendItem::Finish(done_tx))
                .map_err(|_| SonioxASRError::SendFailed("send worker closed".to_string()))?;
            let pending = {
                let state = self.state.lock();
                state.bytes_received.saturating_sub(state.bytes_written)
            };
            tokio::time::timeout(super::streaming::drain_timeout(pending), done_rx)
                .await
                .map_err(|_| {
                    self.finish_error(SonioxASRError::SendFailed(
                        "audio backlog drain timed out".into(),
                    ));
                    SonioxASRError::SendFailed("audio backlog drain timed out".into())
                })?
                .map_err(|_| SonioxASRError::SendFailed("finish ack dropped".to_string()))??
        }
        Ok(())
    }

    pub async fn await_final_result(&self) -> Result<RawTranscript, SonioxASRError> {
        let rx = self.final_rx.lock().take();
        let Some(rx) = rx else {
            return Err(SonioxASRError::NoFinalResult);
        };
        let timeout = super::streaming::final_timeout(self.state.lock().bytes_received);
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            _ => {
                self.finish_error(SonioxASRError::FinalResultTimeout);
                Err(SonioxASRError::FinalResultTimeout)
            }
        }
    }

    pub fn cancel(&self) {
        let mut st = self.state.lock();
        st.pending_audio.clear();
        st.audio_scratch.clear();
        st.send_tx.take();
        st.final_tx.take();
        st.task_finished = true;
        drop(st);
        let writer = Arc::clone(&self.writer);
        self.task_spawner.spawn(Box::pin(async move {
            let _ = close_writer(&writer).await;
        }));
    }

    fn handle_text_message(&self, text: &str) -> bool {
        let value: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("[soniox-asr] invalid json event: {e}");
                return true;
            }
        };
        self.handle_response(&value)
    }

    /// 解码一条 Soniox 响应，推进 `state`。
    ///
    /// 返回 `false` 表示会话应当终止（`finished` 或致命错误），由 read loop
    /// 据此跳出；返回 `true` 表示继续接收。
    ///
    /// Soniox 响应字段：
    /// - `tokens: [{text, is_final, speaker?, language?}]`
    /// - `finished: bool`
    /// - `error_code: number | string | null`
    /// - `error_message: string | null`
    fn handle_response(&self, value: &Value) -> bool {
        if self.state.lock().task_finished {
            return false;
        }
        // 错误优先：error_code 出现即终止并回报（与 Soniox 文档约定一致）。
        if let Some(code) = value
            .get("error_code")
            .filter(|code| !code.is_null() && code.as_str() != Some(""))
        {
            let message = value
                .get("error_message")
                .and_then(Value::as_str)
                .unwrap_or("soniox task failed")
                .to_string();
            let error_type = value["error_type"]
                .as_str()
                .unwrap_or("unknown")
                .to_string();
            log::error!(
                "[soniox-asr] server error code={code} type={error_type} request_id={:?}",
                value["request_id"].as_str()
            );
            self.finish_error(match code.as_u64() {
                Some(code) => SonioxASRError::Server {
                    code,
                    error_type,
                    message,
                },
                None => SonioxASRError::TaskFailed(message),
            });
            return false;
        }

        // 追加 final token 文本。非 final token 会随后续响应变化/被替换，
        // 不能累积，否则会重复（与 Soniox 文档「final tokens are sent only
        // once and never repeated」一致）。
        if let Some(tokens) = value.get("tokens").and_then(Value::as_array) {
            for token in tokens {
                let is_final = token
                    .get("is_final")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !is_final {
                    continue;
                }
                if let Some(text) = token.get("text").and_then(Value::as_str) {
                    if !text.is_empty() && !matches!(text, "<end>" | "<fin>") {
                        self.state.lock().final_text.push_str(text);
                    }
                }
            }
        }

        self.mark_task_started();
        if let Some(sink) = self.partial_sink.lock().clone() {
            let text = self.state.lock().final_text.clone();
            if !text.is_empty() {
                let _ = sink.publish(TextStreamChunk { text, offset: 0 });
            }
        }

        if value
            .get("finished")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let finish_sent = self.state.lock().finish_sent;
            if finish_sent {
                self.finish_success();
            } else {
                self.finish_error(SonioxASRError::UnexpectedFinish);
            }
            false
        } else {
            true
        }
    }

    fn mark_task_started(&self) {
        // Soniox 没有 task-started 回执：config 一发出音频即可送达（consume_pcm_chunk
        // 据 config_sent 放行）。首次响应到来时把 open_session 之后可能暂存的
        // pending_audio 一次性 flush，作为 config_sent 置位竞态的稳妥兜底。
        let mut st = self.state.lock();
        if st.task_started {
            return;
        }
        st.task_started = true;
        if !st.pending_audio.is_empty() && st.config_sent {
            let pending = std::mem::take(&mut st.pending_audio);
            st.audio_scratch.extend_from_slice(&pending);
            let send_tx = st.send_tx.clone();
            let chunks = drain_audio_chunks(&mut st.audio_scratch);
            if let Some(tx) = send_tx {
                for chunk in chunks {
                    let _ = tx.send(SendItem::Audio(chunk));
                }
            }
        }
    }

    fn finish_success(&self) {
        let (tx, text, duration_ms) = {
            let mut st = self.state.lock();
            if st.task_finished {
                return;
            }
            st.task_finished = true;
            st.send_tx.take();
            let text = std::mem::take(&mut st.final_text);
            let duration_ms = if st.bytes_received > 0 {
                st.bytes_received / BYTES_PER_MS
            } else {
                st.start
                    .map(|start| start.elapsed().as_millis() as u64)
                    .unwrap_or_default()
            };
            (st.final_tx.take(), text, duration_ms)
        };
        if let Some(tx) = tx {
            let _ = tx.send(Ok(RawTranscript { text, duration_ms }));
        }
        self.close_on_runtime();
    }

    fn finish_error(&self, error: SonioxASRError) {
        let tx = {
            let mut st = self.state.lock();
            if st.task_finished {
                return;
            }
            st.task_finished = true;
            log::error!("[soniox-asr] stream failed: {error}; received_audio_ms={} retained_chars={} finish_requested={}", st.bytes_received / BYTES_PER_MS, st.final_text.chars().count(), st.finish_requested);
            st.pending_audio.clear();
            st.audio_scratch.clear();
            st.send_tx.take();
            st.final_tx.take()
        };
        if let Some(sink) = self.partial_sink.lock().clone() {
            let _ = sink.fail(error.backend_error());
        }
        if let Some(tx) = tx {
            let _ = tx.send(Err(error));
        }
        self.close_on_runtime();
    }

    fn close_on_runtime(&self) {
        let writer = Arc::clone(&self.writer);
        self.task_spawner.spawn(Box::pin(async move {
            let _ = close_writer(&writer).await;
        }));
    }
}

impl AudioConsumer for SonioxStreamingASR {
    fn consume_pcm_chunk(&self, pcm: &[u8]) {
        if pcm.is_empty() {
            return;
        }
        let (send_tx, chunks) = {
            let mut st = self.state.lock();
            if st.task_finished || st.finish_requested {
                return;
            }
            st.bytes_received = st.bytes_received.saturating_add(pcm.len() as u64);
            if !st.config_sent {
                st.pending_audio.extend_from_slice(pcm);
                return;
            }
            st.audio_scratch.extend_from_slice(pcm);
            let chunks = drain_audio_chunks(&mut st.audio_scratch);
            (st.send_tx.clone(), chunks)
        };
        if let Some(tx) = send_tx {
            for chunk in chunks {
                let _ = tx.send(SendItem::Audio(chunk));
            }
        }
    }
}

impl Drop for SonioxStreamingASR {
    fn drop(&mut self) {
        self.state.get_mut().send_tx.take();
        let writer = Arc::clone(&self.writer);
        self.task_spawner.spawn(Box::pin(async move {
            let _ = close_writer(&writer).await;
        }));
    }
}

fn drain_audio_chunks(buffer: &mut Vec<u8>) -> Vec<Vec<u8>> {
    super::streaming::drain_chunks(buffer, TARGET_AUDIO_CHUNK_BYTES)
}

/// 将用户配置的工作语言列表映射为去重后的 Soniox ISO 639-1 语言码。
/// 无法识别或空白的条目会被忽略；结果保留首次出现顺序。
pub fn normalize_language_hints(languages: &[String]) -> Vec<String> {
    let mut hints = Vec::new();
    for language in languages {
        if let Some(code) = crate::language_catalog::asr_language_code(language) {
            if !hints.contains(&code) {
                hints.push(code);
            }
        }
    }
    hints
}

/// 构造带 `Authorization: Bearer <api_key>` 握手头的 Soniox WebSocket 请求。
///
/// 根据 Soniox 2027-01-15 生效的认证迁移要求，API Key 必须在建立连接时通过
/// `Authorization` 请求头（或协议列表）发送，而不再放在首条 JSON 配置消息中。
pub fn build_connect_request(
    endpoint: &str,
    api_key: &str,
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, SonioxASRError> {
    let api_key = api_key.trim();
    if api_key.is_empty() {
        return Err(SonioxASRError::CredentialsMissing);
    }
    let mut request = endpoint
        .into_client_request()
        .map_err(|e| SonioxASRError::ConnectionFailed(e.to_string()))?;
    let mut authorization = format!("Bearer {api_key}")
        .parse::<tokio_tungstenite::tungstenite::http::HeaderValue>()
        .map_err(|_| SonioxASRError::CredentialsMissing)?;
    authorization.set_sensitive(true);
    request.headers_mut().insert("Authorization", authorization);
    Ok(request)
}

/// 构造 Soniox 初始配置消息。
///
/// - `audio_format: "pcm_s16le"` + `sample_rate: 16000` + `num_channels: 1`
///   直接匹配 OpenLess recorder 的原始输出，无需转码容器。
/// - `enable_endpoint_detection: true`：说话人停顿时让服务端 finalize 当前
///   词汇，使最终文本更干净（与 app 其它流式 provider 的收尾语义对齐）。
/// - `language_hints`：将用户工作语言经 `language_catalog::asr_language_code`
///   映射并去重后传入；未配置有效语言时省略该字段以保留自动识别。
/// - `context.terms`：把用户词典启用的短语作为领域/专有名词偏置喂给模型。
pub fn build_config_message(model: &str, terms: &[String], language_hints: &[String]) -> String {
    let mut config = json!({
        "model": model,
        "audio_format": "pcm_s16le",
        "sample_rate": 16_000,
        "num_channels": 1,
        "enable_endpoint_detection": true,
    });

    let language_hints = normalize_language_hints(language_hints);
    if !language_hints.is_empty() {
        config["language_hints"] = json!(language_hints);
    }

    let terms: Vec<&str> = terms
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !terms.is_empty() {
        config["context"] = json!({ "terms": terms });
    }

    config.to_string()
}

async fn send_text(writer: &SharedWriter, text: String) -> Result<(), SonioxASRError> {
    send_message(writer, Message::Text(text.into())).await
}

async fn send_binary(writer: &SharedWriter, data: Vec<u8>) -> Result<(), SonioxASRError> {
    send_message(writer, Message::Binary(data.into())).await
}

async fn send_message(writer: &SharedWriter, message: Message) -> Result<(), SonioxASRError> {
    tokio::time::timeout(IO_TIMEOUT, async {
        let mut guard = writer.lock().await;
        let Some(ws) = guard.as_mut() else {
            return Err(SonioxASRError::ConnectionFailed(
                "websocket writer not available".to_string(),
            ));
        };
        ws.send(message)
            .await
            .map_err(|e| SonioxASRError::SendFailed(e.to_string()))
    })
    .await
    .map_err(|_| SonioxASRError::SendFailed("write timed out".into()))?
}

async fn close_writer(writer: &SharedWriter) -> Result<(), SonioxASRError> {
    let _ = tokio::time::timeout(IO_TIMEOUT, async {
        let mut guard = writer.lock().await;
        if let Some(mut ws) = guard.take() {
            let _ = ws.close().await;
        }
    })
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds() -> SonioxCredentials {
        SonioxCredentials {
            api_key: "sk-test".to_string(),
            endpoint: String::new(),
            model: String::new(),
            terms: Vec::new(),
            language_hints: Vec::new(),
        }
    }

    fn make_asr() -> SonioxStreamingASR {
        SonioxStreamingASR::new(creds())
    }

    fn make_response(tokens: &[(&str, bool)], finished: bool) -> Value {
        let tokens: Vec<Value> = tokens
            .iter()
            .map(|(text, is_final)| json!({ "text": text, "is_final": is_final }))
            .collect();
        json!({ "tokens": tokens, "finished": finished })
    }

    fn tokens_of(asr: &SonioxStreamingASR) -> String {
        asr.state.lock().final_text.clone()
    }

    fn is_finished(asr: &SonioxStreamingASR) -> bool {
        asr.state.lock().task_finished
    }

    /// 安装一个 oneshot 终结 channel，让 `finish_success`/`finish_error` 的产出
    /// 能被取回（`open_session` 真实路径会装一个；单测里不走网络，直接手动装一个）。
    /// 返回 receiver 供断言 await。
    fn install_final_tx(
        asr: &SonioxStreamingASR,
    ) -> oneshot::Receiver<Result<RawTranscript, SonioxASRError>> {
        let (tx, rx) = oneshot::channel();
        let mut state = asr.state.lock();
        state.final_tx = Some(tx);
        state.finish_requested = true;
        state.finish_sent = true;
        rx
    }

    #[test]
    fn connect_request_sets_sensitive_bearer_authorization_header() {
        let request = build_connect_request(DEFAULT_ENDPOINT, "  sk-test  ").unwrap();
        assert_eq!(request.headers()["Authorization"], "Bearer sk-test");
        assert!(request.headers()["Authorization"].is_sensitive());

        assert!(matches!(
            build_connect_request(DEFAULT_ENDPOINT, "   "),
            Err(SonioxASRError::CredentialsMissing)
        ));
        assert!(matches!(
            build_connect_request(DEFAULT_ENDPOINT, "bad\nkey"),
            Err(SonioxASRError::CredentialsMissing)
        ));
    }

    #[test]
    fn config_message_has_required_fields() {
        let msg = build_config_message("stt-rt-v5", &[], &[]);
        let v: Value = serde_json::from_str(&msg).unwrap();
        assert!(
            v.get("api_key").is_none(),
            "api_key must be sent via Authorization header, not in start message"
        );
        assert_eq!(v["model"], "stt-rt-v5");
        assert_eq!(v["audio_format"], "pcm_s16le");
        assert_eq!(v["sample_rate"], 16_000);
        assert_eq!(v["num_channels"], 1);
        assert_eq!(v["enable_endpoint_detection"], true);
        assert!(
            v.get("language_hints").is_none(),
            "no working languages -> omit language_hints for auto detection"
        );
        assert!(v.get("context").is_none(), "no terms -> no context block");
    }

    #[test]
    fn config_message_includes_terms_when_present() {
        let terms = vec![
            "Celebrex".to_string(),
            "  ".to_string(),
            "Zyrtec".to_string(),
        ];
        let msg = build_config_message("stt-rt-v5", &terms, &[]);
        let v: Value = serde_json::from_str(&msg).unwrap();
        let context_terms = v["context"]["terms"].as_array().unwrap();
        // 空白项被过滤
        assert_eq!(context_terms.len(), 2);
        assert_eq!(context_terms[0], "Celebrex");
        assert_eq!(context_terms[1], "Zyrtec");
    }

    #[test]
    fn config_message_maps_and_deduplicates_language_hints() {
        let languages = vec![
            "简体中文".to_string(),
            "繁体中文".to_string(),
            "zh-CN".to_string(),
            "English".to_string(),
            "unknown-lang".to_string(),
            "  ".to_string(),
            "日本語".to_string(),
        ];
        let msg = build_config_message("stt-rt-v6", &[], &languages);
        let v: Value = serde_json::from_str(&msg).unwrap();
        assert_eq!(v["language_hints"], json!(["zh", "en", "ja"]));

        // 仅含无效/空白语言时同样省略 language_hints，保留自动识别。
        let invalid_only = vec!["".to_string(), "  ".to_string(), "Klingon".to_string()];
        let msg_invalid = build_config_message("stt-rt-v6", &[], &invalid_only);
        let v_invalid: Value = serde_json::from_str(&msg_invalid).unwrap();
        assert!(v_invalid.get("language_hints").is_none());
    }

    #[tokio::test]
    async fn handle_response_accumulates_only_final_tokens() {
        let asr = make_asr();
        let rx = install_final_tx(&asr);

        let resp = make_response(&[("How", false), ("'re", false)], false);
        asr.handle_response(&resp);
        assert_eq!(tokens_of(&asr), "", "non-final tokens must not accumulate");

        let resp = make_response(&[("How", true), (" ", true), ("are", false)], false);
        asr.handle_response(&resp);
        assert_eq!(tokens_of(&asr), "How ");

        // finished 响应到达后 finish_success 会 take final_text 并通过 oneshot
        // 交付最终转写；这里从 oneshot receiver 取回并对它断言，而不是读已被
        // take 清空的 final_text。
        let resp = make_response(&[("you", true), ("?", true)], true);
        asr.handle_response(&resp);
        assert!(is_finished(&asr));
        let transcript = rx.await.unwrap().unwrap();
        assert_eq!(transcript.text, "How you?");
    }

    #[tokio::test]
    async fn handle_response_delivers_full_transcript_on_finish() {
        // 与上面互补：验收最终文本走 oneshot 交付路径，对齐真实使用。
        let asr = make_asr();
        let rx = install_final_tx(&asr);

        let r1 = make_response(&[("How", false)], false);
        asr.handle_response(&r1);
        let r2 = make_response(
            &[("How", true), (" ", true), ("are", true), (" you", true)],
            false,
        );
        asr.handle_response(&r2);
        let r3 = make_response(&[("?", true)], true);
        asr.handle_response(&r3);

        let transcript = rx.await.unwrap().unwrap();
        assert_eq!(transcript.text, "How are you?");
    }

    #[test]
    fn handle_response_handles_error_code() {
        let asr = make_asr();
        let err = json!({
            "error_code": "invalidApiKey",
            "error_message": "API key is invalid",
            "tokens": [],
            "finished": true,
        });
        asr.handle_response(&err);
        assert!(is_finished(&asr), "error code must finish session");
        assert!(tokens_of(&asr).is_empty());
    }

    #[tokio::test]
    async fn handle_response_partial_then_final_preserves_order() {
        // 模拟逐字演化：先非 final 的 "How"，再 final 的 "How", final 的 " are"，
        // 非 final 的 "you"；最终 final 的 "you"。只应累积 final 项且顺序保留。
        let asr = make_asr();
        let rx = install_final_tx(&asr);

        let r1 = make_response(&[("How", false)], false);
        asr.handle_response(&r1);
        assert_eq!(tokens_of(&asr), "");

        let r2 = make_response(&[("How", true), (" are", true)], false);
        asr.handle_response(&r2);
        assert_eq!(tokens_of(&asr), "How are");

        let r3 = make_response(&[("you", false), ("?", false)], false);
        asr.handle_response(&r3);
        assert_eq!(tokens_of(&asr), "How are", "non-final must not duplicate");

        let r4 = make_response(&[("you", true), ("?", true)], true);
        asr.handle_response(&r4);
        // finished 后 final_text 被 take 并通过 oneshot 交付，最终文本走
        // oneshot receiver（与真实 await_final_result 路径一致）。
        let transcript = rx.await.unwrap().unwrap();
        assert_eq!(transcript.text, "How areyou?");
    }

    #[test]
    fn empty_key_rejected_before_connection() {
        let creds = SonioxCredentials {
            api_key: "  ".to_string(),
            endpoint: DEFAULT_ENDPOINT.to_string(),
            model: DEFAULT_MODEL.to_string(),
            terms: Vec::new(),
            language_hints: Vec::new(),
        };
        let asr = std::sync::Arc::new(SonioxStreamingASR::new(creds));
        // open_session 需要 tokio runtime；这里只断言 api_key 校验路径，
        // 不真正握手。
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(async move { asr.open_session().await })
            .unwrap_err();
        assert!(matches!(err, SonioxASRError::CredentialsMissing));
    }

    #[test]
    fn endpoint_scheme_validation() {
        assert!(endpoint_scheme_is_websocket("wss://stt-rt.soniox.com/x"));
        assert!(endpoint_scheme_is_websocket("ws://localhost:9000/x"));
        assert!(!endpoint_scheme_is_websocket("https://stt-rt.soniox.com/x"));
        assert!(!endpoint_scheme_is_websocket("stt-rt.soniox.com"));
    }

    #[test]
    fn normalized_endpoint_falls_back_to_default() {
        let c = SonioxCredentials {
            api_key: "k".into(),
            endpoint: "  ".into(),
            model: "  ".into(),
            terms: Vec::new(),
            language_hints: Vec::new(),
        };
        assert_eq!(c.normalized_endpoint(), DEFAULT_ENDPOINT);
        assert_eq!(c.normalized_model(), DEFAULT_MODEL);
    }

    #[derive(Default)]
    struct LiveCapture {
        text: ParkingMutex<String>,
        errors: ParkingMutex<Vec<crate::BackendError>>,
        failed: tokio::sync::Notify,
    }

    impl TextStreamSink for LiveCapture {
        fn publish(&self, chunk: TextStreamChunk) -> Result<(), crate::BackendError> {
            *self.text.lock() = chunk.text;
            Ok(())
        }

        fn fail(&self, error: crate::BackendError) -> Result<(), crate::BackendError> {
            self.errors.lock().push(error);
            self.failed.notify_one();
            Ok(())
        }
    }

    #[tokio::test]
    async fn numeric_server_error_is_not_a_successful_partial() {
        for code in [408, 429, 503, 401] {
            let asr = make_asr();
            let rx = install_final_tx(&asr);
            let capture = Arc::new(LiveCapture::default());
            asr.set_partial_sink(capture.clone());
            asr.handle_response(&make_response(&[("retained draft", true)], false));
            assert!(!asr.handle_response(&json!({"error_code": code, "error_type": "test_error", "error_message": "stream interrupted"})));
            assert!(
                matches!(rx.await.unwrap(), Err(SonioxASRError::Server { code: actual, .. }) if actual == code)
            );
            assert_eq!(*capture.text.lock(), "retained draft");
            assert_eq!(capture.errors.lock().len(), 1);
            assert_eq!(capture.errors.lock()[0].retryable, code != 401);
            asr.finish_error(SonioxASRError::NoFinalResult);
            assert_eq!(capture.errors.lock().len(), 1);
        }
    }

    #[tokio::test]
    async fn endpoint_markers_are_not_transcript_text() {
        let asr = make_asr();
        let rx = install_final_tx(&asr);
        asr.handle_response(&make_response(
            &[
                ("first", true),
                ("<end>", true),
                (" second", true),
                ("<fin>", true),
            ],
            true,
        ));
        assert_eq!(rx.await.unwrap().unwrap().text, "first second");
    }

    #[tokio::test]
    async fn finished_before_end_of_audio_is_an_interruption() {
        let asr = make_asr();
        let rx = install_final_tx(&asr);
        asr.state.lock().finish_sent = false;
        assert!(!asr.handle_response(&make_response(&[("truncated", true)], true)));
        assert!(matches!(
            rx.await.unwrap(),
            Err(SonioxASRError::UnexpectedFinish)
        ));
    }

    #[tokio::test]
    async fn peer_disconnect_notifies_before_user_stops_and_rejects_partial_success() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut credentials = creds();
        credentials.endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
            let Message::Text(config) = ws.next().await.unwrap().unwrap() else {
                panic!("expected config first");
            };
            assert_eq!(
                serde_json::from_str::<Value>(&config).unwrap()["model"],
                DEFAULT_MODEL
            );
            ws.send(Message::Text(
                make_response(&[("only first half", true)], false)
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            ws.close(None).await.unwrap();
        });
        let asr = Arc::new(SonioxStreamingASR::new(credentials));
        let capture = Arc::new(LiveCapture::default());
        asr.set_partial_sink(capture.clone());
        asr.open_session().await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), capture.failed.notified())
            .await
            .unwrap();
        assert_eq!(*capture.text.lock(), "only first half");
        assert_eq!(
            capture.errors.lock().len(),
            1,
            "must alert without waiting for key release"
        );
        asr.consume_pcm_chunk(&vec![0; TARGET_AUDIO_CHUNK_BYTES]);
        assert!(asr.state.lock().audio_scratch.is_empty());
        asr.send_last_frame().await.unwrap();
        assert!(asr.await_final_result().await.is_err());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn complete_long_recording_requires_all_audio_then_finished() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut credentials = creds();
        credentials.endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let bytes = 90 * 16_000 * 2;
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
            assert!(matches!(
                ws.next().await.unwrap().unwrap(),
                Message::Text(_)
            ));
            let mut received = 0;
            while let Some(message) = ws.next().await {
                match message.unwrap() {
                    Message::Binary(audio) => received += audio.len(),
                    Message::Text(text) if text.is_empty() => break,
                    Message::Text(_) => {}
                    other => panic!("unexpected frame {other:?}"),
                }
            }
            assert_eq!(received, bytes);
            // Keep this a real socket/clock test: paused time can race kernel IO
            // readiness and falsely expire a timeout before a response is read.
            tokio::time::sleep(Duration::from_secs(13)).await;
            ws.send(Message::Text(
                make_response(&[("full transcript", true), ("<end>", true)], true)
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        });
        let asr = Arc::new(SonioxStreamingASR::new(credentials));
        asr.open_session().await.unwrap();
        asr.consume_pcm_chunk(&vec![0; bytes]);
        asr.send_last_frame().await.unwrap();
        let result = asr.await_final_result().await.unwrap();
        assert_eq!(result.text, "full transcript");
        assert_eq!(result.duration_ms, 90_000);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn idle_audio_gap_sends_keepalive_without_ending_session() {
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut credentials = creds();
        credentials.endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            #[allow(clippy::result_large_err)]
            let check_request = |req: &Request, resp: Response| {
                assert_eq!(
                    req.headers()
                        .get("Authorization")
                        .and_then(|v| v.to_str().ok()),
                    Some("Bearer sk-test")
                );
                Ok(resp)
            };
            let mut ws = tokio_tungstenite::accept_hdr_async(socket, check_request)
                .await
                .unwrap();
            let Message::Text(config) = ws.next().await.unwrap().unwrap() else {
                panic!("expected config");
            };
            assert!(
                serde_json::from_str::<Value>(&config)
                    .unwrap()
                    .get("api_key")
                    .is_none(),
                "start message must omit deprecated api_key field"
            );
            let Message::Text(keepalive) = ws.next().await.unwrap().unwrap() else {
                panic!("expected keepalive");
            };
            assert_eq!(
                serde_json::from_str::<Value>(&keepalive).unwrap(),
                json!({"type": "keepalive"})
            );
            ws.close(None).await.unwrap();
        });
        let asr = Arc::new(SonioxStreamingASR::new(credentials));
        asr.open_session().await.unwrap();
        tokio::time::timeout(KEEPALIVE_INTERVAL + Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
        assert!(asr.await_final_result().await.is_err());
    }
}
