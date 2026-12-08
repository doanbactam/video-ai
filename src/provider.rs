use std::{
    env,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::{
    Body, Client, RequestBuilder, Response, Url,
    multipart::{Form, Part},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{fs::File, sync::Semaphore};
use tokio_util::io::ReaderStream;

use crate::{claude::ClaudeCode, local_asr::LocalAsr, media, settings, subtitle::Cue};

const BUSY_RETRIES: u32 = 4;
const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const ASR_UPLOAD_LIMIT: u64 = 24_000_000;
// Ten minutes of 48 kbps MP3, plus headroom for headers and frame padding.
const ASR_SPLIT_THRESHOLD: u64 = 3_605_000;
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GlossaryTerm {
    pub(crate) source: String,
    pub(crate) target: String,
}

impl GlossaryTerm {
    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn target(&self) -> &str {
        &self.target
    }
}

pub fn parse_glossary(input: &str) -> Result<Vec<GlossaryTerm>> {
    ensure!(
        input.len() <= 4096,
        "translation glossary exceeds 4096 bytes"
    );
    let mut terms = Vec::<GlossaryTerm>::new();
    for line in input.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let (source, target) = line
            .split_once('=')
            .context("each glossary line must be source = translation")?;
        let (source, target) = (source.trim(), target.trim());
        ensure!(
            valid_term(source) && valid_term(target),
            "invalid glossary entry"
        );
        ensure!(
            !terms.iter().any(|term| term.source == source),
            "duplicate source term in glossary"
        );
        ensure!(terms.len() < 64, "translation glossary exceeds 64 terms");
        terms.push(GlossaryTerm {
            source: source.to_owned(),
            target: target.to_owned(),
        });
    }
    Ok(terms)
}

pub(crate) fn valid_term(text: &str) -> bool {
    !text.is_empty() && text.chars().count() <= 100 && !text.chars().any(char::is_control)
}

#[derive(Clone)]
pub struct Provider {
    client: Client,
    speech: SpeechBackend,
    translation: TextBackend,
    pub(crate) usage: Arc<Counters>,
}

#[derive(Clone)]
enum TextBackend {
    OpenAi(Endpoint),
    ClaudeCode(ClaudeCode),
}

impl TextBackend {
    fn concurrency(&self) -> usize {
        match self {
            Self::OpenAi(endpoint) => endpoint.concurrency,
            Self::ClaudeCode(claude) => claude.concurrency,
        }
    }
}

/// One model reply with the token counts reported by the service.
pub(crate) struct Completion {
    pub(crate) text: String,
    pub(crate) input_tokens: u64,
    pub(crate) output_tokens: u64,
}

/// How much reasoning a completion may spend, where the service has a setting.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effort {
    Low,
    Default,
}

/// A rate limit or overload: the request is worth sending again.
#[derive(Debug)]
pub(crate) struct Busy(pub(crate) Option<Duration>);

impl std::fmt::Display for Busy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the service is busy")
    }
}

impl std::error::Error for Busy {}

#[derive(Default)]
pub(crate) struct Counters {
    calls: AtomicU64,
    input_tokens: AtomicU64,
    output_tokens: AtomicU64,
    pub(crate) retries: AtomicU64,
    pub(crate) repaired: AtomicU64,
    pub(crate) revised: AtomicU64,
}

/// Model calls and tokens spent on translation by one provider instance.
#[derive(Debug, Clone, Serialize)]
pub struct TranslationUsage {
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Requests sent again after a busy service or an incomplete answer.
    pub retries: u64,
    /// Cues replaced after failing a deterministic check.
    pub repaired: u64,
    /// Cues corrected by the reviewing pass.
    pub revised: u64,
}

#[derive(Clone)]
enum SpeechBackend {
    OpenAi(Endpoint),
    WhisperCli(LocalAsr),
}

#[derive(Clone)]
pub(crate) struct Endpoint {
    url: Url,
    key: Option<String>,
    pub(crate) model: String,
    timeout: Duration,
    pub(crate) concurrency: usize,
    permits: Arc<Semaphore>,
}

