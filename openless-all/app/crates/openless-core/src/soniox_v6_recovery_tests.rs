use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;

use crate::asr::soniox::{PROVIDER_ID as SONIOX_PROVIDER_ID, TARGET_AUDIO_CHUNK_BYTES};
use crate::asr::soniox_recovery::{self, HOP, RATE};
use crate::auxiliary::{AsrCallLabel, AuxiliaryApi, AuxiliaryService, RetranscriptionRequest};
use crate::cloud_providers::SharedCloudTranscriptionEngine;
use crate::credentials::{
    CredentialKey, CredentialNamespace, CredentialStore, InMemoryCredentialStore, ProviderSlot,
    SecretValue, ASR_API_KEY_ACCOUNT, ASR_ENDPOINT_ACCOUNT, ASR_MODEL_ACCOUNT,
};
use crate::dictation_context::{DictationContext, DictationStartOptions, ProviderInvocation};
use crate::dictation_engine::PipelineDictationEngine;
use crate::ports::{
    ActiveRecording, AudioConsumer, AudioRecorder, DictationEngine, EngineProgress,
    EngineProgressSink, PreparedTranscription, RecordingArchive, RecordingProgressSink,
    TextStreamSink, TranscriptOutput, TranscriptionEngine, TranscriptionSession,
};
use crate::preferences::PreferencesStore;
use crate::shared_types::UserPreferences;
use crate::style_pack_store::StylePackStore;
use crate::style_packs::builtin_style_pack_for_mode;
use crate::testing::FixtureTextPolisher;
use crate::types::SessionId;
use crate::vocabulary::DictionaryStore;
use crate::{BackendError, BackendErrorCode, TokioTaskSpawner};

fn archive_request(archive: Arc<dyn RecordingArchive>) -> RetranscriptionRequest {
    RetranscriptionRequest { archive, pipeline_mode: None, style_pack_id: None, omni_provider_id: None, translation_active: false, front_app: None }
}

fn tone(frames: usize, peak: f64) -> Vec<i16> {
    let len = frames * HOP;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let t = (i as f64 + 0.5) / (HOP as f64);
        let sample = (peak * (2.0 * std::f64::consts::PI * t).sin()).round_ties_even();
        out.push(sample.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16);
    }
    out
}

fn encode_s16le(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Synthetic low-dynamic PCM (3.0 s) that triggers `RecoveryStrategy::GainAndLimit`.
fn low_dynamic_pcm() -> Vec<u8> {
    let mut samples = tone(600, 60.0);
    let speech = tone(200, 1400.0);
    samples[120 * HOP..320 * HOP].copy_from_slice(&speech);
    let transient = tone(5, 16_000.0);
    samples[490 * HOP..495 * HOP].copy_from_slice(&transient);
    encode_s16le(&samples)
}

/// Synthetic loud-onset PCM (3.8 s) that triggers `RecoveryStrategy::FirstBurstAttenuate`.
fn first_burst_pcm() -> Vec<u8> {
    let mut samples = tone(760, 100.0);
    let burst = tone(36, 20_000.0);
    samples[130 * HOP..166 * HOP].copy_from_slice(&burst);
    let speech = tone(150, 13_000.0);
    samples[600 * HOP..750 * HOP].copy_from_slice(&speech);
    encode_s16le(&samples)
}

struct InMemoryArchive {
    pcm: Vec<u8>,
    write_error: Option<String>,
    available: AtomicBool,
}

impl InMemoryArchive {
    fn new(pcm: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            pcm,
            write_error: None,
            available: AtomicBool::new(true),
        })
    }
}

impl RecordingArchive for InMemoryArchive {
    fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    fn pcm_byte_len(&self) -> BoxFuture<'static, Result<u64, BackendError>> {
        let len = self.pcm.len() as u64;
        Box::pin(async move { Ok(len) })
    }

    fn read_pcm(&self) -> BoxFuture<'static, Result<Vec<u8>, BackendError>> {
        let pcm = self.pcm.clone();
        Box::pin(async move { Ok(pcm) })
    }

    fn read_pcm_range(
        &self,
        offset: u64,
        len: usize,
    ) -> BoxFuture<'static, Result<Vec<u8>, BackendError>> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.pcm.len());
        let end = start.saturating_add(len).min(self.pcm.len());
        let slice = self.pcm[start..end].to_vec();
        Box::pin(async move { Ok(slice) })
    }

    fn write_error(&self) -> Option<String> {
        self.write_error.clone()
    }

    fn discard(&self) -> BoxFuture<'static, Result<(), BackendError>> {
        self.available.store(false, Ordering::Release);
        Box::pin(async { Ok(()) })
    }
}

