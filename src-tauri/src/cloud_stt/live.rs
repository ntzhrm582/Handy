//! Speech to text while the user is still talking, over Google's Live API.
//!
//! `segments` decides what to send and whether what came back is complete;
//! this keeps the connection. When one drops, everything without settled text
//! goes out again on the next. Audio that never got through is handed back.

use super::segments::{fuller, Due, Message as Outgoing, Segments};
use super::{wire, MAX_GEMINI_TERMS, SAMPLE_RATE};
use futures_util::{SinkExt, StreamExt};
use log::{debug, info, warn};
use serde_json::{json, Value};
use std::future::Future;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

const URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const MODEL: &str = "models/gemini-transcribe-live-1";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const SEND_TIMEOUT: Duration = Duration::from_secs(8);
const TICK: Duration = Duration::from_millis(50);
/// Google ends a connection at 10 minutes. Move to a new one between two
/// segments after `ROTATE_SOON`; at `ROTATE_NOW`, end the segment for it.
const ROTATE_SOON: Duration = Duration::from_secs(8 * 60);
const ROTATE_NOW: Duration = Duration::from_secs(9 * 60 + 15);
/// Failed connections in a row before giving up on live text.
const MAX_FAILURES: u32 = 3;
/// Speech without a word back that counts as a stuck connection.
const STUCK_AFTER: Duration = Duration::from_secs(8);
const MAX_STUCK: u32 = 2;
/// Nobody spoke for this long: the user forgot to stop.
pub const IDLE_LIMIT: Duration = Duration::from_secs(60);

/// What the caller does with the text.
pub trait Output {
    /// Settled text, in order, each piece once.
    fn settled(&mut self, text: String);
    /// Text that may still change. Replaces the one before.
    fn pending(&mut self, text: String);
    /// Live text stopped working; the rest comes after the recording ends.
    fn offline(&mut self);
    /// Nobody has spoken for `IDLE_LIMIT`.
    fn idle(&mut self);
    /// Transcribes one stretch of audio by another way, to check on it.
    fn transcribe(&self, audio: Vec<f32>) -> impl Future<Output = Option<String>> + Send;
}

/// Tells speech in one frame of `FRAME` samples from everything else.
pub type Detector = Box<dyn FnMut(&[f32]) -> bool + Send>;
pub const FRAME: usize = 256;

/// Transcribes `audio` until its sender is dropped. Returns the audio no text
/// came back for; empty if all went well.
pub async fn transcribe(
    key: &str,
    words: &[String],
    audio: UnboundedReceiver<Vec<f32>>,
    detector: Detector,
    out: &mut (impl Output + Send),
) -> Vec<f32> {
    // Google takes the key only this way. The address must never be logged.
    let url = format!("{URL}?key={}", key.trim());
    Live::new(url, setup(words), audio, detector, out)
        .run()
        .await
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
        // `segments` makes the cuts.
        "realtimeInputConfig": { "automaticActivityDetection": { "disabled": true } },
    }})
    .to_string()
}

fn encode(message: &Outgoing) -> String {
    let input = match message {
        Outgoing::Start => json!({ "activityStart": {} }),
        Outgoing::End => json!({ "activityEnd": {} }),
        Outgoing::Audio(samples) => json!({ "audio": {
            "data": wire::base64(&wire::pcm_bytes(samples)),
            "mimeType": format!("audio/pcm;rate={SAMPLE_RATE}"),
        }}),
    };
    json!({ "realtimeInput": input }).to_string()
}

/// How one connection ended.
#[derive(Debug, PartialEq)]
enum End {
    /// The user stopped and everything is settled.
    Finished,
    /// Time for a new connection. Nothing is open.
    Rotate,
    Failed {
        /// Trying again would fail the same way (e.g. a bad API key).
        for_good: bool,
    },
}