impl Provider {
    pub fn from_env() -> Result<Self> {
        let speech = match env_string("ASR_ENGINE")?.as_deref() {
            None | Some("openai") => SpeechBackend::OpenAi(Endpoint::from_env(
                "ASR",
                ["audio", "transcriptions"],
                "whisper-1",
                600,
                2,
            )?),
            Some("whisper-cli") => SpeechBackend::WhisperCli(LocalAsr::from_env()),
            Some(_) => anyhow::bail!("ASR_ENGINE must be openai or whisper-cli"),
        };
        let translation = match env_string("TRANSLATION_ENGINE")?.as_deref() {
            None | Some("openai") => TextBackend::OpenAi(Endpoint::from_env(
                "TRANSLATION",
                ["chat", "completions"],
                "gpt-4o-mini",
                90,
                8,
            )?),
            Some("claude-code") => {
                TextBackend::ClaudeCode(ClaudeCode::from_env("TRANSLATION", "sonnet", 300, 16)?)
            }
            Some(_) => anyhow::bail!("TRANSLATION_ENGINE must be openai or claude-code"),
        };
        Ok(Self {
            client: http_client()?,
            speech,
            translation,
            usage: Arc::default(),
        })
    }

    pub fn translation_usage(&self) -> TranslationUsage {
        TranslationUsage {
            calls: self.usage.calls.load(Ordering::Relaxed),
            input_tokens: self.usage.input_tokens.load(Ordering::Relaxed),
            output_tokens: self.usage.output_tokens.load(Ordering::Relaxed),
            retries: self.usage.retries.load(Ordering::Relaxed),
            repaired: self.usage.repaired.load(Ordering::Relaxed),
            revised: self.usage.revised.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn translation_concurrency(&self) -> usize {
        self.translation.concurrency()
    }

    pub(crate) fn ensure_translation_auth(&self) -> Result<()> {
        match &self.translation {
            TextBackend::OpenAi(endpoint) => endpoint.ensure_auth("TRANSLATION_API_KEY"),
            TextBackend::ClaudeCode(_) => Ok(()),
        }
    }

    pub fn audio_filename(&self) -> &'static str {
        match self.speech {
            SpeechBackend::OpenAi(_) => "audio.mp3",
            SpeechBackend::WhisperCli(_) => "audio.wav",
        }
    }

    pub async fn transcribe(&self, audio: &Path, source: Option<&str>) -> Result<Vec<Cue>> {
        let source = whisper_language(source);
        let source = source.as_deref();
        match &self.speech {
            SpeechBackend::OpenAi(speech) => self.transcribe_remote(speech, audio, source).await,
            SpeechBackend::WhisperCli(speech) => speech.transcribe(audio, source).await,
        }
    }

    async fn transcribe_remote(
        &self,
        speech: &Endpoint,
        audio: &Path,
        source: Option<&str>,
    ) -> Result<Vec<Cue>> {
        speech.ensure_auth("ASR_API_KEY")?;
        if tokio::fs::metadata(audio)
            .await
            .context("cannot inspect extracted audio")?
            .len()
            <= ASR_SPLIT_THRESHOLD
        {
            return self.transcribe_part(speech, audio, source, 0).await;
        }

        let parent = audio.parent().context("audio path has no parent")?;
        let temp_dir = tempfile::Builder::new()
            .prefix(".asr-chunks-")
            .tempdir_in(parent)
            .context("cannot create audio chunk directory")?;
        let parts = media::split_audio(audio, temp_dir.path()).await?;
        ensure!(!parts.is_empty(), "audio splitter returned no parts");

        let mut results: Vec<(usize, Vec<Cue>)> = stream::iter(parts.into_iter().enumerate())
            .map(|(index, (path, offset))| async move {
                let cues = self
                    .transcribe_part(speech, &path, source, offset)
                    .await
                    .with_context(|| format!("transcription of audio part {} failed", index + 1))?;
                Ok::<_, anyhow::Error>((index, cues))
            })
            .buffer_unordered(speech.concurrency)
            .try_collect()
            .await?;
        results.sort_by_key(|(index, _)| *index);
        Ok(results.into_iter().flat_map(|(_, cues)| cues).collect())
    }

    async fn transcribe_part(
        &self,
        speech: &Endpoint,
        path: &Path,
        source: Option<&str>,
        offset_ms: u64,
    ) -> Result<Vec<Cue>> {
        let _permit = speech.permits.acquire().await?;
        let file = File::open(path)
            .await
            .context("cannot open extracted audio")?;
        let len = file
            .metadata()
            .await
            .context("cannot inspect audio part")?
            .len();
        ensure!(
            len > 0 && len <= ASR_UPLOAD_LIMIT,
            "audio part has an invalid upload size"
        );

        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("audio filename is invalid")?
            .to_owned();
        let stream = ReaderStream::with_capacity(file, 64 * 1024);
        let part = Part::stream_with_length(Body::wrap_stream(stream), len)
            .file_name(filename)
            .mime_str("audio/mpeg")?;
        let mut form = Form::new()
            .text("model", speech.model.clone())
            .text("response_format", "verbose_json")
            .part("file", part);
        if let Some(language) = source {
            form = form.text("language", language.to_owned());
        }

        let request = speech.request(&self.client).multipart(form);
        let reply: TranscriptionResponse = send_json(request, "speech provider").await?;
        reply.into_cues(offset_ms)
    }

    /// Runs one completion for translation, waiting out a busy service.
    pub(crate) async fn chat(
        &self,
        instructions: &str,
        prompt: &str,
        effort: Effort,
    ) -> Result<String> {
        let mut attempt = 0;
        let completion = loop {
            let result = match &self.translation {
                TextBackend::OpenAi(endpoint) => {
                    self.chat_openai(endpoint, instructions, prompt).await
                }
                TextBackend::ClaudeCode(claude) => {
                    claude.complete(instructions, prompt, effort).await
                }
            };
            match result {
                Ok(completion) => break completion,
                Err(error) => {
                    let Some(Busy(wait)) = error.downcast_ref::<Busy>() else {
                        return Err(error);
                    };
                    attempt += 1;
                    if attempt > BUSY_RETRIES {
                        return Err(error);
                    }
                    self.usage.retries.fetch_add(1, Ordering::Relaxed);
                    let backoff = Duration::from_secs(1 << attempt);
                    tokio::time::sleep(wait.unwrap_or(backoff).min(Duration::from_secs(60))).await;
                }
            }
        };
        self.usage.calls.fetch_add(1, Ordering::Relaxed);
        self.usage
            .input_tokens
            .fetch_add(completion.input_tokens, Ordering::Relaxed);
        self.usage
            .output_tokens
            .fetch_add(completion.output_tokens, Ordering::Relaxed);
        Ok(completion.text)
    }

    async fn chat_openai(
        &self,
        endpoint: &Endpoint,
        instructions: &str,
        prompt: &str,
    ) -> Result<Completion> {
        let request = endpoint.request(&self.client).json(&ChatRequest {
            model: &endpoint.model,
            messages: [
                Message {
                    role: "system",
                    content: instructions,
                },
                Message {
                    role: "user",
                    content: prompt,
                },
            ],
        });
        let _permit = endpoint.permits.acquire().await?;
        let response = request.send().await.map_err(|error| {
            if error.is_timeout() || error.is_connect() {
                anyhow::Error::new(Busy(None)).context("translation provider could not be reached")
            } else {
                anyhow::anyhow!("translation provider request failed")
            }
        })?;
        let status = response.status();
        if status.as_u16() == 429 || status.is_server_error() {
            let wait = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()?.trim().parse().ok())
                .map(Duration::from_secs);
            return Err(anyhow::Error::new(Busy(wait))
                .context(format!("translation provider returned HTTP {status}")));
        }
        ensure!(
            status.is_success(),
            "translation provider returned HTTP {status}"
        );
        let reply: ChatResponse = response
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("translation provider returned an invalid response"))?;
        let usage = reply.usage.unwrap_or_default();
        let choice = reply
            .choices
            .into_iter()
            .next()
            .context("translation response has no choice")?;
        ensure!(
            choice.finish_reason.as_deref() != Some("length"),
            "translation response exceeded the provider output limit"
        );
        Ok(Completion {
            text: choice
                .message
                .content
                .context("translation response has no text")?,
            input_tokens: usage.prompt_tokens,
            output_tokens: usage.completion_tokens,
        })
    }
}