struct StaticRecorder {
    pcm: Vec<u8>,
    archive: Option<Arc<dyn RecordingArchive>>,
}

struct StaticRecording(Option<Arc<dyn RecordingArchive>>);

impl ActiveRecording for StaticRecording {
    fn archive(&self) -> Option<Arc<dyn RecordingArchive>> {
        self.0.clone()
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Result<(), BackendError>> {
        Box::pin(async { Ok(()) })
    }
}

impl AudioRecorder for StaticRecorder {
    fn start(
        &self,
        _session_id: SessionId,
        _context: Arc<DictationContext>,
        consumer: Arc<dyn AudioConsumer>,
        _progress: Arc<dyn RecordingProgressSink>,
    ) -> BoxFuture<'static, Result<Box<dyn ActiveRecording>, BackendError>> {
        let pcm = self.pcm.clone();
        let archive = self.archive.clone();
        Box::pin(async move {
            for chunk in pcm.chunks(TARGET_AUDIO_CHUNK_BYTES) {
                consumer.consume_pcm_chunk(chunk);
            }
            Ok(Box::new(StaticRecording(archive)) as Box<dyn ActiveRecording>)
        })
    }
}

#[derive(Default)]
struct CaptureProgress;

impl RecordingProgressSink for CaptureProgress {
    fn publish_level(&self, _elapsed_ms: u64, _level: f32) -> Result<(), BackendError> {
        Ok(())
    }
}

impl EngineProgressSink for CaptureProgress {
    fn publish(
        &self,
        _session_id: SessionId,
        _progress: EngineProgress,
    ) -> Result<(), BackendError> {
        Ok(())
    }
}

struct ObservedWsRequest {
    config: serde_json::Value,
    pcm: Vec<u8>,
    saw_end_frame: bool,
}

async fn write_soniox_creds(store: &InMemoryCredentialStore, endpoint: &str, model: &str) {
    for (account, value) in [
        (ASR_API_KEY_ACCOUNT, "soniox-test-key"),
        (ASR_ENDPOINT_ACCOUNT, endpoint),
        (ASR_MODEL_ACCOUNT, model),
    ] {
        store
            .write(
                CredentialKey {
                    namespace: CredentialNamespace::Asr,
                    provider_id: Some(SONIOX_PROVIDER_ID.to_string()),
                    account: account.to_string(),
                },
                SecretValue::new(value),
            )
            .await
            .unwrap();
    }
}