const FAILED: End = End::Failed { for_good: false };

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Takes in the microphone's audio and cuts it into segments.
pub struct Ear {
    pub audio: UnboundedReceiver<Vec<f32>>,
    pub segments: Segments,
    /// The sender is gone: the user stopped.
    pub stopped: bool,
    detector: Detector,
    /// Audio short of a whole frame for the detector.
    partial: Vec<f32>,
    said_idle: bool,
}

impl Ear {
    pub fn new(audio: UnboundedReceiver<Vec<f32>>, detector: Detector) -> Self {
        Self {
            audio,
            segments: Segments::default(),
            stopped: false,
            detector,
            partial: Vec::new(),
            said_idle: false,
        }
    }

    /// Takes in audio, or the end of it.
    pub fn take_in(&mut self, samples: Option<Vec<f32>>, out: &mut impl Output) {
        let Some(samples) = samples else {
            self.stopped = true;
            let rest = std::mem::take(&mut self.partial);
            if !rest.is_empty() {
                self.segments.push(&rest, false);
            }
            self.segments.finish();
            return;
        };
        self.partial.extend(samples);
        let whole = self.partial.len() / FRAME * FRAME;
        for frame in self.partial[..whole].chunks(FRAME) {
            self.segments.push(frame, (self.detector)(frame));
        }
        self.partial.drain(..whole);
        if !self.said_idle && self.segments.idle() >= IDLE_LIMIT {
            self.said_idle = true;
            out.idle();
        }
    }
}

struct Live<'a, O: Output + Send> {
    url: String,
    setup: String,
    ear: Ear,
    out: &'a mut O,
    /// This connection has returned text.
    answered: bool,
    stuck: u32,
    /// When this connection last returned text, or opened.
    last_heard: Instant,
    shown: String,
}

impl<'a, O: Output + Send> Live<'a, O> {
    fn new(
        url: String,
        setup: String,
        audio: UnboundedReceiver<Vec<f32>>,
        detector: Detector,
        out: &'a mut O,
    ) -> Self {
        Self {
            url,
            setup,
            ear: Ear::new(audio, detector),
            out,
            answered: false,
            stuck: 0,
            last_heard: Instant::now(),
            shown: String::new(),
        }
    }

    async fn run(mut self) -> Vec<f32> {
        let mut failures = 0;
        loop {
            self.answered = false;
            self.ear.segments.restart();
            match self.connection().await {
                End::Finished => return Vec::new(),
                End::Rotate => {
                    debug!("Live transcription moves to a new connection");
                    failures = 0;
                }
                End::Failed { for_good } => {
                    failures = if self.answered { 1 } else { failures + 1 };
                    if self.ear.stopped {
                        // The user is waiting: one request is quicker.
                        return self.ear.segments.into_audio();
                    }
                    if for_good || failures >= MAX_FAILURES {
                        warn!("Live transcription gave up; the rest is transcribed at the end");
                        self.out.offline();
                        while !self.ear.stopped {
                            let samples = self.ear.audio.recv().await;
                            self.ear.take_in(samples, self.out);
                        }
                        return self.ear.segments.into_audio();
                    }
                    tokio::time::sleep(Duration::from_millis(300 * u64::from(failures))).await;
                }
            }
        }
    }

