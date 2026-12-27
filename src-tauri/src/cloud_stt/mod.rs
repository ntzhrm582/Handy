//! Cloud speech-to-text. `live` gives text while the user talks (Google);
//! `transcribe` takes a finished recording: ElevenLabs, retries, and whatever
//! `live` could not get through. `local_stt` does both on this computer.

pub mod live;
pub mod segments;
mod wire;

use crate::notices::NoticeCode;
use crate::settings::{AppSettings, CloudProvider};
use log::{info, warn};
use reqwest::header::CONTENT_TYPE;
use serde_json::{json, Value};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const GEMINI_URL: &str = "https://generativelanguage.googleapis.com/v1beta/interactions";
const GEMINI_MODEL: &str = "gemini-transcribe-1";
const ELEVENLABS_URL: &str = "https://api.elevenlabs.io/v1/speech-to-text";
const ELEVENLABS_MODEL: &str = "scribe_v3";

const SAMPLE_RATE: usize = 16_000;
/// ElevenLabs refuses audio under 100 ms, and it holds no words anyway.
const MIN_SAMPLES: usize = SAMPLE_RATE / 10;
/// Keeps the base64 request under Google's 100 MB inline limit.
const MAX_SAMPLES: usize = 30 * 60 * SAMPLE_RATE;
const MAX_GEMINI_TERMS: usize = 1000;
/// Past 100 terms ElevenLabs bills at least 20 seconds per request.
const MAX_ELEVENLABS_TERMS: usize = 100;
const CANCEL_POLL: Duration = Duration::from_millis(25);
const ATTEMPTS: usize = 2;

#[derive(Debug)]
pub enum CloudError {
    Cancelled,
    /// Shown to the user as it is.
    Failed(String),
}

impl fmt::Display for CloudError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "已取消"),
            Self::Failed(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for CloudError {}

/// Bumped by every user cancel; a request begun before the bump stops.
static CANCELS: AtomicU64 = AtomicU64::new(0);

pub fn cancel_mark() -> u64 {
    CANCELS.load(Ordering::SeqCst)
}

pub fn cancel_all() {
    CANCELS.fetch_add(1, Ordering::SeqCst);
}

/// The key for the selected provider, if the user has entered one.
pub fn api_key(settings: &AppSettings) -> Option<&str> {
    settings
        .cloud_api_keys
        .get(settings.cloud_provider.id())
        .map(|key| key.trim())
        .filter(|key| !key.is_empty())
}

/// What the selected provider still needs before it can transcribe.
pub fn missing(settings: &AppSettings) -> Option<NoticeCode> {
    if settings.cloud_provider == CloudProvider::Local {
        (!crate::local_stt::download::is_ready()).then_some(NoticeCode::NoLocalModel)
    } else {
        api_key(settings).is_none().then_some(NoticeCode::NoApiKey)
    }
}

/// Transcribes 16 kHz mono `samples`, blocking until the text is back. Safe
/// to call from any thread, including one running async code.
pub fn transcribe(
    settings: &AppSettings,
    samples: &[f32],
    mark: u64,
) -> Result<String, CloudError> {
    if samples.len() < MIN_SAMPLES {
        return Ok(String::new());
    }
    if samples.len() > MAX_SAMPLES {
        return Err(CloudError::Failed(
            "这段录音超过 30 分钟，请在历史记录里重新转写，软件会自动分段处理".into(),
        ));
    }
    if settings.cloud_provider == CloudProvider::Local {
        return crate::local_stt::transcribe(samples, &settings.custom_words, mark);
    }
    let Some(key) = api_key(settings) else {
        return Err(CloudError::Failed(format!(
            "还没有填写 {} 的 API Key",
            settings.cloud_provider.label()
        )));
    };
    let wav = wire::wav_bytes(samples);
    let audio_secs = samples.len() as f64 / SAMPLE_RATE as f64;
    let timeout = Duration::from_secs_f64(45.0 + audio_secs / 4.0);

    // A thread of its own: blocking on async work panics inside a runtime.
    std::thread::scope(|scope| {
        scope
            .spawn(|| tauri::async_runtime::block_on(run(settings, key, &wav, timeout, mark)))
            .join()
            .unwrap_or_else(|_| Err(CloudError::Failed("联网识别意外中断".into())))
    })
}

async fn run(
    settings: &AppSettings,
    key: &str,
    wav: &[u8],
    timeout: Duration,
    mark: u64,
) -> Result<String, CloudError> {
    let provider = settings.cloud_provider;
    let mut attempt = 1;
    loop {
        let started = Instant::now();
        let request = async {
            match provider {
                CloudProvider::Gemini => gemini(key, wav, &settings.custom_words, timeout).await,
                CloudProvider::ElevenLabs => {
                    elevenlabs(key, wav, &settings.custom_words, timeout).await
                }
                CloudProvider::Local => Err(Failure::new("本地模型不联网")),
            }
        };
        tokio::pin!(request);
        let result = loop {
            if cancel_mark() != mark {
                return Err(CloudError::Cancelled);
            }
            if let Ok(result) = tokio::time::timeout(CANCEL_POLL, request.as_mut()).await {
                break result;
            }
        };
        match result {
            Ok(text) => {
                info!("{} answered in {:?}", provider.label(), started.elapsed());
                return Ok(text);
            }
            Err(failure) if failure.retry && attempt < ATTEMPTS => {
                warn!(
                    "{} failed, trying again: {}",
                    provider.label(),
                    failure.message
                );
                attempt += 1;
            }
            Err(failure) => {
                return Err(CloudError::Failed(format!(
                    "{}：{}",
                    provider.label(),
                    failure.message
                )))
            }
        }
    }
}

struct Failure {
    message: String,
    /// Worth one more try: the provider was unreachable or overloaded.
    retry: bool,
}

impl Failure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry: false,
        }
    }
}

