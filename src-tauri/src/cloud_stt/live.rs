//! Speech to text while the user is still talking, over Google's Live API.
//!
//! Audio that has no final text yet is kept, so a dropped connection sends it
//! again, and audio that never got through is handed back to be transcribed
//! in one piece.

use super::turns::Turns;
use super::{wire, MAX_GEMINI_TERMS, SAMPLE_RATE};
use futures_util::{SinkExt, StreamExt};
use log::{debug, info, warn};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

const URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const MODEL: &str = "models/gemini-transcribe-live-1";

/// 100 ms, as Google recommends.
const CHUNK: usize = SAMPLE_RATE / 10;
/// Without silence after them, the last words tend to go missing.
const END_SILENCE: usize = SAMPLE_RATE / 2;
/// Speech this recent may belong to the next stretch when a final arrives.
const FINAL_LAG: usize = SAMPLE_RATE * 3 / 10;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const SEND_TIMEOUT: Duration = Duration::from_secs(8);
const TICK: Duration = Duration::from_millis(50);
/// Google ends a connection at 10 minutes. Move to a new one at the first
/// pause after `ROTATE_SOON`, or in the middle of speech at `ROTATE_NOW`.
const ROTATE_SOON: Duration = Duration::from_secs(8 * 60);
const ROTATE_NOW: Duration = Duration::from_secs(9 * 60 + 30);
/// The longest wait for the last text once the user has stopped.
const FINISH_MAX: Duration = Duration::from_secs(4);
/// Failed connections in a row before giving up on live text.
const MAX_FAILURES: u32 = 3;
/// Audible audio without a word back that counts as a stuck connection.
const STUCK_AFTER: usize = SAMPLE_RATE * 10;
const MAX_STUCK: u32 = 2;
/// Above a quiet room (about -40 dB).
const AUDIBLE: f32 = 0.01;

/// What the caller does with the text.
pub trait Output {
    /// Settled text, in order, each piece once.
    fn settled(&mut self, text: String);
    /// Text that may still change. Replaces the one before.
    fn pending(&mut self, text: String);
    /// Live text stopped working; the rest comes after the recording ends.
    fn offline(&mut self);
}

/// Transcribes `audio` until its sender is dropped. Returns the audio no text
/// came back for; empty if all went well.
pub async fn transcribe(
    key: &str,
    words: &[String],
    audio: UnboundedReceiver<Vec<f32>>,
    out: &mut impl Output,
) -> Vec<f32> {
    // Google takes the key only this way. The address must never be logged.
    let url = format!("{URL}?key={}", key.trim());
    Live::new(url, setup(words), audio, out).run().await
}

fn setup(words: &[String]) -> String {
    let mut transcription = json!({ "languageCodes": [] });
    let vocabulary: Vec<&str> = words
        .iter()
        .map(|word| word.trim())
        .filter(|word| !word.is_empty())
        .take(MAX_GEMINI_TERMS)
        .collect();
    if !vocabulary.is_empty() {
        transcription["customVocabulary"] = json!(vocabulary);
    }
    json!({ "setup": {
        "model": MODEL,
        "generationConfig": { "responseModalities": ["TEXT"] },
        "inputAudioTranscription": transcription,
    }})
    .to_string()
}

fn audio_message(samples: &[f32]) -> String {
    json!({ "realtimeInput": { "audio": {
        "data": wire::base64(&wire::pcm_bytes(samples)),
        "mimeType": "audio/pcm;rate=16000",
    }}})
    .to_string()
}

/// How one connection ended.
#[derive(Debug, PartialEq)]
enum End {
    /// Everything up to the end of its audio has its text.
    Finished,
    Failed {
        /// Trying again would fail the same way (e.g. a bad API key).
        for_good: bool,
    },
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Live<'a, O: Output> {
    url: String,
    setup: String,
    audio: UnboundedReceiver<Vec<f32>>,
    out: &'a mut O,
    turns: Turns,
    /// Received audio whose text isn't settled.
    unsettled: Vec<f32>,
    /// Where in `unsettled` the last stretch of speech ended.
    speech_end: Option<usize>,
    /// The sender is gone: the user stopped.
    stopped: bool,
    /// Whether the server hears speech, once it has said so.
    speaking: Option<bool>,
    /// Audible samples since the server last reported anything.
    unanswered: usize,
    /// This connection has returned something.
    answered: bool,
    stuck: u32,
}