    async fn connection(&mut self) -> End {
        let started = Instant::now();
        let mut socket = match timeout(CONNECT_TIMEOUT, open(&self.url, &self.setup)).await {
            Ok(Ok(socket)) => socket,
            Ok(Err(end)) => return end,
            Err(_) => {
                warn!("Live transcription: connecting timed out");
                return FAILED;
            }
        };
        info!("Live transcription connected in {:?}", started.elapsed());

        let opened = Instant::now();
        self.last_heard = opened;
        let mut leaving = false;
        let mut tick = tokio::time::interval(TICK);
        loop {
            while let Some(message) = self.ear.segments.next_message(Instant::now(), leaving) {
                if !send(&mut socket, encode(&message)).await {
                    return FAILED;
                }
            }
            match self.ear.segments.due(Instant::now()) {
                Some(Due::Text { text, doubtful }) => {
                    self.settle(text, doubtful).await;
                    continue;
                }
                Some(Due::Resend) => {
                    warn!("Live transcription: a segment got no answer; sending it again");
                    return FAILED;
                }
                None => {}
            }
            self.show();
            let end = if self.ear.stopped && self.ear.segments.is_empty() {
                Some(End::Finished)
            } else if leaving && !self.ear.segments.is_sending() {
                Some(End::Rotate)
            } else {
                None
            };
            if let Some(end) = end {
                let _ = timeout(TICK, socket.close(None)).await;
                return end;
            }

            tokio::select! {
                samples = self.ear.audio.recv(), if !self.ear.stopped => self.ear.take_in(samples, self.out),
                message = socket.next() => {
                    let message = match message {
                        Some(Ok(Message::Close(frame))) => {
                            return frame.map_or(FAILED, |f| closed(f.code.into(), &f.reason));
                        }
                        Some(Ok(message)) => message,
                        Some(Err(e)) => return failure(&e),
                        None => return FAILED,
                    };
                    if let Some(json) = parse(&message) {
                        leaving |= json.get("goAway").is_some();
                        self.handle(&json);
                    }
                }
                _ = tick.tick() => {
                    let age = opened.elapsed();
                    leaving |= age > ROTATE_SOON;
                    if age > ROTATE_NOW {
                        self.ear.segments.cut();
                    }
                    // Both, because audio from before the connection arrives
                    // all at once.
                    if self.ear.segments.unanswered() > STUCK_AFTER
                        && self.last_heard.elapsed() > STUCK_AFTER
                        && self.stuck < MAX_STUCK
                    {
                        // Some noises sound like speech, hence the limit.
                        warn!("Live transcription went quiet; reconnecting");
                        self.stuck += 1;
                        return FAILED;
                    }
                }
            }
        }
    }

    fn handle(&mut self, json: &Value) {
        let content = &json["serverContent"];
        if let Some(text) = content["interimInputTranscription"]["text"].as_str() {
            self.heard();
            self.ear.segments.guessed(text);
        }
        if let Some(text) = content["inputTranscription"]["text"].as_str() {
            self.heard();
            self.ear.segments.finalized(text);
        }
        let activity = [&json["voiceActivity"], &content["voiceActivity"]];
        if activity
            .map(Value::to_string)
            .concat()
            .contains("ACTIVITY_END")
        {
            self.ear.segments.acknowledged(Instant::now());
        }
    }

    fn heard(&mut self) {
        self.answered = true;
        self.stuck = 0;
        self.last_heard = Instant::now();
    }

    async fn settle(&mut self, mut text: String, doubtful: Option<Vec<f32>>) {
        self.answered = true;
        if let Some(audio) = doubtful {
            warn!(
                "Live text looks short for {:.1}s of audio; checking it",
                audio.len() as f64 / SAMPLE_RATE as f64
            );
            if let Some(second) = self.out.transcribe(audio).await {
                text = fuller(text, second);
            }
        }
        if !text.is_empty() {
            self.out.settled(text);
        }
    }

    fn show(&mut self) {
        let pending = self.ear.segments.pending();
        if pending != self.shown {
            self.shown = pending.clone();
            self.out.pending(pending);
        }
    }
}