fn client() -> Result<&'static reqwest::Client, Failure> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| Failure::new(format!("无法初始化网络连接：{e}")))?;
    Ok(CLIENT.get_or_init(|| client))
}

async fn gemini(
    key: &str,
    wav: &[u8],
    words: &[String],
    timeout: Duration,
) -> Result<String, Failure> {
    let body = gemini_body(&wire::base64(wav), words).to_string();
    let request = client()?
        .post(GEMINI_URL)
        .header("x-goog-api-key", key)
        .header(CONTENT_TYPE, "application/json")
        .timeout(timeout)
        .body(body);
    gemini_text(&send(request).await?)
}

/// Verbatim (the default mode): smart mode also acts on spoken edits such as
/// "change Tuesday to Wednesday", which would rewrite what was dictated.
/// No `language_codes`: the model detects, and follows mixed Chinese/English.
fn gemini_body(audio: &str, words: &[String]) -> Value {
    let mut body = json!({
        "model": GEMINI_MODEL,
        "input": [{ "type": "audio", "data": audio, "mime_type": "audio/wav" }],
        "store": false,
    });
    let vocabulary: Vec<&str> = words
        .iter()
        .map(|word| word.trim())
        .filter(|word| !word.is_empty())
        .take(MAX_GEMINI_TERMS)
        .collect();
    if !vocabulary.is_empty() {
        body["generation_config"] = json!({
            "transcription_config": { "custom_vocabulary": vocabulary }
        });
    }
    body
}