impl<'a, O: Output> Live<'a, O> {
    fn new(url: String, setup: String, audio: UnboundedReceiver<Vec<f32>>, out: &'a mut O) -> Self {
        Self {
            url,
            setup,
            audio,
            out,
            turns: Turns::default(),
            unsettled: Vec::new(),
            speech_end: None,
            stopped: false,
            speaking: None,
            unanswered: 0,
            answered: false,
            stuck: 0,
        }
    }

    async fn run(mut self) -> Vec<f32> {
        let mut failures = 0;
        loop {
            self.answered = false;
            self.speaking = None;
            self.speech_end = None;
            self.unanswered = 0;
            match self.connection().await {
                End::Finished if self.stopped => return Vec::new(),
                End::Finished => {
                    debug!("Live transcription moves to a new connection");
                    failures = 0;
                }
                End::Failed { for_good } => {
                    // Its audio goes out again, so its guesses are void.
                    self.turns.restart();
                    self.out.pending(String::new());
                    failures = if self.answered { 1 } else { failures + 1 };
                    if self.stopped {
                        return self.unsettled;
                    }
                    if for_good || failures >= MAX_FAILURES {
                        warn!("Live transcription gave up; the rest is transcribed at the end");
                        self.out.offline();
                        while let Some(samples) = self.audio.recv().await {
                            self.unsettled.extend(samples);
                        }
                        return self.unsettled;
                    }
                    tokio::time::sleep(Duration::from_millis(300 * u64::from(failures))).await;
                }
            }
        }
    }

    async fn connection(&mut self) -> End {
        let started = Instant::now();
        let mut socket = match timeout(CONNECT_TIMEOUT, self.open()).await {
            Ok(Ok(socket)) => socket,
            Ok(Err(end)) => return end,
            Err(_) => {
                warn!("Live transcription: connecting timed out");
                return End::Failed { for_good: false };
            }
        };
        info!("Live transcription connected in {:?}", started.elapsed());

        // Audio from before this connection.
        let backlog = std::mem::take(&mut self.unsettled);
        for chunk in backlog.chunks(CHUNK) {
            if !send(&mut socket, audio_message(chunk)).await {
                self.unsettled = backlog;
                return End::Failed { for_good: false };
            }
        }
        self.unsettled = backlog;

        let opened = Instant::now();
        let mut buffer: Vec<f32> = Vec::with_capacity(CHUNK * 2);
        let mut finishing: Option<Instant> = None;
        let mut last_message = Instant::now();
        let mut leaving = false;
        let mut tick = tokio::time::interval(TICK);
        loop {
            tokio::select! {
                samples = self.audio.recv(), if finishing.is_none() => match samples {
                    Some(samples) => {
                        self.take_in(&samples);
                        buffer.extend(samples);
                        if buffer.len() >= CHUNK {
                            let message = audio_message(&buffer);
                            buffer.clear();
                            if !send(&mut socket, message).await {
                                return End::Failed { for_good: false };
                            }
                        }
                    }
                    None => {
                        self.stopped = true;
                        if !end_audio(&mut socket, &mut buffer).await {
                            return End::Failed { for_good: false };
                        }
                        finishing = Some(Instant::now());
                    }
                },
                message = socket.next() => {
                    let message = match message {
                        Some(Ok(message)) => message,
                        Some(Err(e)) => return failure(&e),
                        None => return End::Failed { for_good: false },
                    };
                    if let Message::Close(frame) = &message {
                        let (code, reason) = frame
                            .as_ref()
                            .map_or((0, String::new()), |f| (f.code.into(), f.reason.to_string()));
                        return closed(code, &reason);
                    }
                    let Some(json) = parse(&message) else { continue };
                    last_message = Instant::now();
                    if json.get("goAway").is_some() {
                        leaving = true;
                    }
                    self.handle(&json);
                },
                _ = tick.tick() => {
                    if let Some(text) = self.turns.overdue(Instant::now()) {
                        self.settle(text);
                    }
                    match finishing {
                        Some(since) => {
                            if self.is_finished(since.elapsed(), last_message.elapsed()) {
                                if let Some(text) = self.turns.flush() {
                                    self.out.settled(text);
                                }
                                self.out.pending(String::new());
                                self.unsettled.clear();
                                let _ = timeout(TICK, socket.close(None)).await;
                                return End::Finished;
                            }
                        }
                        None => {
                            let age = opened.elapsed();
                            let paused = self.turns.is_idle() && self.speaking != Some(true);
                            if age > ROTATE_NOW || (paused && (leaving || age > ROTATE_SOON)) {
                                if !end_audio(&mut socket, &mut buffer).await {
                                    return End::Failed { for_good: false };
                                }
                                finishing = Some(Instant::now());
                            } else if self.unanswered > STUCK_AFTER && self.stuck < MAX_STUCK {
                                // Background noise looks the same, hence the
                                // limit.
                                warn!("Live transcription went quiet; reconnecting");
                                self.stuck += 1;
                                return End::Failed { for_good: false };
                            }
                        }
                    }
                },
            }
        }
    }

