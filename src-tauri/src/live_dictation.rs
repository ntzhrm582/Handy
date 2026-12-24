//! A dictation whose text is typed while the user is still talking.
//!
//! `cloud_stt::live` hears the text; each settled piece is typed right away,
//! and the overlay shows what may still change.

use crate::cloud_stt::live::{self, Output};
use crate::cloud_stt::turns::gap;
use crate::managers::audio::AudioRecordingManager;
use crate::managers::transcription::finish_text;
use crate::notices::NoticeCode;
use crate::settings::AppSettings;
use crate::utils::{self, PasteOutcome};
use log::{debug, error};
use serde::Serialize;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::oneshot;

const CANCEL_POLL: Duration = Duration::from_millis(25);

/// The dictation in progress, from the start of recording to its end.
static CURRENT: Mutex<Option<oneshot::Receiver<Heard>>> = Mutex::new(None);

/// What came of a dictation once its recording has ended.
pub struct Heard {
    pub typist: Typist,
    /// Audio that got no text.
    pub rest: Vec<f32>,
}

/// Starts listening to the microphone's audio. Call before recording starts.
pub fn start(app: &AppHandle, settings: AppSettings) {
    let recorder = Arc::clone(&app.state::<Arc<AudioRecordingManager>>());
    let (audio_tx, audio_rx) = tokio::sync::mpsc::unbounded_channel();
    let (done_tx, done_rx) = oneshot::channel();
    recorder.set_live_audio(Some(audio_tx));
    *CURRENT.lock().unwrap() = Some(done_rx);

    let app = app.clone();
    let generation = recorder.cancel_generation();
    tauri::async_runtime::spawn(async move {
        let key = crate::cloud_stt::api_key(&settings)
            .unwrap_or_default()
            .to_string();
        let words = settings.custom_words.clone();
        let mut typist = Typist::new(app, settings, generation);
        let cancelled = async {
            while !recorder.was_cancelled_since(generation) {
                tokio::time::sleep(CANCEL_POLL).await;
            }
        };
        tokio::select! {
            rest = live::transcribe(&key, &words, audio_rx, &mut typist) => {
                let _ = done_tx.send(Heard { typist, rest });
            }
            () = cancelled => debug!("Live dictation cancelled"),
        }
    });
}

/// Forgets the dictation, because its recording never started.
pub fn abandon(app: &AppHandle) {
    app.state::<Arc<AudioRecordingManager>>()
        .set_live_audio(None);
    take();
}

/// The dictation that belongs to the recording that just ended, if it had
/// live text.
pub fn take() -> Option<oneshot::Receiver<Heard>> {
    CURRENT.lock().unwrap().take()
}

#[derive(Clone, Serialize)]
struct LiveText {
    text: String,
    offline: bool,
}

/// Types pieces of text one after another, in order.
pub struct Typist {
    app: AppHandle,
    settings: AppSettings,
    text: String,
    queue: mpsc::Sender<String>,
    thread: JoinHandle<Option<NoticeCode>>,
}

impl Typist {
    fn new(app: AppHandle, settings: AppSettings, generation: u64) -> Self {
        let (queue, pieces) = mpsc::channel::<String>();
        let handle = app.clone();
        // Off the main thread: pasting sleeps between steps.
        let thread = std::thread::spawn(move || {
            let recorder = Arc::clone(&handle.state::<Arc<AudioRecordingManager>>());
            let mut problem = None;
            for piece in pieces {
                if recorder.was_cancelled_since(generation) {
                    break;
                }
                let piece = tauri::async_runtime::block_on(crate::transcription_hook::apply(
                    &handle, piece,
                ));
                match utils::paste(piece, handle.clone()) {
                    Ok(PasteOutcome::Pasted) => {}
                    Ok(PasteOutcome::Blocked) => problem = Some(NoticeCode::PasteBlockedElevated),
                    Err(e) => {
                        error!("Failed to paste live text: {e}");
                        problem = Some(NoticeCode::PasteFailed);
                    }
                }
            }
            problem
        });
        Self {
            app,
            settings,
            text: String::new(),
            queue,
            thread,
        }
    }

    pub fn add(&mut self, raw: String) {
        let piece = finish_text(raw, &self.settings);
        if piece.is_empty() {
            return;
        }
        let piece = format!("{}{piece}", gap(&self.text, &piece));
        self.text.push_str(&piece);
        let _ = self.queue.send(piece);
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Waits until everything is typed. Returns the whole text, and what went
    /// wrong if some of it could not be typed.
    pub fn finish(self) -> (String, Option<NoticeCode>) {
        drop(self.queue);
        let problem = self.thread.join().unwrap_or(Some(NoticeCode::PasteFailed));
        (self.text, problem)
    }

    fn show(&self, text: String, offline: bool) {
        let _ = self
            .app
            .emit_to("recording_overlay", "live-text", LiveText { text, offline });
    }
}

impl Output for Typist {
    fn settled(&mut self, text: String) {
        self.add(text);
    }

    fn pending(&mut self, text: String) {
        self.show(text, false);
    }

    fn offline(&mut self) {
        self.show(String::new(), true);
    }
}