async fn spawn_soniox_mock_server(
    responses: Vec<(&'static str, Duration)>,
) -> (String, tokio::task::JoinHandle<Vec<ObservedWsRequest>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let mut observed = Vec::new();
        for (text, delay) in responses {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
            let Message::Text(config_text) = ws.next().await.unwrap().unwrap() else {
                panic!("expected Soniox config JSON first");
            };
            let config: serde_json::Value = serde_json::from_str(&config_text).unwrap();
            let mut pcm = Vec::new();
            let mut saw_end_frame = false;
            while let Some(Ok(frame)) = ws.next().await {
                match frame {
                    Message::Binary(bytes) => pcm.extend_from_slice(&bytes),
                    Message::Text(ref t) if t.is_empty() => {
                        saw_end_frame = true;
                        break;
                    }
                    Message::Text(_) => {}
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let tokens = if text.is_empty() {
                serde_json::json!([])
            } else {
                serde_json::json!([
                    { "text": text, "is_final": true },
                    { "text": "<end>", "is_final": true }
                ])
            };
            let _ = ws
                .send(Message::Text(
                    serde_json::json!({
                        "tokens": tokens,
                        "finished": true
                    })
                    .to_string()
                    .into(),
                ))
                .await;
            observed.push(ObservedWsRequest {
                config,
                pcm,
                saw_end_frame,
            });
        }
        observed
    });
    (endpoint, handle)
}

fn soniox_context(model: &str, stable: bool) -> Arc<DictationContext> {
    let preferences = UserPreferences {
        working_languages: vec!["简体中文".to_string()],
        active_asr_provider: SONIOX_PROVIDER_ID.to_string(),
        ..UserPreferences::default()
    };
    let pack = builtin_style_pack_for_mode(crate::shared_types::PolishMode::Raw);
    let mut asr = ProviderInvocation::new(SONIOX_PROVIDER_ID, SONIOX_PROVIDER_ID);
    asr.model = Some(model.to_string());
    let providers = crate::dictation_context::DictationProviderInvocations::new(
        asr,
        ProviderInvocation::for_provider("unused-llm"),
        ProviderInvocation::for_provider("unused-omni"),
    );
    let mut context = DictationContext::capture(
        &preferences,
        &pack,
        providers,
        vec!["OpenLess".to_string()],
        Vec::new(),
        &DictationStartOptions::default(),
        &crate::PlatformProfile::portable(),
    );
    context.recording.transcribe_after_stop = stable;
    Arc::new(context)
}

#[tokio::test]
async fn live_and_stable_entries_recover_empty_soniox_v6_over_loopback_websocket() {
    let original_pcm = low_dynamic_pcm();
    let expected_candidate = soniox_recovery::prepare_candidate(&original_pcm);
    assert!(expected_candidate.is_changed());
    let expected_duration_ms = crate::long_recording::duration_ms(original_pcm.len() as u64);

    for stable in [false, true] {
        let (endpoint, server) = spawn_soniox_mock_server(vec![
            ("", Duration::from_millis(10)),
            ("群组详情里的文件和链接列表", Duration::from_millis(40)),
        ])
        .await;

        let store = Arc::new(InMemoryCredentialStore::default());
        write_soniox_creds(&store, &endpoint, "stt-rt-v6").await;
        let transcription = Arc::new(SharedCloudTranscriptionEngine::new(store));
        let archive = InMemoryArchive::new(original_pcm.clone());
        let recorder = Arc::new(StaticRecorder {
            pcm: original_pcm.clone(),
            archive: Some(archive.clone()),
        });
        let engine = PipelineDictationEngine::new(
            recorder,
            transcription,
            Arc::new(FixtureTextPolisher::successful("must-not-run-in-raw")),
        );

        let session_id = SessionId::new();
        let context = soniox_context("stt-rt-v6", stable);
        let progress = Arc::new(CaptureProgress);
        engine
            .start(session_id, context, progress.clone())
            .await
            .unwrap();
        let result = engine.finish(session_id, progress).await.unwrap();

        assert_eq!(result.raw_text, "群组详情里的文件和链接列表");
        assert_eq!(result.polished_text, "群组详情里的文件和链接列表");
        assert_eq!(result.duration_ms, expected_duration_ms);
        assert_eq!(
            archive.pcm, original_pcm,
            "original archive must stay untouched"
        );

        let requests = server.await.unwrap();
        assert_eq!(
            requests.len(),
            2,
            "stable={stable}: expected exactly 2 Soniox WS calls"
        );
        assert_eq!(requests[0].pcm, original_pcm);
        assert!(requests[0].saw_end_frame);
        assert_eq!(requests[1].pcm, expected_candidate.pcm);
        assert_ne!(requests[1].pcm, original_pcm);
        assert!(requests[1].saw_end_frame);
        assert_eq!(requests[1].config["model"], "stt-rt-v6");
        assert_eq!(
            requests[1].config["language_hints"],
            serde_json::json!(["zh"])
        );
        assert_eq!(
            requests[1].config["context"]["terms"],
            serde_json::json!(["OpenLess"])
        );
        assert_eq!(requests[1].config["enable_endpoint_detection"], true);
    }
}

#[tokio::test]
async fn history_retranscribe_recovers_empty_soniox_v6_over_loopback_websocket_and_preserves_archive(
) {
    let original_pcm = first_burst_pcm();
    let expected_candidate = soniox_recovery::prepare_candidate(&original_pcm);
    assert!(expected_candidate.is_changed());
    let expected_duration_ms = crate::long_recording::duration_ms(original_pcm.len() as u64);

    let (endpoint, server) = spawn_soniox_mock_server(vec![
        ("", Duration::from_millis(10)),
        ("保留开头和结尾的完整重转结果", Duration::from_millis(40)),
    ])
    .await;

    let store = Arc::new(InMemoryCredentialStore::default());
    write_soniox_creds(&store, &endpoint, "stt-rt-v6").await;
    store
        .set_active_provider(ProviderSlot::Asr, SONIOX_PROVIDER_ID.to_string())
        .await
        .unwrap();

    let prefs_path = std::env::temp_dir().join(format!(
        "openless-soniox-v6-prefs-{}.json",
        uuid::Uuid::new_v4()
    ));
    let prefs_store = Arc::new(PreferencesStore::open(prefs_path.clone(), &crate::PlatformProfile::portable()).unwrap());
    prefs_store
        .update(|prefs| {
            prefs.active_asr_provider = SONIOX_PROVIDER_ID.to_string();
            prefs.working_languages = vec!["简体中文".to_string()];
        })
        .unwrap();
    let dict_path = std::env::temp_dir().join(format!(
        "openless-soniox-v6-dict-{}.json",
        uuid::Uuid::new_v4()
    ));
    let dict_store = Arc::new(DictionaryStore::at_path(dict_path.clone()));
    dict_store.add("OpenLess".into(), None).unwrap();

    let service = AuxiliaryService::new(
        Arc::new(crate::BackendConfig::default()),
        prefs_store,
        Arc::new(StylePackStore::in_memory()),
        dict_store,
        store.clone(),
        Arc::new(FixtureTextPolisher::successful("unused")),
        Arc::new(SharedCloudTranscriptionEngine::new(store)),
        Arc::new(TokioTaskSpawner),
    );

    let archive = InMemoryArchive::new(original_pcm.clone());
    let output = service.retranscribe_archive(archive_request(archive.clone())).await.unwrap();
    let _ = crate::fs_ops::remove_file(dict_path);
    let _ = crate::fs_ops::remove_file(prefs_path);

    assert_eq!(output.text, "保留开头和结尾的完整重转结果");
    assert_eq!(output.duration_ms, expected_duration_ms);
    assert_eq!(output.asr.provider, SONIOX_PROVIDER_ID);
    assert_eq!(output.asr.model.as_deref(), Some("stt-rt-v6"));
    assert_eq!(
        archive.pcm, original_pcm,
        "history archive PCM must never be mutated"
    );

    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].pcm, original_pcm);
    assert_eq!(requests[1].pcm, expected_candidate.pcm);
    assert!(requests[1].saw_end_frame);
    assert_eq!(requests[1].config["model"], "stt-rt-v6");
    assert_eq!(
        requests[1].config["language_hints"],
        serde_json::json!(["zh"])
    );
    assert_eq!(
        requests[1].config["context"]["terms"],
        serde_json::json!(["OpenLess"])
    );
}