    async fn open(&self) -> Result<Socket, End> {
        let (mut socket, _) = connect_async(self.url.as_str())
            .await
            .map_err(|e| failure(&e))?;
        if !send(&mut socket, self.setup.clone()).await {
            return Err(End::Failed { for_good: false });
        }
        // Audio sent before the server is ready is lost.
        loop {
            match socket.next().await {
                Some(Ok(Message::Close(frame))) => {
                    return Err(frame.map_or(End::Failed { for_good: false }, |f| {
                        closed(f.code.into(), &f.reason)
                    }))
                }
                Some(Ok(message)) => {
                    if parse(&message).is_some_and(|json| json.get("setupComplete").is_some()) {
                        return Ok(socket);
                    }
                }
                Some(Err(e)) => return Err(failure(&e)),
                None => return Err(End::Failed { for_good: false }),
            }
        }
    }

    fn take_in(&mut self, samples: &[f32]) {
        self.unsettled.extend(samples);
        let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32;
        if power.sqrt() > AUDIBLE {
            self.unanswered += samples.len();
        } else if self.unanswered == 0 && self.turns.is_idle() && self.speaking != Some(true) {
            // Nothing but silence: no need to send it again.
            let extra = self.unsettled.len().saturating_sub(SAMPLE_RATE);
            self.unsettled.drain(..extra);
        }
    }

    fn handle(&mut self, json: &Value) {
        let content = &json["serverContent"];
        let activity = [&json["voiceActivity"], &content["voiceActivity"]]
            .map(Value::to_string)
            .concat();
        if activity.contains("ACTIVITY_START") {
            self.speaking = Some(true);
            self.speech_end = None;
            self.heard();
        }
        if let Some(text) = content["interimInputTranscription"]["text"].as_str() {
            self.heard();
            if let Some(text) = self.turns.interim(text, self.speaking != Some(false)) {
                self.out.settled(text);
            }
        }
        if let Some(text) = content["inputTranscription"]["text"].as_str() {
            self.heard();
            if let Some(text) = self.turns.finished(text) {
                self.settle(text);
            }
        }
        if activity.contains("ACTIVITY_END") {
            self.speaking = Some(false);
            self.speech_end = Some(self.unsettled.len());
            if let Some(text) = self.turns.speech_ended(Instant::now()) {
                self.out.settled(text);
            }
        }
        self.out.pending(self.turns.pending());
    }

    fn heard(&mut self) {
        self.unanswered = 0;
        self.answered = true;
        self.stuck = 0;
    }

    /// Hands out settled text and lets go of its audio.
    fn settle(&mut self, text: String) {
        let end = self
            .speech_end
            .take()
            .unwrap_or_else(|| self.unsettled.len().saturating_sub(FINAL_LAG));
        self.unsettled.drain(..end.min(self.unsettled.len()));
        self.out.settled(text);
        self.out.pending(self.turns.pending());
    }

