//! A dictation with the local model. It can't take in audio bit by bit, so
//! each segment is transcribed when it ends. On a quick graphics card the
//! segment being spoken is also transcribed again and again, to show the text
//! while the user talks.

use crate::cloud_stt::live::{Detector, Ear, Output};
use crate::cloud_stt::segments::{Due, Message};
use crate::cloud_stt::CloudError;
use log::warn;
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

const TICK: Duration = Duration::from_millis(50);
/// New audio that makes another look worthwhile.
const PREVIEW_STEP: usize = 16_000 / 2;
/// The least time between two looks.
const PREVIEW_GAP: Duration = Duration::from_millis(300);

type Running = Pin<Box<dyn Future<Output = Result<String, CloudError>> + Send>>;

/// Transcribes `audio` with `run` until its sender is dropped. Returns the
/// audio that got no text; empty if all went well.
pub async fn transcribe(
    audio: UnboundedReceiver<Vec<f32>>,
    detector: Detector,
    out: &mut (impl Output + Send),
    run: impl Fn(Vec<f32>) -> Running,
    is_quick: impl Fn() -> bool,
) -> Vec<f32> {
    let mut ear = Ear::new(audio, detector);
    // The oldest open segment so far, and whether that is all of it.
    let mut segment: Vec<f32> = Vec::new();
    let mut whole = false;
    let mut running: Option<Running> = None;
    let mut is_final = false;
    let mut started = Instant::now();
    let mut previewed = 0;
    let mut next_preview = Instant::now();
    let mut shown = String::new();
    let mut tick = tokio::time::interval(TICK);

    loop {
        let now = Instant::now();
        while let Some(message) = ear.segments.next_message(now, false) {
            match message {
                Message::Start => {
                    segment.clear();
                    whole = false;
                    previewed = 0;
                }
                Message::Audio(chunk) => segment.extend(chunk),
                Message::End => whole = true,
            }
        }
        if running.is_none() && whole {
            if ear.segments.is_voiced() {
                is_final = true;
                started = now;
                running = Some(run(std::mem::take(&mut segment)));
            } else {
                // The model makes up words for silence.
                ear.segments.finalized("");
                ear.segments.acknowledged(now);
                whole = false;
            }
        } else if running.is_none()
            && is_quick()
            && now >= next_preview
            && segment.len() >= previewed + PREVIEW_STEP
            && ear.segments.is_voiced()
        {
            is_final = false;
            started = now;
            previewed = segment.len();
            running = Some(run(segment.clone()));
        }
        if running.is_none() && !whole {
            // Its text can look short, but asking the same model again
            // wouldn't change that.
            if let Some(Due::Text { text, .. }) = ear.segments.due(now) {
                if !text.is_empty() {
                    out.settled(text);
                }
                continue;
            }
        }
        let pending = ear.segments.pending();
        if pending != shown {
            shown.clone_from(&pending);
            out.pending(pending);
        }
        if ear.stopped && ear.segments.is_empty() {
            return Vec::new();
        }

        tokio::select! {
            samples = ear.audio.recv(), if !ear.stopped => ear.take_in(samples, out),
            result = async { running.as_mut().expect("checked").await }, if running.is_some() => {
                running = None;
                next_preview = Instant::now() + started.elapsed().max(PREVIEW_GAP);
                match result {
                    Ok(text) if is_final => {
                        whole = false;
                        if !text.trim().is_empty() {
                            // It heard all of what the guess was made from.
                            ear.segments.forget_guess();
                        }
                        ear.segments.finalized(&text);
                        ear.segments.acknowledged(Instant::now());
                    }
                    Ok(text) => ear.segments.guessed(&text),
                    Err(e) => {
                        warn!("The local model gave up: {e}");
                        out.offline();
                        while !ear.stopped {
                            let samples = ear.audio.recv().await;
                            ear.take_in(samples, out);
                        }
                        return ear.segments.into_audio();
                    }
                }
            }
            _ = tick.tick() => {}
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc::unbounded_channel;

    #[derive(Default)]
    struct Log {
        settled: Vec<String>,
        pending: Vec<String>,
        offline: bool,
    }

    impl Output for Log {
        fn settled(&mut self, text: String) {
            self.settled.push(text);
        }
        fn pending(&mut self, text: String) {
            self.pending.push(text);
        }
        fn offline(&mut self) {
            self.offline = true;
        }
        fn idle(&mut self) {}
        async fn transcribe(&self, _audio: Vec<f32>) -> Option<String> {
            None
        }
    }

    /// Runs a recording through the real detector and the real model.
    pub fn dictate_for_real(audio: Vec<f32>) -> Vec<String> {
        let mut detector = crate::managers::audio::create_detector().unwrap();
        let mut log = Log::default();
        let (tx, rx) = unbounded_channel();
        for chunk in audio.chunks(256) {
            tx.send(chunk.to_vec()).unwrap();
        }
        drop(tx);
        let rest = tauri::async_runtime::block_on(transcribe(
            rx,
            Box::new(move |frame| detector.is_voice(frame).unwrap()),
            &mut log,
            |audio| {
                Box::pin(async move {
                    tauri::async_runtime::spawn_blocking(move || {
                        let mark = crate::cloud_stt::cancel_mark();
                        super::super::transcribe(&audio, &[], mark)
                    })
                    .await
                    .unwrap()
                })
            },
            || false,
        ));
        assert!(rest.is_empty() && !log.offline);
        log.settled
    }

    /// 100 ms of a word is its number; the "model" reads the numbers back.
    fn read_back(audio: &[f32]) -> String {
        let mut text = String::new();
        let mut last = 0.0;
        for &sample in audio {
            if sample != 0.0 && sample != last {
                text.push(char::from_u32(0x4e00 + sample as u32).unwrap());
            }
            last = sample;
        }
        text
    }

    fn dictate(quick: bool, fail: bool) -> (Log, Vec<f32>, String, usize) {
        let (tx, rx) = unbounded_channel();
        let mut said = String::new();
        let sender = async move {
            for word in 1..=30 {
                let sound = vec![word as f32; 3200];
                tx.send(sound).unwrap();
                tx.send(vec![0.0; if word % 6 == 0 { 16_000 } else { 512 }])
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        for word in 1..=30 {
            said.push(char::from_u32(0x4e00 + word).unwrap());
        }
        let runs = Arc::new(Mutex::new(0));
        let counter = Arc::clone(&runs);
        let mut log = Log::default();
        let rest = tauri::async_runtime::block_on(async {
            tokio::spawn(sender);
            transcribe(
                rx,
                Box::new(|frame| frame.iter().any(|s| *s != 0.0)),
                &mut log,
                move |audio| {
                    *counter.lock().unwrap() += 1;
                    Box::pin(async move {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        if fail {
                            return Err(CloudError::Failed("broken".into()));
                        }
                        Ok(read_back(&audio))
                    })
                },
                || quick,
            )
            .await
        });
        let runs = *runs.lock().unwrap();
        (log, rest, said, runs)
    }

    #[test]
    fn every_word_comes_once_and_in_order() {
        for quick in [false, true] {
            let (log, rest, said, runs) = dictate(quick, false);
            assert!(rest.is_empty() && !log.offline);
            assert_eq!(log.settled.concat(), said, "quick: {quick}");
            assert_eq!(log.settled.len(), 5);
            // Only a quick model shows text ahead of time.
            assert_eq!(runs > 5, quick, "{runs} runs");
            assert_eq!(log.pending.iter().any(|text| !text.is_empty()), quick);
        }
    }

    #[test]
    fn a_broken_model_hands_back_all_audio() {
        let (log, rest, said, _) = dictate(false, true);
        assert!(log.offline && log.settled.is_empty());
        assert_eq!(read_back(&rest), said);
    }
}