#[derive(Clone)]
struct ScriptedCall {
    provider: String,
    model: Option<String>,
    pcm: Vec<u8>,
}

struct ScriptedReply {
    result: Result<String, BackendError>,
    enter_notify: Option<Arc<Notify>>,
    release_notify: Option<Arc<Notify>>,
}

impl ScriptedReply {
    fn ok(text: &str) -> Self {
        Self {
            result: Ok(text.to_string()),
            enter_notify: None,
            release_notify: None,
        }
    }

    fn err(code: BackendErrorCode, retryable: bool, message: &str) -> Self {
        let mut error = BackendError::new(code, message);
        error.retryable = retryable;
        Self {
            result: Err(error),
            enter_notify: None,
            release_notify: None,
        }
    }
}

struct ScriptedTranscriptionEngine {
    replies: Arc<Mutex<VecDeque<ScriptedReply>>>,
    calls: Arc<Mutex<Vec<ScriptedCall>>>,
    cancel_count: Arc<AtomicUsize>,
    local_text: Option<String>,
}

impl ScriptedTranscriptionEngine {
    fn new(replies: Vec<ScriptedReply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Arc::new(Mutex::new(VecDeque::from(replies))),
            calls: Arc::new(Mutex::new(Vec::new())),
            cancel_count: Arc::new(AtomicUsize::new(0)),
            local_text: None,
        })
    }

    fn with_local_fallback(mut self, text: &str) -> Arc<Self> {
        self.local_text = Some(text.to_string());
        Arc::new(self)
    }

    fn cloud_calls(&self) -> Vec<ScriptedCall> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.provider != "local-fallback")
            .cloned()
            .collect()
    }
}

struct ScriptedPrepared {
    provider: String,
    model: Option<String>,
    replies: Arc<Mutex<VecDeque<ScriptedReply>>>,
    calls: Arc<Mutex<Vec<ScriptedCall>>>,
    cancel_count: Arc<AtomicUsize>,
    local_text: Option<String>,
}

struct ScriptedSession {
    provider: String,
    model: Option<String>,
    pcm: Arc<Mutex<Vec<u8>>>,
    reply: Arc<Mutex<Option<ScriptedReply>>>,
    calls: Arc<Mutex<Vec<ScriptedCall>>>,
    cancel_count: Arc<AtomicUsize>,
    cancelled: Arc<AtomicBool>,
}

impl AudioConsumer for ScriptedSession {
    fn consume_pcm_chunk(&self, pcm: &[u8]) {
        self.pcm.lock().unwrap().extend_from_slice(pcm);
    }
}