    fn is_finished(&self, since_end: Duration, quiet: Duration) -> bool {
        const MS: fn(u64) -> Duration = Duration::from_millis;
        if since_end > FINISH_MAX {
            return true;
        }
        if !self.turns.is_idle() || self.speaking == Some(true) {
            return false;
        }
        // Guesses lag speech by about half a second, so allow for words the
        // server hasn't mentioned yet.
        let wait = if self.unanswered == 0 { 700 } else { 2000 };
        quiet > MS(300) && since_end > MS(wait)
    }
}

async fn send(socket: &mut Socket, message: String) -> bool {
    match timeout(SEND_TIMEOUT, socket.send(Message::text(message))).await {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            failure(&e);
            false
        }
        Err(_) => {
            warn!("Live transcription: sending timed out");
            false
        }
    }
}

async fn end_audio(socket: &mut Socket, buffer: &mut Vec<f32>) -> bool {
    buffer.resize(buffer.len() + END_SILENCE, 0.0);
    let last = audio_message(buffer);
    buffer.clear();
    send(socket, last).await
        && send(
            socket,
            json!({ "realtimeInput": { "audioStreamEnd": true } }).to_string(),
        )
        .await
}

/// Google sends its JSON in binary messages.
fn parse(message: &Message) -> Option<Value> {
    match message {
        Message::Text(_) | Message::Binary(_) => serde_json::from_str(message.to_text().ok()?).ok(),
        _ => None,
    }
}

fn failure(error: &WsError) -> End {
    match error {
        WsError::Http(response) => {
            let status = response.status().as_u16();
            warn!("Live transcription refused: HTTP {status}");
            End::Failed {
                for_good: (400..500).contains(&status) && status != 429,
            }
        }
        // Holds the address, and with it the key.
        WsError::Url(_) => {
            warn!("Live transcription: could not reach the server");
            End::Failed { for_good: false }
        }
        e => {
            warn!("Live transcription lost its connection: {e}");
            End::Failed { for_good: false }
        }
    }
}