fn gemini_text(response: &Value) -> Result<String, Failure> {
    let status = response["status"].as_str().unwrap_or("completed");
    if status != "completed" {
        let detail = response["errors"][0]["message"].as_str().unwrap_or(status);
        return Err(Failure::new(format!("识别没有完成（{detail}）")));
    }
    let text: String = response["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| step["type"] == "model_output")
        .filter_map(|step| step["content"].as_array())
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect();
    Ok(text.trim().to_string())
}

async fn elevenlabs(
    key: &str,
    wav: &[u8],
    words: &[String],
    timeout: Duration,
) -> Result<String, Failure> {
    const BOUNDARY: &str = "handy-cloud-7f3a91c25e8d4b06";
    let mut fields = vec![
        ("model_id", ELEVENLABS_MODEL),
        ("tag_audio_events", "false"),
        ("timestamps_granularity", "none"),
    ];
    fields.extend(
        words
            .iter()
            .map(|word| word.trim())
            .filter(|word| wire::valid_keyterm(word))
            .take(MAX_ELEVENLABS_TERMS)
            .map(|word| ("keyterms", word)),
    );
    let request = client()?
        .post(ELEVENLABS_URL)
        .header("xi-api-key", key)
        .header(
            CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .timeout(timeout)
        .body(wire::multipart(BOUNDARY, &fields, wav));
    let response = send(request).await?;
    response["text"]
        .as_str()
        .map(|text| text.trim().to_string())
        .ok_or_else(|| Failure::new("返回的内容里没有文字"))
}

async fn send(request: reqwest::RequestBuilder) -> Result<Value, Failure> {
    let response = request.send().await.map_err(network_failure)?;
    let status = response.status().as_u16();
    let body = response.text().await.map_err(network_failure)?;
    if !(200..300).contains(&status) {
        return Err(http_failure(status, &body));
    }
    serde_json::from_str(&body).map_err(|e| Failure::new(format!("返回的内容无法识别：{e}")))
}

fn network_failure(e: reqwest::Error) -> Failure {
    Failure {
        message: if e.is_timeout() {
            "等待超时，请检查网络".into()
        } else {
            "连接不上，请检查网络".into()
        },
        // A timeout already made the user wait; a second one doubles it.
        retry: !e.is_timeout(),
    }
}

fn http_failure(status: u16, body: &str) -> Failure {
    let detail = error_detail(body);
    let bad_key =
        matches!(status, 401 | 403) || (status == 400 && detail.to_lowercase().contains("api key"));
    let reason = if bad_key {
        "API Key 无效或没有权限"
    } else if status == 429 {
        "请求太频繁，或者额度用完了"
    } else if status >= 500 {
        "对方服务器暂时出错"
    } else {
        "请求被拒绝"
    };
    Failure {
        message: if detail.is_empty() {
            format!("{reason}（{status}）")
        } else {
            format!("{reason}（{status}：{detail}）")
        },
        retry: status >= 500,
    }
}

/// The provider's own message, shortened. Google nests it under `error`,
/// ElevenLabs under `detail`, as an object or a list.
fn error_detail(body: &str) -> String {
    let Ok(json) = serde_json::from_str::<Value>(body) else {
        return String::new();
    };
    let message = [
        &json["error"]["message"],
        &json["detail"]["message"],
        &json["detail"][0]["msg"],
        &json["detail"],
    ]
    .into_iter()
    .find_map(|value| value.as_str())
    .unwrap_or_default();
    message.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_request_carries_audio_and_vocabulary() {
        let body = gemini_body("QUJD", &["Handy".into(), "  ".into()]);
        assert_eq!(body["model"], "gemini-transcribe-1");
        assert_eq!(body["input"][0]["data"], "QUJD");
        assert_eq!(
            body["generation_config"]["transcription_config"]["custom_vocabulary"],
            json!(["Handy"])
        );
        assert!(gemini_body("QUJD", &[]).get("generation_config").is_none());
    }

    #[test]
    fn reads_gemini_text() {
        let ok = json!({ "status": "completed", "steps": [
            { "type": "model_output", "content": [{ "type": "text", "text": "用 API 做 " }] }
        ]});
        assert!(matches!(gemini_text(&ok), Ok(text) if text == "用 API 做"));
        // Silence comes back with nothing in it, which is not an error.
        let silent = json!({ "status": "completed", "steps": [] });
        assert!(matches!(gemini_text(&silent), Ok(text) if text.is_empty()));
        assert!(gemini_text(&json!({ "status": "failed" })).is_err());
    }

    #[test]
    fn explains_http_errors() {
        let bad_key = http_failure(400, r#"{"error":{"message":"API key not valid."}}"#);
        assert!(bad_key.message.contains("API Key 无效"));
        assert!(!bad_key.retry);
        assert!(http_failure(503, "oops").retry);
        assert_eq!(error_detail(r#"{"detail":[{"msg":"bad"}]}"#), "bad");
        assert_eq!(error_detail(r#"{"detail":{"message":"no"}}"#), "no");
    }
}