impl TranscriptionSession for ScriptedSession {
    fn finish(&self) -> BoxFuture<'static, Result<TranscriptOutput, BackendError>> {
        let provider = self.provider.clone();
        let model = self.model.clone();
        let pcm = self.pcm.clone();
        let reply = self.reply.clone();
        let calls = self.calls.clone();
        let cancelled = self.cancelled.clone();
        Box::pin(async move {
            let captured = pcm.lock().unwrap().clone();
            calls.lock().unwrap().push(ScriptedCall {
                provider,
                model,
                pcm: captured.clone(),
            });
            let duration_ms = crate::long_recording::duration_ms(captured.len() as u64);
            let reply = reply
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| ScriptedReply::ok(""));
            if let Some(enter) = reply.enter_notify {
                enter.notify_one();
            }
            if let Some(release) = reply.release_notify {
                release.notified().await;
            }
            if cancelled.load(Ordering::Acquire) {
                return Err(BackendError::new(
                    BackendErrorCode::Cancelled,
                    "scripted session cancelled",
                ));
            }
            reply
                .result
                .map(|text| TranscriptOutput { text, duration_ms })
        })
    }

    fn cancel(&self) -> BoxFuture<'static, Result<(), BackendError>> {
        self.cancelled.store(true, Ordering::Release);
        self.cancel_count.fetch_add(1, Ordering::AcqRel);
        if let Some(release) = self
            .reply
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|r| r.release_notify.clone())
        {
            release.notify_waiters();
        }
        Box::pin(async { Ok(()) })
    }

    fn asr_call_label(&self) -> Option<AsrCallLabel> {
        Some(AsrCallLabel::new(self.provider.clone(), self.model.clone()))
    }
}

impl PreparedTranscription for ScriptedPrepared {
    fn start(
        &self,
        _partials: Arc<dyn TextStreamSink>,
    ) -> BoxFuture<'static, Result<Arc<dyn TranscriptionSession>, BackendError>> {
        let provider = self.provider.clone();
        let model = self.model.clone();
        let reply = if provider == "local-fallback" {
            ScriptedReply::ok(self.local_text.as_deref().unwrap_or(""))
        } else {
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| ScriptedReply::ok(""))
        };
        let calls = Arc::clone(&self.calls);
        let cancel_count = Arc::clone(&self.cancel_count);
        Box::pin(async move {
            Ok(Arc::new(ScriptedSession {
                provider,
                model,
                pcm: Arc::new(Mutex::new(Vec::new())),
                reply: Arc::new(Mutex::new(Some(reply))),
                calls,
                cancel_count,
                cancelled: Arc::new(AtomicBool::new(false)),
            }) as Arc<dyn TranscriptionSession>)
        })
    }
}

impl TranscriptionEngine for ScriptedTranscriptionEngine {
    fn prepare(
        self: Arc<Self>,
        _session_id: SessionId,
        context: Arc<DictationContext>,
    ) -> BoxFuture<'static, Result<Arc<dyn PreparedTranscription>, BackendError>> {
        let prepared = ScriptedPrepared {
            provider: context.asr.provider_type.clone(),
            model: context.asr.model.clone(),
            replies: Arc::clone(&self.replies),
            calls: Arc::clone(&self.calls),
            cancel_count: Arc::clone(&self.cancel_count),
            local_text: self.local_text.clone(),
        };
        Box::pin(async move { Ok(Arc::new(prepared) as Arc<dyn PreparedTranscription>) })
    }

    fn start(
        &self,
        _session_id: SessionId,
        context: Arc<DictationContext>,
        partials: Arc<dyn TextStreamSink>,
    ) -> BoxFuture<'static, Result<Arc<dyn TranscriptionSession>, BackendError>> {
        let prepared = ScriptedPrepared {
            provider: context.asr.provider_type.clone(),
            model: context.asr.model.clone(),
            replies: Arc::clone(&self.replies),
            calls: Arc::clone(&self.calls),
            cancel_count: Arc::clone(&self.cancel_count),
            local_text: self.local_text.clone(),
        };
        prepared.start(partials)
    }
}