fn whisper_language(source: Option<&str>) -> Option<String> {
    let language = source?.trim().to_ascii_lowercase();
    let code = match language.as_str() {
        "" | "auto" => return None,
        "zh-cn" | "zh-tw" | "zh_cn" | "zh_tw" => "zh",
        "fil" => "tl",
        "jv" => "jw",
        _ => return Some(language),
    };
    Some(code.to_owned())
}

impl Endpoint {
    pub(crate) fn from_env(
        prefix: &str,
        route: [&str; 2],
        default_model: &str,
        default_timeout: usize,
        default_concurrency: usize,
    ) -> Result<Self> {
        for _ in 0..4 {
            let revision = settings::revision();
            let result = Self::load(
                prefix,
                route,
                default_model,
                default_timeout,
                default_concurrency,
            );
            if settings::revision() == revision {
                return result;
            }
        }
        anyhow::bail!("settings changed while loading the API configuration")
    }

    fn load(
        prefix: &str,
        route: [&str; 2],
        default_model: &str,
        default_timeout: usize,
        default_concurrency: usize,
    ) -> Result<Self> {
        let common_base =
            env_string("OPENAI_BASE_URL")?.unwrap_or_else(|| OPENAI_BASE_URL.to_owned());
        let base_var = format!("{prefix}_BASE_URL");
        let base = env_string(&base_var)?.unwrap_or_else(|| common_base.clone());
        let mut url =
            Url::parse(&base).map_err(|_| anyhow::anyhow!("{base_var} is not a valid URL"))?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "{base_var} must be an HTTP(S) API base URL without credentials, a query, or a fragment"
        );
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("{base_var} cannot be used as an API base URL"))?
            .pop_if_empty()
            .extend(route);

        let key = match env_value(&format!("{prefix}_API_KEY"))? {
            Some(key) => Some(key).filter(|key| !key.is_empty()),
            None if settings::same_base(&base, &common_base) => env_string("OPENAI_API_KEY")?,
            None => None,
        };
        let model =
            env_string(&format!("{prefix}_MODEL"))?.unwrap_or_else(|| default_model.to_owned());
        let timeout = Duration::from_secs(env_integer(
            &format!("{prefix}_TIMEOUT_SECS"),
            default_timeout,
            3600,
        )? as u64);
        let concurrency = env_integer(&format!("{prefix}_CONCURRENCY"), default_concurrency, 16)?;
        Ok(Self {
            url,
            key,
            model,
            timeout,
            concurrency,
            permits: Arc::new(Semaphore::new(concurrency)),
        })
    }

    pub(crate) fn ensure_auth(&self, variable: &str) -> Result<()> {
        ensure!(
            self.url.host_str() != Some("api.openai.com") || self.key.is_some(),
            "set {variable} or OPENAI_API_KEY to use api.openai.com"
        );
        Ok(())
    }

    pub(crate) fn request(&self, client: &Client) -> RequestBuilder {
        let request = client.post(self.url.clone()).timeout(self.timeout);
        match &self.key {
            Some(key) => request.bearer_auth(key),
            None => request,
        }
    }
}

