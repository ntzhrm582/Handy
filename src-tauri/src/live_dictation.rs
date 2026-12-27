//! A dictation whose text is typed while the user is still talking.
//!
//! `cloud_stt::live` hears the text; each settled piece is typed right away,
//! and the overlay shows what may still change.

use crate::cloud_stt::live::{self, Detector, Output, FRAME, IDLE_LIMIT};
use crate::cloud_stt::segments::gap;
use crate::cloud_stt::{cancel_mark, CloudError};
use crate::local_stt;
use crate::managers::audio::{create_detector, AudioRecordingManager};
use crate::managers::transcription::{finish_text, TranscriptionManager};
use crate::notices::NoticeCode;
use crate::settings::{AppSettings, CloudProvider};
use crate::utils::{self, PasteOutcome};
use crate::TranscriptionCoordinator;
use log::{debug, error, info};
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;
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
    if settings.cloud_provider == CloudProvider::Local {
        local_stt::prepare();
    }
    recorder.set_live_audio(Some(audio_tx));
    *CURRENT.lock().unwrap() = Some(done_rx);

    let app = app.clone();
    let generation = recorder.cancel_generation();
    tauri::async_runtime::spawn(async move {
        let local = settings.cloud_provider == CloudProvider::Local;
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
        let listen = async {
            if local {
                let run = move |audio| run_local(audio, words.clone());
                local_stt::live::transcribe(
                    audio_rx,
                    detector(),
                    &mut typist,
                    run,
                    local_stt::is_quick,
                )
                .await
            } else {
                live::transcribe(&key, &words, audio_rx, detector(), &mut typist).await
            }
        };
        tokio::select! {
            rest = listen => {
                let _ = done_tx.send(Heard { typist, rest });
            }
            () = cancelled => debug!("Live dictation cancelled"),
        }
    });
}

type LocalRun = Pin<Box<dyn Future<Output = Result<String, CloudError>> + Send>>;

fn run_local(audio: Vec<f32>, words: Vec<String>) -> LocalRun {
    Box::pin(async move {
        let mark = cancel_mark();
        tauri::async_runtime::spawn_blocking(move || local_stt::transcribe(&audio, &words, mark))
            .await
            .unwrap_or_else(|_| Err(CloudError::Failed("本地识别意外中断".into())))
    })
}

/// Ends a recording without live text when nobody speaks any more.
pub fn watch_silence(app: &AppHandle) {
    let (audio_tx, mut audio_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<f32>>();
    app.state::<Arc<AudioRecordingManager>>()
        .set_live_audio(Some(audio_tx));
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut detector = detector();
        let mut partial = Vec::new();
        // Voice this long in a row is speech, not a click.
        let (mut voice, mut idle) = (0, 0);
        while let Some(samples) = audio_rx.recv().await {
            partial.extend(samples);
            let whole = partial.len() / FRAME * FRAME;
            for frame in partial.drain(..whole).collect::<Vec<f32>>().chunks(FRAME) {
                voice = if detector(frame) { voice + 1 } else { 0 };
                idle = if voice >= 5 { 0 } else { idle + FRAME };
            }
            if idle >= IDLE_LIMIT.as_secs() as usize * 16_000 {
                return stop_idle(&app);
            }
        }
    });
}

/// Tells speech from other sound.
fn detector() -> Detector {
    match create_detector() {
        Ok(mut detector) => Box::new(move |frame| detector.is_voice(frame).unwrap_or(false)),
        Err(e) => {
            error!("No voice detector; going by volume: {e}");
            Box::new(|frame| {
                let power = frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32;
                power.sqrt() > 0.01
            })
        }
    }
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

fn stop_idle(app: &AppHandle) {
    info!("Nobody has spoken for a while; ending the recording");
    if let Some(coordinator) = app.try_state::<TranscriptionCoordinator>() {
        coordinator.notify_idle();
    }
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

    fn idle(&mut self) {
        stop_idle(&self.app);
    }

    fn transcribe(&self, audio: Vec<f32>) -> impl Future<Output = Option<String>> + Send {
        let manager = Arc::clone(&self.app.state::<Arc<TranscriptionManager>>());
        async move {
            tauri::async_runtime::spawn_blocking(move || manager.transcribe(audio))
                .await
                .ok()?
                .inspect_err(|e| error!("Checking a segment failed: {e}"))
                .ok()
        }
    }
}