fn closed(code: u16, reason: &str) -> End {
    let reason: String = reason.chars().take(200).collect();
    warn!("Live transcription closed by the server ({code}): {reason}");
    End::Failed {
        // Invalid request, and policy (bad key, no access, no quota).
        for_good: matches!(code, 1007 | 1008),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc::unbounded_channel;
    use tokio_tungstenite::accept_async;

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
    }

    type Server = WebSocketStream<TcpStream>;

    async fn accept(listener: &TcpListener) -> Server {
        let (stream, _) = listener.accept().await.unwrap();
        let mut server = accept_async(stream).await.unwrap();
        let setup = receive(&mut server).await.unwrap();
        assert_eq!(setup["setup"]["model"], MODEL);
        say(&mut server, json!({ "setupComplete": {} })).await;
        server
    }

    async fn receive(server: &mut Server) -> Option<Value> {
        loop {
            match server.next().await?.ok()? {
                Message::Text(text) => return serde_json::from_str(&text).ok(),
                Message::Close(_) => return None,
                _ => {}
            }
        }
    }

    /// In binary, like the real server.
    async fn say(server: &mut Server, json: Value) {
        let bytes = json.to_string().into_bytes();
        server.send(Message::binary(bytes)).await.unwrap();
    }

    fn interim(text: &str) -> Value {
        json!({ "serverContent": { "interimInputTranscription": { "text": text } } })
    }

    fn done(text: &str) -> Value {
        json!({ "serverContent": { "inputTranscription": { "text": text } } })
    }

    /// Base64 length of the audio received until the stream ends.
    async fn audio_until_end(server: &mut Server) -> usize {
        let mut total = 0;
        while let Some(message) = receive(server).await {
            let input = &message["realtimeInput"];
            if input["audioStreamEnd"] == true {
                return total;
            }
            total += input["audio"]["data"].as_str().unwrap().len();
        }
        panic!("the client left without ending its audio");
    }

    fn live<'a>(port: u16, audio: UnboundedReceiver<Vec<f32>>, out: &'a mut Log) -> Live<'a, Log> {
        Live::new(format!("ws://127.0.0.1:{port}"), setup(&[]), audio, out)
    }

    /// `samples` of audio in base64: 2 bytes each, then 4 letters per 3 bytes.
    fn encoded(samples: usize) -> usize {
        samples * 2 * 4 / 3
    }

    #[test]
    fn setup_carries_the_words() {
        let setup: Value = serde_json::from_str(&setup(&["Tauri".into(), " ".into()])).unwrap();
        assert_eq!(
            setup["setup"]["inputAudioTranscription"]["customVocabulary"],
            json!(["Tauri"])
        );
    }

    #[test]
    fn text_arrives_while_talking_and_the_last_guess_is_kept() {
        tauri::async_runtime::block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (tx, rx) = unbounded_channel();
            let server = tokio::spawn(async move {
                let mut server = accept(&listener).await;
                receive(&mut server).await.unwrap();
                say(&mut server, interim("你好")).await;
                say(&mut server, done("你好。")).await;
                say(&mut server, interim("再见 bye")).await;
                // Only now does the user stop; the last final never comes.
                drop(tx);
                audio_until_end(&mut server).await;
                server.next().await;
            });
            // The channel stays open through the server's copy of `tx`.
            let mut log = Log::default();
            let (audio_tx, audio_rx) = unbounded_channel();
            audio_tx.send(vec![0.1; CHUNK]).unwrap();
            tokio::spawn(async move {
                let mut rx: UnboundedReceiver<Vec<f32>> = rx;
                rx.recv().await;
                drop(audio_tx);
            });
            let rest = live(port, audio_rx, &mut log).run().await;
            assert!(rest.is_empty());
            assert_eq!(log.settled, ["你好。", "再见 bye"]);
            assert!(log.pending.contains(&"你好".to_string()));
            server.abort();
        });
    }

    #[test]
    fn a_dropped_connection_sends_the_audio_again() {
        tauri::async_runtime::block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (tx, rx) = unbounded_channel();
            tx.send(vec![0.1; CHUNK * 5]).unwrap();
            let server = tokio::spawn(async move {
                let mut first = accept(&listener).await;
                receive(&mut first).await.unwrap();
                say(&mut first, interim("说到一半")).await;
                drop(first);
                let mut second = accept(&listener).await;
                drop(tx);
                let audio = audio_until_end(&mut second).await;
                assert!(audio >= encoded(CHUNK * 5));
                say(&mut second, done("说到一半断线了。")).await;
                second.next().await;
            });
            let mut log = Log::default();
            let rest = live(port, rx, &mut log).run().await;
            assert!(rest.is_empty());
            assert_eq!(log.settled, ["说到一半断线了。"]);
            server.await.unwrap();
        });
    }

    #[test]
    fn without_a_server_all_audio_comes_back() {
        tauri::async_runtime::block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            drop(listener);
            let (tx, rx) = unbounded_channel();
            tx.send(vec![0.1; CHUNK]).unwrap();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                tx.send(vec![0.1; CHUNK]).unwrap();
            });
            let mut log = Log::default();
            let rest = live(port, rx, &mut log).run().await;
            assert_eq!(rest.len(), CHUNK * 2);
            assert!(log.settled.is_empty());
        });
    }

    /// Checks the address and encryption against Google itself. Needs a
    /// network, so it only runs when asked for.
    #[test]
    #[ignore]
    fn google_answers_and_refuses_a_made_up_key() {
        tauri::async_runtime::block_on(async {
            let (_tx, rx) = unbounded_channel();
            let mut log = Log::default();
            let url = format!("{URL}?key=made-up-key");
            let mut live = Live::new(url, setup(&["Tauri".into()]), rx, &mut log);
            let end = timeout(CONNECT_TIMEOUT, live.connection()).await.unwrap();
            assert_eq!(end, End::Failed { for_good: true });
        });
    }

    #[test]
    fn a_refused_key_is_not_retried() {
        assert_eq!(
            closed(1008, "API key not valid"),
            End::Failed { for_good: true }
        );
        assert_eq!(closed(1011, "internal"), End::Failed { for_good: false });
    }
}