#[tokio::test]
async fn guard_paths_respect_request_budgets_without_spurious_retries() {
    let recoverable_pcm = low_dynamic_pcm();
    let silence_pcm = vec![0_u8; RATE * 2];

    // 1. Normal non-empty recognition -> 1 request.
    {
        let transcriber = ScriptedTranscriptionEngine::new(vec![ScriptedReply::ok("正常识别")]);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: recoverable_pcm.clone(),
                archive: Some(InMemoryArchive::new(recoverable_pcm.clone())),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, soniox_context("stt-rt-v6", false), progress.clone())
            .await
            .unwrap();
        let out = engine.finish(id, progress).await.unwrap();
        assert_eq!(out.polished_text, "正常识别");
        assert_eq!(transcriber.cloud_calls().len(), 1);
    }

    // 2. Other model (stt-rt-v5) -> 1 request.
    {
        let transcriber = ScriptedTranscriptionEngine::new(vec![
            ScriptedReply::ok(""),
            ScriptedReply::ok("should-not-run"),
        ]);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: recoverable_pcm.clone(),
                archive: Some(InMemoryArchive::new(recoverable_pcm.clone())),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, soniox_context("stt-rt-v5", false), progress.clone())
            .await
            .unwrap();
        let out = engine.finish(id, progress).await.unwrap();
        assert_eq!(out.polished_text, "");
        assert_eq!(transcriber.cloud_calls().len(), 1);
    }

    // 3. Non-retryable protocol error -> 1 request, propagates error.
    {
        let transcriber = ScriptedTranscriptionEngine::new(vec![ScriptedReply::err(
            BackendErrorCode::PermissionDenied,
            false,
            "invalid api key",
        )]);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: recoverable_pcm.clone(),
                archive: Some(InMemoryArchive::new(recoverable_pcm.clone())),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, soniox_context("stt-rt-v6", false), progress.clone())
            .await
            .unwrap();
        let err = engine.finish(id, progress).await.unwrap_err();
        assert_eq!(err.error.code, BackendErrorCode::PermissionDenied);
        assert_eq!(transcriber.cloud_calls().len(), 1);
    }

    // 4. Local standby fallback produces usable text -> 1 cloud request, no acoustic retry.
    {
        let transcriber = ScriptedTranscriptionEngine {
            replies: Arc::new(Mutex::new(VecDeque::from(vec![
                ScriptedReply::ok(""),
                ScriptedReply::ok("must-not-run"),
            ]))),
            calls: Arc::new(Mutex::new(Vec::new())),
            cancel_count: Arc::new(AtomicUsize::new(0)),
            local_text: None,
        }
        .with_local_fallback("本地备用文本");
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: recoverable_pcm.clone(),
                archive: Some(InMemoryArchive::new(recoverable_pcm.clone())),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let mut ctx = (*soniox_context("stt-rt-v6", false)).clone();
        ctx.asr_fallback = Some(ProviderInvocation::new("local-fallback", "local-fallback"));
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, Arc::new(ctx), progress.clone())
            .await
            .unwrap();
        let out = engine.finish(id, progress).await.unwrap();
        assert_eq!(out.polished_text, "本地备用文本");
        assert_eq!(transcriber.cloud_calls().len(), 1);
    }

    // 5. Missing archive -> 1 request.
    {
        let transcriber = ScriptedTranscriptionEngine::new(vec![
            ScriptedReply::ok(""),
            ScriptedReply::ok("must-not-run"),
        ]);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: recoverable_pcm.clone(),
                archive: None,
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, soniox_context("stt-rt-v6", false), progress.clone())
            .await
            .unwrap();
        let out = engine.finish(id, progress).await.unwrap();
        assert_eq!(out.polished_text, "");
        assert_eq!(transcriber.cloud_calls().len(), 1);
    }

    // 6. Raw-only debug archive (archive_processed = false) -> 1 request.
    {
        let transcriber = ScriptedTranscriptionEngine::new(vec![
            ScriptedReply::ok(""),
            ScriptedReply::ok("must-not-run"),
        ]);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: recoverable_pcm.clone(),
                archive: Some(InMemoryArchive::new(recoverable_pcm.clone())),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let mut ctx = (*soniox_context("stt-rt-v6", false)).clone();
        ctx.recording.archive_processed = false;
        ctx.recording.archive_raw = true;
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, Arc::new(ctx), progress.clone())
            .await
            .unwrap();
        let out = engine.finish(id, progress).await.unwrap();
        assert_eq!(out.polished_text, "");
        assert_eq!(transcriber.cloud_calls().len(), 1);
    }

    // 7a. All-zero silence is rejected before calling ASR -> 0 requests.
    {
        let transcriber = ScriptedTranscriptionEngine::new(vec![ScriptedReply::ok("must-not-run")]);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: silence_pcm.clone(),
                archive: Some(InMemoryArchive::new(silence_pcm)),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, soniox_context("stt-rt-v6", false), progress.clone())
            .await
            .unwrap();
        let err = engine.finish(id, progress).await.unwrap_err();
        assert_eq!(err.error.code, BackendErrorCode::InvalidArgument);
        assert_eq!(transcriber.cloud_calls().len(), 0);
    }

    // 7b. Steady room noise (unmatched by acoustic heuristic) -> 1 request, no retry.
    {
        let steady_noise = encode_s16le(&tone(600, 100.0));
        let transcriber = ScriptedTranscriptionEngine::new(vec![
            ScriptedReply::ok(""),
            ScriptedReply::ok("must-not-run"),
        ]);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: steady_noise.clone(),
                archive: Some(InMemoryArchive::new(steady_noise)),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, soniox_context("stt-rt-v6", false), progress.clone())
            .await
            .unwrap();
        let out = engine.finish(id, progress).await.unwrap();
        assert_eq!(out.polished_text, "");
        assert_eq!(transcriber.cloud_calls().len(), 1);
    }

    // 8. Both attempts return empty -> strictly 2 requests max.
    {
        let transcriber = ScriptedTranscriptionEngine::new(vec![
            ScriptedReply::ok(""),
            ScriptedReply::ok(""),
            ScriptedReply::ok("must-not-run"),
        ]);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: recoverable_pcm.clone(),
                archive: Some(InMemoryArchive::new(recoverable_pcm)),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, soniox_context("stt-rt-v6", false), progress.clone())
            .await
            .unwrap();
        let out = engine.finish(id, progress).await.unwrap();
        assert_eq!(out.polished_text, "");
        assert_eq!(transcriber.cloud_calls().len(), 2);
    }
}

