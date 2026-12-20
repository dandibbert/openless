//! Opt-in batch bridge. Never derive the executable or its arguments from a channel.
use anyhow::{Result, ensure};

pub const MODEL: &str = "doubao-ime";
const ENDPOINT: &str = "https://doubao-ime.invalid/v1";

pub(super) fn selected(base: &str, model: &str) -> Result<bool> {
    let local = base.trim().trim_end_matches('/') == ENDPOINT;
    let requested = model.trim() == MODEL;
    ensure!(local == requested, "Doubao IME requires {ENDPOINT} and model {MODEL}");
    Ok(local)
}

#[cfg(target_os = "macos")]
pub(super) async fn transcribe(pcm: &[u8]) -> Result<String> {
    let home = std::env::home_dir().ok_or_else(|| anyhow::anyhow!("Missing home directory"))?;
    let helper = home.join("Library/Application Support/OpenLess/bin/free-asr");
    run(&helper, pcm).await
}

#[cfg(not(target_os = "macos"))]
pub(super) async fn transcribe(_: &[u8]) -> Result<String> {
    anyhow::bail!("OpenLess Doubao IME requires macOS")
}

#[cfg(target_os = "macos")]
async fn run(helper: &std::path::Path, pcm: &[u8]) -> Result<String> {
    let mut command = tokio::process::Command::new(helper);
    command.args(["--provider", "doubao", "--file", "/dev/stdin"]);
    exchange(command, pcm).await
}

#[cfg(any(target_os = "macos", all(test, unix)))]
async fn exchange(mut command: tokio::process::Command, pcm: &[u8]) -> Result<String> {
    use anyhow::Context;
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let mut child = command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Cannot start Doubao IME helper in ~/Library/Application Support/OpenLess/bin")?;
    let mut input = child.stdin.take().context("Missing helper input")?;
    let output = tokio::time::timeout(std::time::Duration::from_secs(90), async move {
        let write = async move {
            input.write_all(pcm).await?;
            drop(input);
            Ok::<_, std::io::Error>(())
        };
        let ((), output) = tokio::try_join!(write, child.wait_with_output())?;
        Ok::<_, std::io::Error>(output)
    })
    .await
    .context("Doubao IME timed out")??;
    ensure!(
        output.status.success(),
        "Doubao IME failed: {}",
        output.status
    );
    let text = String::from_utf8(output.stdout).context("Invalid Doubao IME transcript")?;
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_pair_only() {
        assert!(selected(ENDPOINT, MODEL).unwrap());
        assert!(selected("https://example.org", MODEL).is_err());
        assert!(selected(ENDPOINT, "other").is_err());
        assert!(!selected("https://example.org", "whisper-1").unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn subprocess_failure_is_not_a_transcript() {
        let command = tokio::process::Command::new("/usr/bin/false");
        assert!(exchange(command, &[0; 320]).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reads_final_utf8_after_pcm_eof() {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", r#"test "$(wc -c | tr -d ' ')" = 320000 && echo '你好 OpenLess'"#]);
        let text = exchange(command, &vec![0; 320_000]).await.unwrap();
        assert_eq!(text, "你好 OpenLess");
    }
}
