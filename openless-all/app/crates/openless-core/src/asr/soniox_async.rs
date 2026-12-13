//! File transcription for archived audio, independent of the live socket.
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::{BackendError, BackendErrorCode};

use super::RawTranscript;

pub(crate) const MODEL: &str = "stt-async-v6";
const JOB_TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_millis(400);

/// Preserve data residency and never bypass a custom WebSocket gateway.
pub(crate) fn api_base(endpoint: &str) -> Option<&'static str> {
    let endpoint = endpoint.trim();
    let url = url::Url::parse(if endpoint.is_empty() {
        super::soniox::DEFAULT_ENDPOINT
    } else {
        endpoint
    })
    .ok()?;
    if url.scheme() != "wss"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/transcribe-websocket"
    {
        return None;
    }
    match url.host_str()? {
        "stt-rt.soniox.com" => Some("https://api.soniox.com/v1"),
        "stt-rt.eu.soniox.com" => Some("https://api.eu.soniox.com/v1"),
        "stt-rt.jp.soniox.com" => Some("https://api.jp.soniox.com/v1"),
        "stt-rt.in.soniox.com" => Some("https://api.in.soniox.com/v1"),
        _ => None,
    }
}

fn config(file_id: uuid::Uuid, terms: &[String], languages: &[String]) -> Value {
    let mut body = json!({ "model": MODEL, "file_id": file_id.to_string() });
    let hints = super::soniox::normalize_language_hints(languages);
    if !hints.is_empty() {
        body["language_hints"] = json!(hints);
    }
    let terms: Vec<&str> = terms.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if !terms.is_empty() {
        body["context"] = json!({ "terms": terms });
    }
    body
}

#[derive(Deserialize)]
struct FileResponse {
    id: uuid::Uuid,
}

#[derive(Deserialize)]
struct JobResponse {
    id: uuid::Uuid,
    status: String,
}

#[derive(Deserialize)]
struct TranscriptResponse {
    id: uuid::Uuid,
    text: String,
}

fn provider_error(message: impl Into<String>, retryable: bool) -> BackendError {
    BackendError::new(BackendErrorCode::Provider, message).retryable(retryable)
}

// Provider error bodies may contain user text or secrets. Do not expose them.
async fn response_json<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
    operation: &str,
) -> Result<T, BackendError> {
    let response = request.send().await.map_err(|_| {
        provider_error(format!("Soniox async {operation}: transport failed"), true)
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(provider_error(
            format!("Soniox async {operation}: HTTP {status}"),
            status.as_u16() == 408 || status.as_u16() == 429 || status.is_server_error(),
        ));
    }
    response.json().await.map_err(|_| {
        provider_error(format!("Soniox async {operation}: invalid response"), false)
    })
}

async fn cleanup(client: &reqwest::Client, base: &str, key: &str, resource: &str) {
    match client.delete(format!("{base}/{resource}")).bearer_auth(key)
        .timeout(Duration::from_secs(3)).send().await {
        Ok(response) if response.status().is_success() || response.status() == reqwest::StatusCode::NOT_FOUND => {}
        _ => log::warn!("[soniox-async] temporary resource cleanup failed"),
    }
}

pub(crate) async fn transcribe(
    base: &str,
    key: &str,
    pcm: &[u8],
    terms: &[String],
    languages: &[String],
) -> Result<RawTranscript, BackendError> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|_| provider_error("Soniox async client initialization failed", false))?;
    transcribe_with_client(&client, base, key, pcm, terms, languages).await
}