#[tokio::test]
async fn cancellation_during_recovery_aborts_cleanly_and_blocks_late_result() {
    let recoverable_pcm = low_dynamic_pcm();
    let enter_retry = Arc::new(Notify::new());
    let release_retry = Arc::new(Notify::new());

    let transcriber = ScriptedTranscriptionEngine::new(vec![
        ScriptedReply::ok(""),
        ScriptedReply {
            result: Ok("迟到的恢复文本".to_string()),
            enter_notify: Some(Arc::clone(&enter_retry)),
            release_notify: Some(Arc::clone(&release_retry)),
        },
    ]);
    let engine = Arc::new(PipelineDictationEngine::new(
        Arc::new(StaticRecorder {
            pcm: recoverable_pcm.clone(),
            archive: Some(InMemoryArchive::new(recoverable_pcm)),
        }),
        transcriber.clone(),
        Arc::new(FixtureTextPolisher::successful("unused")),
    ));

    let id = SessionId::new();
    let progress = Arc::new(CaptureProgress);
    engine
        .start(id, soniox_context("stt-rt-v6", false), progress.clone())
        .await
        .unwrap();

    let engine_for_finish = Arc::clone(&engine);
    let finish_task = tokio::spawn(async move { engine_for_finish.finish(id, progress).await });
    enter_retry.notified().await;

    engine.cancel(id).await.unwrap();
    release_retry.notify_waiters();

    let failure = finish_task.await.unwrap().unwrap_err();
    assert_eq!(failure.error.code, BackendErrorCode::Cancelled);
    assert_eq!(transcriber.cloud_calls().len(), 2);
    assert!(transcriber.cancel_count.load(Ordering::Acquire) >= 1);
}

#[tokio::test]
async fn long_recording_whole_empty_and_interleaved_segments_never_cascade() {
    // Build a >5 min archive (5 min + 3 s -> 6 segments of 60s, 60s, 60s, 60s, 60s, 3s).
    let seg_bytes = crate::long_recording::RECOVERY_CHUNK_BYTES;
    let tail_pcm = low_dynamic_pcm();
    let tail_candidate = soniox_recovery::prepare_candidate(&tail_pcm);
    assert!(tail_candidate.is_changed());

    let total_len = seg_bytes * 5 + tail_pcm.len();
    let mut full_pcm = vec![0_u8; total_len];
    full_pcm[seg_bytes * 5..].copy_from_slice(&tail_pcm);
    let expected_duration_ms = crate::long_recording::duration_ms(total_len as u64);

    // Case A: Whole live recording returns empty -> single pass (1 live + 6 segments = 7 calls),
    // applying candidate directly to the recoverable tail segment without a 2nd full pass.
    {
        let mut replies = vec![ScriptedReply::ok("")]; // initial live empty
        for i in 0..5 {
            replies.push(ScriptedReply::ok(if i == 0 { "第一段" } else { "" }));
        }
        replies.push(ScriptedReply::ok("尾段恢复"));
        let transcriber = ScriptedTranscriptionEngine::new(replies);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: full_pcm.clone(),
                archive: Some(InMemoryArchive::new(full_pcm.clone())),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, soniox_context("stt-rt-v6", false), progress.clone())
            .await
            .unwrap();
        let result = engine.finish(id, progress).await.unwrap();
        assert_eq!(result.polished_text, "第一段\n尾段恢复");
        assert_eq!(result.duration_ms, expected_duration_ms);
        let calls = transcriber.cloud_calls();
        assert_eq!(calls.len(), 7, "1 live + 6 single-pass replay segments");
        assert_eq!(
            calls[6].pcm, tail_candidate.pcm,
            "recoverable segment must receive candidate PCM directly on the single pass"
        );
    }

    // Case B: Transport error triggers segmented replay; succeeded segments stay untouched,
    // and only the empty recoverable tail segment gets 1 acoustic candidate retry.
    {
        let mut replies = vec![ScriptedReply::err(
            BackendErrorCode::Provider,
            true,
            "stream disconnected",
        )];
        replies.push(ScriptedReply::ok("段一"));
        replies.push(ScriptedReply::ok("段二"));
        replies.push(ScriptedReply::ok("段三"));
        replies.push(ScriptedReply::ok("段四"));
        replies.push(ScriptedReply::ok("段五"));
        replies.push(ScriptedReply::ok("")); // tail raw empty
        replies.push(ScriptedReply::ok("尾段声学恢复")); // tail candidate retry
        let transcriber = ScriptedTranscriptionEngine::new(replies);
        let engine = PipelineDictationEngine::new(
            Arc::new(StaticRecorder {
                pcm: full_pcm.clone(),
                archive: Some(InMemoryArchive::new(full_pcm)),
            }),
            transcriber.clone(),
            Arc::new(FixtureTextPolisher::successful("unused")),
        );
        let id = SessionId::new();
        let progress = Arc::new(CaptureProgress);
        engine
            .start(id, soniox_context("stt-rt-v6", false), progress.clone())
            .await
            .unwrap();
        let result = engine.finish(id, progress).await.unwrap();
        assert_eq!(
            result.polished_text,
            "段一\n段二\n段三\n段四\n段五\n尾段声学恢复"
        );
        assert_eq!(result.duration_ms, expected_duration_ms);
        let calls = transcriber.cloud_calls();
        // 1 failed live + 5 succeeded segments + 1 raw tail + 1 acoustic candidate tail = 8
        assert_eq!(calls.len(), 8);
        assert_eq!(calls[6].pcm, tail_pcm);
        assert_eq!(calls[7].pcm, tail_candidate.pcm);
    }
}