fn env_value(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) => Ok(Some(value.trim().to_owned())),
        Err(env::VarError::NotPresent) => Ok(settings::value(name)),
        Err(env::VarError::NotUnicode(_)) => anyhow::bail!("{name} is not valid UTF-8"),
    }
}

pub(crate) fn env_string(name: &str) -> Result<Option<String>> {
    Ok(env_value(name)?.filter(|value| !value.is_empty()))
}

pub(crate) fn env_integer(name: &str, default: usize, max: usize) -> Result<usize> {
    let Some(value) = env_string(name)? else {
        return Ok(default);
    };
    let value: usize = value
        .parse()
        .ok()
        .filter(|value| (1..=max).contains(value))
        .with_context(|| format!("{name} must be an integer between 1 and {max}"))?;
    Ok(value)
}

pub(crate) fn http_client() -> Result<Client> {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("cannot initialize HTTP client")
}

pub(crate) async fn send(request: RequestBuilder, operation: &str) -> Result<Response> {
    let response = request.send().await.map_err(|error| {
        let detail = if error.is_timeout() {
            "timed out"
        } else if error.is_connect() {
            "could not be reached"
        } else if error.is_builder() {
            "request configuration is invalid"
        } else {
            "request failed"
        };
        anyhow::anyhow!("{operation} {detail}")
    })?;
    let status = response.status();
    ensure!(status.is_success(), "{operation} returned HTTP {status}");
    Ok(response)
}

