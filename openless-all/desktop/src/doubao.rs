//! Built into the Mac executable. No microphone capture or input-source changes here.
use anyhow::{bail, Context, Result};
use koe_asr::{AsrConfig, AsrEvent, AsrProvider, DoubaoImeProvider};
use openless_core::asr::doubao_ime::{self, Partial};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

pub fn install() {
    // Retain the redistribution notice in the packaged executable.
    std::hint::black_box(include_str!("doubao-notices.txt"));
    doubao_ime::install(|audio, partial| Box::pin(recognize(audio, partial)));
}

async fn recognize(mut audio: UnboundedReceiver<Vec<u8>>, partial: Partial) -> Result<String> {
    let mut config = AsrConfig::default();
    let path = crate::persistence::data_dir()?.join("doubao-ime-device.json");
    config.custom_headers.insert("credential_path".into(), path.to_string_lossy().into_owned());
    let mut client = DoubaoImeProvider::new();
    timeout(Duration::from_secs(20), client.connect(&config))
        .await.context("Doubao IME connection timeout")?
        .map_err(|_| anyhow::anyhow!("Doubao IME connection failed"))?;
    let mut ended = false;
    let mut latest = String::new();
    let mut settled = String::new();
    loop {
        tokio::select! {
            next = audio.recv(), if !ended => {
                match next {
                    Some(pcm) => {
                        // History replay may supply an entire recording in one buffer.
                        for block in pcm.chunks(3200) {
                            timeout(Duration::from_secs(15), client.send_audio(block))
                                .await.context("Doubao IME upload timeout")?
                                .map_err(|_| anyhow::anyhow!("Doubao IME upload failed"))?;
                        }
                    }
                    None => {
                        client.finish_input().await.map_err(|_| anyhow::anyhow!("Doubao IME finish failed"))?;
                        ended = true;
                    }
                }
            }
            event = client.next_event() => {
                match event {
                    Ok(AsrEvent::Connected) => continue,
                    Ok(AsrEvent::Interim(text)) => latest = text,
                    Ok(AsrEvent::Final(text)) if ended => {
                        if !text.is_empty() {
                            latest = text;
                        }
                        break;
                    }
                    Ok(AsrEvent::Definite(text) | AsrEvent::Final(text)) => {
                        // The SDK emits cumulative snapshots, including punctuation corrections.
                        settled.clone_from(&text);
                        latest = text;
                    }
                    Ok(AsrEvent::Closed(None)) if ended => break,
                    Ok(AsrEvent::Closed(_)) => bail!("Doubao IME connection closed before completion"),
                    Ok(AsrEvent::Error(_)) | Err(_) => bail!("Doubao IME recognition failed"),
                }
                if !latest.is_empty() {
                    partial(latest.clone());
                }
            }
        }
    }
    let _ = timeout(Duration::from_secs(1), client.close()).await;
    Ok(if latest.is_empty() { settled } else { latest })
}