async fn open(url: &str, setup: &str) -> Result<Socket, End> {
    let (mut socket, _) = connect_async(url).await.map_err(|e| failure(&e))?;
    if !send(&mut socket, setup.to_string()).await {
        return Err(FAILED);
    }
    // Audio sent before the server is ready is lost.
    loop {
        match socket.next().await {
            Some(Ok(Message::Close(frame))) => {
                return Err(frame.map_or(FAILED, |f| closed(f.code.into(), &f.reason)))
            }
            Some(Ok(message)) => {
                if parse(&message).is_some_and(|json| json.get("setupComplete").is_some()) {
                    return Ok(socket);
                }
            }
            Some(Err(e)) => return Err(failure(&e)),
            None => return Err(FAILED),
        }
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
            FAILED
        }
        e => {
            warn!("Live transcription lost its connection: {e}");
            FAILED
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
    use super::super::segments::CHUNK;
    use super::*;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
    use tokio_tungstenite::accept_async;

    #[derive(Default)]
    struct Log {
        settled: Vec<String>,
        pending: Vec<String>,
        offline: bool,
        idle: u32,
        second_opinion: Option<String>,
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
        fn idle(&mut self) {
            self.idle += 1;
        }
        async fn transcribe(&self, _audio: Vec<f32>) -> Option<String> {
            self.second_opinion.clone()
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

    fn acknowledged() -> Value {
        json!({ "voiceActivity": { "voiceActivityType": "ACTIVITY_END" } })
    }

    /// Receives one segment and returns the base64 length of its audio.
    async fn segment(server: &mut Server) -> usize {
        let start = receive(server).await.expect("a segment");
        assert!(
            start["realtimeInput"]["activityStart"].is_object(),
            "{start}"
        );
        let mut total = 0;
        loop {
            let message = receive(server).await.expect("the rest of the segment");
            let input = &message["realtimeInput"];
            if input["activityEnd"].is_object() {
                return total;
            }
            total += input["audio"]["data"].as_str().unwrap().len();
        }
    }

    /// `samples` of audio in base64: 2 bytes each, then 4 letters per 3 bytes.
    fn encoded(samples: usize) -> usize {
        samples * 2 * 4 / 3
    }

    async fn dictate(port: u16, audio: UnboundedReceiver<Vec<f32>>, log: &mut Log) -> Vec<f32> {
        let detector = Box::new(|frame: &[f32]| frame[0] != 0.0);
        let url = format!("ws://127.0.0.1:{port}");
        timeout(
            Duration::from_secs(30),
            Live::new(url, setup(&[]), audio, detector, log).run(),
        )
        .await
        .expect("finishes")
    }

    async fn listen() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    fn speak(tx: &UnboundedSender<Vec<f32>>, chunks: usize, sound: f32) {
        for _ in 0..chunks {
            tx.send(vec![sound; CHUNK]).unwrap();
        }
    }

    #[test]
    fn setup_carries_the_words_and_leaves_the_cuts_to_us() {
        let setup: Value = serde_json::from_str(&setup(&["Tauri".into(), " ".into()])).unwrap();
        let setup = &setup["setup"];
        assert_eq!(
            setup["inputAudioTranscription"]["customVocabulary"],
            json!(["Tauri"])
        );
        assert_eq!(
            setup["realtimeInputConfig"]["automaticActivityDetection"]["disabled"],
            true
        );
    }

    #[test]
    fn each_sentence_is_settled_while_the_user_talks_on() {
        tauri::async_runtime::block_on(async {
            let (listener, port) = listen().await;
            let (tx, rx) = unbounded_channel();
            let server = tokio::spawn(async move {
                let mut server = accept(&listener).await;
                speak(&tx, 10, 0.1);
                speak(&tx, 8, 0.0);
                segment(&mut server).await;
                say(&mut server, interim("你好")).await;
                say(&mut server, done("你好。")).await;
                say(&mut server, acknowledged()).await;
                speak(&tx, 10, 0.1);
                drop(tx);
                segment(&mut server).await;
                say(&mut server, done("再见 bye.")).await;
                receive(&mut server).await;
            });
            let mut log = Log::default();
            assert!(dictate(port, rx, &mut log).await.is_empty());
            assert_eq!(log.settled, ["你好。", "再见 bye."]);
            assert!(!log.offline);
            server.await.unwrap();
        });
    }

    #[test]
    fn a_dropped_connection_sends_the_segment_again() {
        tauri::async_runtime::block_on(async {
            let (listener, port) = listen().await;
            let (tx, rx) = unbounded_channel();
            speak(&tx, 5, 0.1);
            let server = tokio::spawn(async move {
                let mut first = accept(&listener).await;
                receive(&mut first).await.unwrap();
                say(&mut first, interim("说到一半")).await;
                drop(first);
                let mut second = accept(&listener).await;
                drop(tx);
                assert!(segment(&mut second).await >= encoded(CHUNK * 5));
                say(&mut second, done("说到一半断线了。")).await;
                receive(&mut second).await;
            });
            let mut log = Log::default();
            assert!(dictate(port, rx, &mut log).await.is_empty());
            assert_eq!(log.settled, ["说到一半断线了。"]);
            server.await.unwrap();
        });
    }

    #[test]
    fn too_little_text_gets_a_second_opinion() {
        tauri::async_runtime::block_on(async {
            let (listener, port) = listen().await;
            let (tx, rx) = unbounded_channel();
            speak(&tx, 100, 0.1);
            drop(tx);
            let server = tokio::spawn(async move {
                let mut server = accept(&listener).await;
                segment(&mut server).await;
                say(&mut server, done("一点点")).await;
                receive(&mut server).await;
            });
            let whole = "十秒钟里其实说了这么多话一句都不能少";
            let mut log = Log {
                second_opinion: Some(whole.into()),
                ..Log::default()
            };
            assert!(dictate(port, rx, &mut log).await.is_empty());
            assert_eq!(log.settled, [whole]);
            server.await.unwrap();
        });
    }

    #[test]
    fn a_backlog_is_not_taken_for_a_stuck_server() {
        tauri::async_runtime::block_on(async {
            let (listener, port) = listen().await;
            let (tx, rx) = unbounded_channel();
            speak(&tx, 200, 0.1);
            drop(tx);
            let server = tokio::spawn(async move {
                let mut server = accept(&listener).await;
                segment(&mut server).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                say(
                    &mut server,
                    done("连接慢的时候先说的二十秒话也不能丢掉要完整地打出来才行"),
                )
                .await;
                receive(&mut server).await;
            });
            let mut log = Log::default();
            assert!(dictate(port, rx, &mut log).await.is_empty());
            assert_eq!(log.settled.len(), 1);
            server.await.unwrap();
        });
    }

    #[test]
    fn without_a_server_all_audio_comes_back() {
        tauri::async_runtime::block_on(async {
            let (listener, port) = listen().await;
            drop(listener);
            let (tx, rx) = unbounded_channel();
            speak(&tx, 1, 0.1);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                speak(&tx, 1, 0.1);
            });
            let mut log = Log::default();
            assert!(dictate(port, rx, &mut log).await.len() >= CHUNK * 2);
            assert!(log.settled.is_empty());
        });
    }

    #[test]
    fn a_minute_of_silence_is_reported_once() {
        tauri::async_runtime::block_on(async {
            let (listener, port) = listen().await;
            let (tx, rx) = unbounded_channel();
            speak(&tx, 1300, 0.0);
            drop(tx);
            let server = tokio::spawn(async move {
                let mut server = accept(&listener).await;
                while let Some(message) = receive(&mut server).await {
                    if message["realtimeInput"]["activityEnd"].is_object() {
                        say(&mut server, acknowledged()).await;
                    }
                }
            });
            let mut log = Log::default();
            assert!(dictate(port, rx, &mut log).await.is_empty());
            assert_eq!((log.idle, log.settled.len()), (1, 0));
            server.await.unwrap();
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
            let detector = Box::new(|_: &[f32]| false);
            let mut live = Live::new(url, setup(&["Tauri".into()]), rx, detector, &mut log);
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
        assert_eq!(closed(1011, "internal"), FAILED);
    }
}