async fn send_json<T: DeserializeOwned>(request: RequestBuilder, operation: &str) -> Result<T> {
    send(request, operation)
        .await?
        .json()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                anyhow::anyhow!("{operation} response timed out")
            } else {
                anyhow::anyhow!("{operation} returned an invalid response")
            }
        })
}

#[derive(Deserialize)]
struct TranscriptionResponse {
    text: Option<String>,
    segments: Option<Vec<SpeechSegment>>,
}

#[derive(Deserialize)]
struct SpeechSegment {
    start: f64,
    end: f64,
    text: String,
}

impl TranscriptionResponse {
    fn into_cues(self, offset_ms: u64) -> Result<Vec<Cue>> {
        ensure!(
            self.text.is_some() || self.segments.is_some(),
            "speech provider response has no transcript"
        );
        let has_text = self.text.is_some_and(|text| !text.trim().is_empty());
        let mut cues = Vec::new();
        for segment in self.segments.unwrap_or_default() {
            let text = segment.text.trim();
            if text.is_empty() {
                continue;
            }
            ensure!(
                segment.end >= segment.start,
                "speech provider returned an invalid segment range"
            );
            let start_ms = as_millis(segment.start)?
                .checked_add(offset_ms)
                .context("speech segment timestamp overflows")?;
            let end_ms = as_millis(segment.end)?
                .checked_add(offset_ms)
                .context("speech segment timestamp overflows")?;
            let min_end = start_ms
                .checked_add(1)
                .context("speech segment timestamp overflows")?;
            cues.push(Cue {
                start_ms,
                end_ms: end_ms.max(min_end),
                text: text.to_owned(),
            });
        }
        ensure!(
            !cues.is_empty() || !has_text,
            "speech provider returned no timed segments for recognized speech"
        );
        cues.sort_by_key(|cue| (cue.start_ms, cue.end_ms));
        Ok(cues)
    }
}

fn as_millis(seconds: f64) -> Result<u64> {
    let millis = (seconds * 1000.0).round();
    ensure!(
        seconds >= 0.0 && millis < u64::MAX as f64,
        "speech provider returned an invalid timestamp"
    );
    Ok(millis as u64)
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [Message<'a>; 2],
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
    usage: Option<ChatUsage>,
}

#[derive(Default, Deserialize)]
struct ChatUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatMessage,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ChatMessage {
    content: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_product_language_codes_for_whisper() {
        assert_eq!(whisper_language(None), None);
        assert_eq!(whisper_language(Some("auto")), None);
        assert_eq!(whisper_language(Some("zh-cn")).as_deref(), Some("zh"));
        assert_eq!(whisper_language(Some("ZH-TW")).as_deref(), Some("zh"));
        assert_eq!(whisper_language(Some("zh_tw")).as_deref(), Some("zh"));
        assert_eq!(whisper_language(Some("fil")).as_deref(), Some("tl"));
        assert_eq!(whisper_language(Some("jv")).as_deref(), Some("jw"));
        assert_eq!(whisper_language(Some("vi")).as_deref(), Some("vi"));
    }

    #[test]
    fn offsets_segment_timestamps_in_audio_chunks() {
        let speech = TranscriptionResponse {
            text: Some("Hello.".to_owned()),
            segments: Some(vec![SpeechSegment {
                start: 0.1234,
                end: 0.4321,
                text: " Hello. ".to_owned(),
            }]),
        };
        let cues = speech.into_cues(600_012).unwrap();
        assert_eq!(cues[0].start_ms, 600_135);
        assert_eq!(cues[0].end_ms, 600_444);
        assert_eq!(cues[0].text, "Hello.");
    }
}