async fn transcribe_with_client(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    pcm: &[u8],
    terms: &[String],
    languages: &[String],
) -> Result<RawTranscript, BackendError> {
    let key = key.trim();
    if key.is_empty() {
        return Err(provider_error("Soniox API key is not configured", false));
    }
    if pcm.is_empty() || !pcm.len().is_multiple_of(2) {
        return Err(BackendError::new(BackendErrorCode::InvalidArgument, "Invalid archived PCM"));
    }
    let duration_ms = crate::long_recording::duration_ms(pcm.len() as u64);
    let part = reqwest::multipart::Part::bytes(super::wav::encode_wav_16k_mono_pcm_bytes(pcm))
        .file_name("recording.wav")
        .mime_str("audio/wav")
        .map_err(|_| provider_error("Soniox async invalid upload", false))?;
    let file: FileResponse = response_json(
        client.post(format!("{base}/files")).bearer_auth(key)
            .multipart(reqwest::multipart::Form::new().part("file", part)),
        "upload",
    ).await?;
    let file_resource = format!("files/{}", file.id);
    let job: JobResponse = match response_json(
        client.post(format!("{base}/transcriptions")).bearer_auth(key)
            .json(&config(file.id, terms, languages)),
        "create transcription",
    ).await {
        Ok(job) => job,
        Err(error) => {
            cleanup(client, base, key, &file_resource).await;
            return Err(error);
        }
    };
    let job_resource = format!("transcriptions/{}", job.id);
    let mut status = job.status;
    let mut terminal = false;
    let result = tokio::time::timeout(JOB_TIMEOUT, async {
        loop {
            match status.as_str() {
                "completed" => {
                    terminal = true;
                    let transcript: TranscriptResponse = response_json(
                        client.get(format!("{base}/{job_resource}/transcript")).bearer_auth(key),
                        "fetch transcript",
                    ).await?;
                    if transcript.id != job.id {
                        return Err(provider_error("Soniox async transcript ID mismatch", false));
                    }
                    return Ok(RawTranscript { text: transcript.text, duration_ms });
                }
                "error" | "failed" => {
                    terminal = true;
                    return Err(provider_error("Soniox async transcription failed", false));
                }
                "queued" | "processing" | "downloading" | "transcribing" => {}
                _ => return Err(provider_error("Soniox async unknown transcription status", false)),
            }
            tokio::time::sleep(POLL_INTERVAL).await;
            let next: JobResponse = response_json(
                client.get(format!("{base}/{job_resource}")).bearer_auth(key),
                "poll transcription",
            ).await?;
            if next.id != job.id {
                return Err(provider_error("Soniox async transcription ID mismatch", false));
            }
            status = next.status;
        }
    }).await;
    // Do not delete the upload before processing is terminal. Soniox expires
    // abandoned jobs/files; normal success and terminal failure clean up here.
    if terminal {
        cleanup(client, base, key, &job_resource).await;
        cleanup(client, base, key, &file_resource).await;
    } else {
        log::warn!("[soniox-async] transcription did not reach terminal state; server retention applies");
    }
    result.unwrap_or_else(|_| Err(provider_error("Soniox async transcription timed out", true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_first_party_regions_without_redirecting_custom_gateways() {
        assert_eq!(api_base(""), Some("https://api.soniox.com/v1"));
        assert_eq!(api_base("wss://stt-rt.eu.soniox.com/transcribe-websocket"), Some("https://api.eu.soniox.com/v1"));
        assert_eq!(api_base("wss://stt-rt.jp.soniox.com/transcribe-websocket"), Some("https://api.jp.soniox.com/v1"));
        assert_eq!(api_base("wss://stt-rt.in.soniox.com/transcribe-websocket"), Some("https://api.in.soniox.com/v1"));
        for endpoint in ["ws://localhost:1234/transcribe-websocket", "wss://stt-rt.soniox.com.evil.example/transcribe-websocket", "wss://stt-rt.soniox.com/custom", "wss://stt-rt.soniox.com/transcribe-websocket?token=abc"] {
            assert_eq!(api_base(endpoint), None);
        }
    }

    #[test]
    fn config_reuses_hints_and_terms_but_not_live_socket_fields() {
        let id = uuid::Uuid::nil();
        let body = config(id, &[" OpenLess ".into(), " ".into()], &["zh".into(), "en".into(), "zh".into()]);
        assert_eq!(body, json!({"model": MODEL, "file_id": id.to_string(), "language_hints": ["zh", "en"], "context": {"terms": ["OpenLess"]}}));
        assert_eq!(config(id, &[], &[]), json!({"model": MODEL, "file_id": id.to_string()}));
    }

    // Exercise the real HTTP protocol with a loopback server, not a live API
    // key or a recording. The mock closes each connection after its response.
    async fn mock_server(
        responses: Vec<(String, String, String)>,
    ) -> (String, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut bodies = Vec::new();
            for (request_line, status, response) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 8192];
                let header_end = loop {
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                    if let Some(index) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break index + 4;
                    }
                };
                let header = String::from_utf8(request[..header_end].to_vec()).unwrap();
                assert_eq!(header.lines().next().unwrap(), request_line);
                assert!(header.to_ascii_lowercase().contains("authorization: bearer test-key"));
                let len = header.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                }).unwrap_or(0);
                while request.len() < header_end + len {
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                }
                bodies.push(request[header_end..header_end + len].to_vec());
                let wire = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len());
                stream.write_all(wire.as_bytes()).await.unwrap();
            }
            bodies
        });
        (base, server)
    }

    #[tokio::test]
    async fn file_transcription_upload_poll_fetch_cleanup() {
        let file = uuid::Uuid::new_v4();
        let job = uuid::Uuid::new_v4();
        let steps = vec![
            ("POST /v1/files HTTP/1.1".into(), "201 Created".into(), json!({"id":file}).to_string()),
            ("POST /v1/transcriptions HTTP/1.1".into(), "201 Created".into(), json!({"id":job,"status":"queued"}).to_string()),
            (format!("GET /v1/transcriptions/{job} HTTP/1.1"), "200 OK".into(), json!({"id":job,"status":"processing"}).to_string()),
            (format!("GET /v1/transcriptions/{job} HTTP/1.1"), "200 OK".into(), json!({"id":job,"status":"completed"}).to_string()),
            (format!("GET /v1/transcriptions/{job}/transcript HTTP/1.1"), "200 OK".into(), json!({"id":job,"text":"完整转写"}).to_string()),
            (format!("DELETE /v1/transcriptions/{job} HTTP/1.1"), "204 No Content".into(), "".into()),
            (format!("DELETE /v1/files/{file} HTTP/1.1"), "204 No Content".into(), "".into()),
        ];
        let (base, server) = mock_server(steps).await;
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
        let pcm = [1, 0].repeat(16_000 * 40);
        let started = std::time::Instant::now();
        let output = transcribe_with_client(&client, &base, "test-key", &pcm, &["OpenLess".into()], &["zh".into()]).await.unwrap();
        assert_eq!(output.text, "完整转写");
        assert_eq!(output.duration_ms, 40_000);
        assert!(started.elapsed() < Duration::from_secs(20), "archive must not replay at realtime rate");
        let bodies = server.await.unwrap();
        let wav = super::super::wav::encode_wav_16k_mono_pcm_bytes(&pcm);
        assert!(bodies[0].windows(wav.len()).any(|window| window == wav.as_slice()));
        assert_eq!(serde_json::from_slice::<Value>(&bodies[1]).unwrap(), config(file, &["OpenLess".into()], &["zh".into()]));
    }

    #[tokio::test]
    async fn terminal_error_cleans_up_both_resources_without_fetching_transcript() {
        let file = uuid::Uuid::new_v4();
        let job = uuid::Uuid::new_v4();
        let (base, server) = mock_server(vec![
            ("POST /v1/files HTTP/1.1".into(), "201 Created".into(), json!({"id":file}).to_string()),
            ("POST /v1/transcriptions HTTP/1.1".into(), "201 Created".into(), json!({"id":job,"status":"error","error_message":"private text"}).to_string()),
            (format!("DELETE /v1/transcriptions/{job} HTTP/1.1"), "204 No Content".into(), "".into()),
            (format!("DELETE /v1/files/{file} HTTP/1.1"), "204 No Content".into(), "".into()),
        ]).await;
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
        let error = transcribe_with_client(&client, &base, "test-key", &[1, 0], &[], &[]).await.unwrap_err();
        assert_eq!(error.code, BackendErrorCode::Provider);
        assert!(!error.message.contains("private text"));
        assert_eq!(server.await.unwrap().len(), 4);
    }
}
