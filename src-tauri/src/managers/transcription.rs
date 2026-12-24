//! Turns a finished recording into the text to paste: `cloud_stt` transcribes,
//! then the Chinese script, filler words and spacing are cleaned up here.

use crate::audio_toolkit::{
    detect_output_language, normalize_transcription_output, remove_filler_words,
    OutputLanguageEvidence,
};
use crate::chinese_script::{chinese_variety_for_text, convert_chinese_script};
use crate::cloud_stt;
use crate::settings::{get_settings, AppSettings};
use anyhow::Result;
use log::{debug, error, info};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Instant;
use tauri::AppHandle;

mod job;

pub use job::ChunkControl;

pub(crate) fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_string()
    }
}

pub struct TranscriptionManager {
    app_handle: AppHandle,
}

impl TranscriptionManager {
    pub fn new(app_handle: &AppHandle) -> Self {
        Self {
            app_handle: app_handle.clone(),
        }
    }

    /// Stops every request in progress, for an explicit user cancel.
    pub fn cancel_transcription(&self) {
        cloud_stt::cancel_all();
    }

    /// Transcribes a finished recording, blocking until the text is back.
    pub fn transcribe(&self, audio: Vec<f32>) -> Result<String> {
        let mark = cloud_stt::cancel_mark();
        if audio.is_empty() {
            return Ok(String::new());
        }
        let started = Instant::now();
        let settings = get_settings(&self.app_handle);
        let text = finish_text(cloud_stt::transcribe(&settings, &audio, mark)?, &settings);

        let elapsed_secs = started.elapsed().as_secs_f64();
        let audio_secs = audio.len() as f64 / 16_000.0;
        info!(
            "Transcribed {:.2}s of audio in {:.2}s ({:.1}x real time): {}",
            audio_secs,
            elapsed_secs,
            real_time_factor(audio_secs, elapsed_secs),
            crate::utils::redact_text(&text)
        );
        Ok(text)
    }
}

/// Cleans up the provider's text. Custom words already went with the request,
/// so there is no fuzzy correction here.
pub(crate) fn finish_text(raw: String, settings: &AppSettings) -> String {
    fail_open_text_transform(raw, |raw| {
        let output_language =
            match detect_output_language(&raw, &["zh".to_string(), "en".to_string()]) {
                Some(language) => {
                    debug!("Text-based language detection resolved '{}'", language);
                    OutputLanguageEvidence::TextDetected(language)
                }
                None => OutputLanguageEvidence::Unknown,
            };
        let raw = match chinese_variety_for_text(&raw, &output_language) {
            Some(variety) => convert_chinese_script(&raw, variety, settings.chinese_script),
            None => raw,
        };
        let text = normalize_transcription_output(&remove_filler_words(
            &raw,
            &output_language,
            &None,
            true,
        ));
        // Short, wordless clips often come back as just "." or "?".
        if text.chars().any(char::is_alphanumeric) {
            text
        } else {
            String::new()
        }
    })
}

fn real_time_factor(audio_secs: f64, compute_secs: f64) -> f64 {
    if compute_secs > 0.0 {
        audio_secs / compute_secs
    } else {
        0.0
    }
}

/// Optional text cleanup must never discard a successful model result. The
/// transform is pure and owns its input, so recovering the untouched text is
/// safe even if a bug in custom-word or filler filtering unwinds.
fn fail_open_text_transform<F>(raw: String, transform: F) -> String
where
    F: FnOnce(String) -> String,
{
    let fallback = raw.clone();
    match catch_unwind(AssertUnwindSafe(|| transform(raw))) {
        Ok(processed) => processed,
        Err(payload) => {
            error!(
                "Optional transcription text post-processing panicked: {}; using the raw transcription",
                panic_payload_message(payload.as_ref())
            );
            fallback
        }
    }
}

#[cfg(test)]
mod tests {
    use super::finish_text;
    use crate::settings::{get_default_settings, ChineseScript};

    #[test]
    fn keeps_mixed_text_and_drops_wordless_results() {
        let mut settings = get_default_settings();
        settings.chinese_script = ChineseScript::Simplified;
        assert_eq!(
            finish_text("這個 project 的 deadline 是下週五。".into(), &settings),
            "这个 project 的 deadline 是下周五。"
        );
        assert_eq!(finish_text(" . ".into(), &settings), "");
    }
}