#[tokio::test]
async fn history_retranscribe_keeps_channel_snapshot_on_mid_flight_switch_and_fails_safely() {
    let original_pcm = first_burst_pcm();
    let expected_candidate = soniox_recovery::prepare_candidate(&original_pcm);

    let enter_first = Arc::new(Notify::new());
    let release_first = Arc::new(Notify::new());

    let transcriber = ScriptedTranscriptionEngine::new(vec![
        ScriptedReply {
            result: Ok(String::new()),
            enter_notify: Some(Arc::clone(&enter_first)),
            release_notify: Some(Arc::clone(&release_first)),
        },
        ScriptedReply::ok("沿用原配置恢复成功"),
    ]);

    let store = Arc::new(InMemoryCredentialStore::default());
    write_soniox_creds(
        &store,
        "ws://127.0.0.1:1",
        "stt-rt-v6",
    )
    .await;
    store
        .set_active_provider(ProviderSlot::Asr, SONIOX_PROVIDER_ID.to_string())
        .await
        .unwrap();

    let prefs_path = std::env::temp_dir().join(format!(
        "openless-soniox-v6-switch-prefs-{}.json",
        uuid::Uuid::new_v4()
    ));
    let prefs_store = Arc::new(PreferencesStore::open(prefs_path.clone(), &crate::PlatformProfile::portable()).unwrap());
    prefs_store
        .update(|prefs| {
            prefs.active_asr_provider = SONIOX_PROVIDER_ID.to_string();
            prefs.working_languages = vec!["简体中文".to_string()];
        })
        .unwrap();
    let dict_path = std::env::temp_dir().join(format!(
        "openless-soniox-v6-switch-{}.json",
        uuid::Uuid::new_v4()
    ));
    let service = AuxiliaryService::new(
        Arc::new(crate::BackendConfig::default()),
        prefs_store.clone(),
        Arc::new(StylePackStore::in_memory()),
        Arc::new(DictionaryStore::at_path(dict_path.clone())),
        store,
        Arc::new(FixtureTextPolisher::successful("unused")),
        transcriber.clone(),
        Arc::new(TokioTaskSpawner),
    );

    let archive = InMemoryArchive::new(original_pcm.clone());
    let task = tokio::spawn({
        let archive = archive.clone();
        async move { service.retranscribe_archive(archive_request(archive)).await }
    });
    enter_first.notified().await;

    // Switch active provider while retranscription is in flight.
    prefs_store
        .update(|prefs| {
            prefs.active_asr_provider = "volcengine".to_string();
        })
        .unwrap();
    release_first.notify_waiters();

    let result = task.await.unwrap().unwrap();
    let _ = crate::fs_ops::remove_file(dict_path);
    let _ = crate::fs_ops::remove_file(prefs_path);

    assert_eq!(result.text, "沿用原配置恢复成功");
    let calls = transcriber.cloud_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].provider, SONIOX_PROVIDER_ID);
    assert_eq!(calls[0].model.as_deref(), Some("stt-rt-v6"));
    assert_eq!(calls[1].provider, SONIOX_PROVIDER_ID);
    assert_eq!(calls[1].model.as_deref(), Some("stt-rt-v6"));
    assert_eq!(calls[1].pcm, expected_candidate.pcm);
}
