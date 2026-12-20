//! The desktop host registers the Mac network client at startup.
use crate::config::TaskSpawner;
use crate::ports::{TextStreamChunk, TextStreamSink};
use anyhow::{anyhow, Result};
use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use tokio::sync::{mpsc, oneshot};

pub const ID: &str = "doubao-ime";
pub type Partial = Box<dyn Fn(String) + Send + Sync>;
pub type Recognizer = fn(mpsc::UnboundedReceiver<Vec<u8>>, Partial) -> BoxFuture<'static, Result<String>>;
static RECOGNIZER: OnceLock<Recognizer> = OnceLock::new();

pub fn install(recognizer: Recognizer) {
    assert!(RECOGNIZER.set(recognizer).is_ok());
}

pub(crate) struct Session {
    audio: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    result: Mutex<Option<oneshot::Receiver<Result<String>>>>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
}

impl Session {
    pub fn start(tasks: &dyn TaskSpawner, sink: Arc<dyn TextStreamSink>) -> Result<Self> {
        let recognize = RECOGNIZER.get().ok_or_else(|| anyhow!("Doubao IME requires macOS"))?;
        Ok(Self::spawn(tasks, *recognize, Box::new(move |text| {
            let _ = sink.publish(TextStreamChunk { text, offset: 0 });
        })))
    }

    fn spawn(tasks: &dyn TaskSpawner, recognize: Recognizer, partial: Partial) -> Self {
        let (audio, rx) = mpsc::unbounded_channel();
        let (tx, result) = oneshot::channel();
        let (stop, cancelled) = oneshot::channel();
        tasks.spawn(Box::pin(async move {
            tokio::select! {
                biased;
                _ = cancelled => {}
                value = recognize(rx, partial) => { let _ = tx.send(value); }
            }
        }));
        Self {
            audio: Mutex::new(Some(audio)),
            result: Mutex::new(Some(result)),
            stop: Mutex::new(Some(stop)),
        }
    }

    pub fn consume_pcm_chunk(&self, pcm: &[u8]) {
        if let Some(tx) = self.audio.lock().as_ref() {
            if !pcm.is_empty() && !tx.is_closed() {
                let _ = tx.send(pcm.to_vec());
            }
        }
    }

    pub fn cancel(&self) {
        self.stop.lock().take();
        self.audio.lock().take();
    }

    pub async fn finish(&self) -> Result<String> {
        self.audio.lock().take();
        let rx = self.result.lock().take().ok_or_else(|| anyhow!("Already finished"))?;
        rx.await.map_err(|_| anyhow!("Doubao IME cancelled"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TokioTaskSpawner;

    fn mock(mut audio: mpsc::UnboundedReceiver<Vec<u8>>, partial: Partial) -> BoxFuture<'static, Result<String>> {
        Box::pin(async move {
            let mut size = 0;
            while let Some(bytes) = audio.recv().await {
                size += bytes.len();
                partial(size.to_string());
            }
            Ok(format!("收到 {size}"))
        })
    }

    #[tokio::test]
    async fn forwards_live_pcm_and_finishes_once() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let session = Session::spawn(&TokioTaskSpawner, mock, Box::new(move |s| { tx.send(s).unwrap(); }));
        session.consume_pcm_chunk(&[0; 320]);
        assert_eq!(rx.recv().await.as_deref(), Some("320"));
        session.consume_pcm_chunk(&[0; 640]);
        assert_eq!(session.finish().await.unwrap(), "收到 960");
        assert!(session.finish().await.is_err());
    }

    #[tokio::test]
    async fn cancellation_discards_audio() {
        let session = Session::spawn(&TokioTaskSpawner, mock, Box::new(|_| {}));
        session.cancel();
        assert!(session.finish().await.is_err());
    }
}
