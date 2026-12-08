//! Text completions through the Claude Code CLI in non-interactive mode.
//!
//! The CLI is started once per completion with `claude -p --output-format json`.
//! It signs in with whatever the user configured for Claude Code, including a
//! Claude subscription, so the application never handles the credential.

use std::{ffi::OsString, process::Stdio, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use tokio::{io::AsyncWriteExt, process::Command, sync::Semaphore};

use crate::provider::{Busy, Completion, Effort, env_integer, env_string};

const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Clone)]
pub(crate) struct ClaudeCode {
    bin: OsString,
    pub(crate) model: String,
    effort: Option<String>,
    timeout: Duration,
    pub(crate) concurrency: usize,
    permits: Arc<Semaphore>,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    is_error: bool,
    subtype: Option<String>,
    result: Option<String>,
    stop_reason: Option<String>,
    api_error_status: Option<u16>,
    #[serde(default)]
    usage: Usage,
}

#[derive(Default, Deserialize)]
struct Usage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

impl ClaudeCode {
    pub(crate) fn from_env(
        prefix: &str,
        default_model: &str,
        default_timeout: usize,
        default_concurrency: usize,
    ) -> Result<Self> {
        let bin = std::env::var_os("OPENCREATOR_CLAUDE_BIN")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| OsString::from("claude"));
        let model =
            env_string(&format!("{prefix}_MODEL"))?.unwrap_or_else(|| default_model.to_owned());
        ensure!(
            model.len() <= 100
                && !model.starts_with('-')
                && model
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._[]".contains(&byte)),
            "{prefix}_MODEL is not a Claude model name"
        );
        let effort = env_string(&format!("{prefix}_EFFORT"))?;
        ensure!(
            effort
                .as_deref()
                .is_none_or(|level| EFFORTS.contains(&level)),
            "{prefix}_EFFORT must be one of {}",
            EFFORTS.join(", ")
        );
        let timeout = Duration::from_secs(env_integer(
            &format!("{prefix}_TIMEOUT_SECS"),
            default_timeout,
            3600,
        )? as u64);
        let concurrency = env_integer(&format!("{prefix}_CONCURRENCY"), default_concurrency, 32)?;
        Ok(Self {
            bin,
            model,
            effort,
            timeout,
            concurrency,
            permits: Arc::new(Semaphore::new(concurrency)),
        })
    }

    /// Runs one completion without tools, user settings or saved sessions.
    pub(crate) async fn complete(
        &self,
        system: &str,
        prompt: &str,
        effort: Effort,
    ) -> Result<Completion> {
        let _permit = self.permits.acquire().await?;
        let mut command = Command::new(&self.bin);
        command
            .args(["-p", "--output-format", "json", "--model", &self.model])
            .args(["--system-prompt", system, "--tools", ""])
            .args(["--strict-mcp-config", "--setting-sources", ""])
            .args(["--disable-slash-commands", "--no-session-persistence"])
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let effort = match effort {
            Effort::Low => Some("low"),
            Effort::Default => self.effort.as_deref(),
        };
        if let Some(effort) = effort {
            command.args(["--effort", effort]);
        }
        let mut child = command.spawn().context(
            "cannot start Claude Code; install the claude CLI or set OPENCREATOR_CLAUDE_BIN",
        )?;
        let mut stdin = child.stdin.take().context("Claude Code has no input")?;
        let input = prompt.as_bytes().to_vec();
        let writer = tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        });
        let output = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| anyhow::anyhow!("Claude Code timed out"))?
            .context("Claude Code did not finish")?;
        let _ = writer.await;
        ensure!(
            output.stdout.len() <= OUTPUT_LIMIT,
            "Claude Code returned too much output"
        );
        let reply: Reply = serde_json::from_slice(&output.stdout).map_err(|_| {
            anyhow::anyhow!(
                "Claude Code exited with {} without a result; check that the CLI is signed in",
                output.status
            )
        })?;
        if reply.is_error {
            let detail = reply.result.as_deref().unwrap_or_default();
            let detail: String = detail.chars().take(300).collect();
            match reply.api_error_status {
                Some(status) if status == 429 || status >= 500 => {
                    return Err(anyhow::Error::new(Busy(None))
                        .context(format!("Claude Code returned HTTP {status}: {detail}")));
                }
                Some(status) => bail!("Claude Code returned HTTP {status}: {detail}"),
                None => bail!(
                    "Claude Code failed ({}): {detail}",
                    reply.subtype.as_deref().unwrap_or("error")
                ),
            }
        }
        ensure!(
            reply.stop_reason.as_deref() != Some("max_tokens"),
            "Claude Code response exceeded the output limit"
        );
        Ok(Completion {
            text: reply.result.context("Claude Code returned no text")?,
            input_tokens: reply.usage.input_tokens
                + reply.usage.cache_creation_input_tokens
                + reply.usage.cache_read_input_tokens,
            output_tokens: reply.usage.output_tokens,
        })
    }
}
