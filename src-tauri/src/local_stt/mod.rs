//! Speech to text on this computer, with Qwen3-ASR 1.7B.
//!
//! The model runs in a second process (`worker`), because a graphics driver
//! that crashes would take the whole app with it, and because ending that
//! process is what frees the graphics memory. If it fails on the graphics
//! card, the same audio is tried again on the processor.

pub mod download;
pub mod live;
pub mod worker;

use crate::cloud_stt::{cancel_mark, CloudError};
use log::{debug, info, warn};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

const SAMPLE_RATE: usize = 16_000;
/// The first load on a graphics card also prepares it, which can take a while.
const LOAD_TIMEOUT: Duration = Duration::from_secs(180);
/// Give the memory back after this long without use.
const UNLOAD_AFTER: Duration = Duration::from_secs(10 * 60);
const POLL: Duration = Duration::from_millis(25);
/// Failures on the graphics card before staying with the processor.
const MAX_GPU_FAILURES: u32 = 2;
/// A run this quick leaves time to show text while the user is still talking.
const QUICK: Duration = Duration::from_millis(1200);

/// Starts a line of the worker's that is a reply; the libraries inside it
/// print lines of their own.
const REPLY: char = '\u{1}';

#[derive(Serialize, Deserialize)]
struct Request {
    id: u64,
    words: Vec<String>,
    /// How many samples follow.
    samples: usize,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
enum Reply {
    Ready { gpu: bool, device: String },
    LoadFailed(String),
    Text { id: u64, text: String },
    RunFailed { id: u64, message: String },
}

struct Worker {
    child: Child,
    input: ChildStdin,
    replies: mpsc::Receiver<Reply>,
    /// What it runs on, once the model is loaded: (graphics card?, name).
    device: Option<(bool, String)>,
    cpu_only: bool,
    started: Instant,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct Engine {
    worker: Option<Worker>,
    gpu_failures: u32,
    next_id: u64,
    last_used: Option<Instant>,
}

static ENGINE: Mutex<Engine> = Mutex::new(Engine {
    worker: None,
    gpu_failures: 0,
    next_id: 0,
    last_used: None,
});
/// The last run was on a graphics card, and quick.
static IS_QUICK: AtomicBool = AtomicBool::new(false);
/// What the model last ran on, for the window.
static DEVICE: Mutex<Option<(bool, String)>> = Mutex::new(None);

enum Failure {
    Cancelled,
    /// The worker is gone or useless.
    Broken(String),
}

pub fn is_quick() -> bool {
    IS_QUICK.load(Ordering::Relaxed)
}

pub fn device() -> Option<(bool, String)> {
    DEVICE.lock().unwrap().clone()
}

/// Transcribes 16 kHz mono `samples`, blocking until the text is back.
pub fn transcribe(samples: &[f32], words: &[String], mark: u64) -> Result<String, CloudError> {
    let model = download::model_path()
        .filter(|path| path.exists())
        .ok_or_else(|| CloudError::Failed("本地模型还没下载".into()))?;
    let mut engine = lock_unless_cancelled(mark)?;
    let mut last = String::new();
    // On the graphics card, then on the processor.
    for retry in [false, true] {
        let cpu_only = retry || engine.gpu_failures >= MAX_GPU_FAILURES;
        match engine.run(&model, cpu_only, samples, words, mark) {
            Ok(text) => return Ok(text),
            Err(Failure::Cancelled) => return Err(CloudError::Cancelled),
            Err(Failure::Broken(message)) => {
                warn!("The local model failed: {message}");
                let was_cpu = engine.worker.take().is_some_and(|worker| worker.cpu_only);
                IS_QUICK.store(false, Ordering::Relaxed);
                last = message;
                if was_cpu {
                    break;
                }
                engine.gpu_failures += 1;
            }
        }
    }
    Err(CloudError::Failed(format!("本地识别失败：{last}")))
}

/// Loads the model ahead of its first use, in the background.
pub fn warm_up() {
    std::thread::spawn(|| {
        let mark = cancel_mark();
        // A breath of silence: also prepares the graphics card.
        if let Err(e) = transcribe(&vec![0.0; SAMPLE_RATE], &[], mark) {
            debug!("The local model did not warm up: {e}");
        }
        download::announce();
    });
}

/// Loads the model if it isn't, because a dictation starts.
pub fn prepare() {
    if ENGINE
        .try_lock()
        .is_ok_and(|engine| engine.worker.is_none())
    {
        warm_up();
    }
}

/// Ends the worker and frees its memory.
pub fn unload() {
    ENGINE.lock().unwrap().worker = None;
}

/// Unloads the model when it hasn't been used for a while.
pub fn unload_when_idle() {
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(30));
        // Locked means in use.
        let Ok(mut engine) = ENGINE.try_lock() else {
            continue;
        };
        let idle = engine
            .last_used
            .is_some_and(|used| used.elapsed() > UNLOAD_AFTER);
        if idle && engine.worker.take().is_some() {
            info!("Unloaded the local model");
        }
    });
}

fn lock_unless_cancelled(mark: u64) -> Result<std::sync::MutexGuard<'static, Engine>, CloudError> {
    loop {
        match ENGINE.try_lock() {
            Ok(engine) => return Ok(engine),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if cancel_mark() != mark => {
                return Err(CloudError::Cancelled)
            }
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(POLL),
        }
    }
}

impl Engine {
    fn run(
        &mut self,
        model: &Path,
        cpu_only: bool,
        samples: &[f32],
        words: &[String],
        mark: u64,
    ) -> Result<String, Failure> {
        self.last_used = Some(Instant::now());
        let broken = |e: std::io::Error| Failure::Broken(e.to_string());
        if self.worker.is_none() {
            self.worker = Some(Worker::start(model, cpu_only).map_err(broken)?);
        }
        let id = self.next_id;
        self.next_id += 1;
        let worker = self.worker.as_mut().expect("just started");
        let (gpu, _) = worker.wait_until_ready(mark)?;

        let started = Instant::now();
        worker
            .send(
                &Request {
                    id,
                    words: words.to_vec(),
                    samples: samples.len(),
                },
                samples,
            )
            .map_err(broken)?;
        let limit = Duration::from_secs(60 + 10 * (samples.len() / SAMPLE_RATE) as u64);
        let text = loop {
            match worker.reply(started, limit, mark)? {
                Reply::Text { id: of, text } if of == id => break text,
                Reply::RunFailed { id: of, message } if of == id => {
                    return Err(Failure::Broken(message))
                }
                // The answer to a request that was cancelled.
                _ => {}
            }
        };
        let took = started.elapsed();
        self.last_used = Some(Instant::now());
        IS_QUICK.store(gpu && took < QUICK, Ordering::Relaxed);
        debug!(
            "The local model took {took:?} for {:.1}s of audio",
            samples.len() as f64 / SAMPLE_RATE as f64
        );
        if echoes(&text, words) {
            // What it says to noise when it has a list of words.
            return Ok(String::new());
        }
        Ok(text.trim().to_string())
    }
}

impl Worker {
    fn start(model: &Path, cpu_only: bool) -> std::io::Result<Self> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut command = Command::new(program()?);
        command.arg("--local-worker").arg(model);
        if cpu_only {
            command.arg("--cpu-only");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let input = child.stdin.take().expect("piped");
        let output = child.stdout.take().expect("piped");
        let errors = child.stderr.take().expect("piped");
        let (tx, replies) = mpsc::channel();
        std::thread::spawn(move || {
            for line in lines(output) {
                let Some((_, reply)) = line.split_once(REPLY) else {
                    continue;
                };
                match serde_json::from_str(reply) {
                    Ok(reply) => {
                        if tx.send(reply).is_err() {
                            return;
                        }
                    }
                    Err(e) => warn!("Unreadable reply from the local model: {e}"),
                }
            }
        });
        std::thread::spawn(move || {
            for line in lines(errors) {
                debug!("local model: {line}");
            }
        });
        info!("Loading the local model (cpu_only={cpu_only})");
        Ok(Self {
            child,
            input,
            replies,
            device: None,
            cpu_only,
            started: Instant::now(),
        })
    }

    fn wait_until_ready(&mut self, mark: u64) -> Result<(bool, String), Failure> {
        loop {
            if let Some(device) = &self.device {
                return Ok(device.clone());
            }
            match self.reply(self.started, LOAD_TIMEOUT, mark)? {
                Reply::Ready { gpu, device } => {
                    info!(
                        "Loaded the local model on {device} (gpu={gpu}) in {:?}",
                        self.started.elapsed()
                    );
                    self.device = Some((gpu, device));
                    DEVICE.lock().unwrap().clone_from(&self.device);
                }
                Reply::LoadFailed(message) => return Err(Failure::Broken(message)),
                _ => {}
            }
        }
    }

    fn send(&mut self, request: &Request, samples: &[f32]) -> std::io::Result<()> {
        let mut bytes = serde_json::to_vec(request)?;
        bytes.push(b'\n');
        bytes.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
        self.input.write_all(&bytes)?;
        self.input.flush()
    }

    /// The next reply. A cancel stops the waiting, not the worker: loading it
    /// again would take longer than letting it finish.
    fn reply(&self, since: Instant, limit: Duration, mark: u64) -> Result<Reply, Failure> {
        loop {
            match self.replies.recv_timeout(POLL) {
                Ok(reply) => return Ok(reply),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Failure::Broken("模型程序意外退出".into()))
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancel_mark() != mark {
                        return Err(Failure::Cancelled);
                    }
                    if since.elapsed() > limit {
                        return Err(Failure::Broken("等待超时".into()));
                    }
                }
            }
        }
    }
}

/// Lines as text, whatever the bytes.
fn lines(source: impl std::io::Read) -> impl Iterator<Item = String> {
    BufReader::new(source)
        .split(b'\n')
        .map_while(Result::ok)
        .map(|line| String::from_utf8_lossy(&line).trim_end().to_string())
}

/// The program with the worker in it: this one.
fn program() -> std::io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(program) = std::env::var_os("HANDY_TEST_PROGRAM") {
        return Ok(program.into());
    }
    std::env::current_exe()
}

/// Whether `text` is just the list of words read back. Models that take such a
/// list may answer noise with it.
fn echoes(text: &str, words: &[String]) -> bool {
    let split = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let said = split(text);
    let (mut at, mut found, mut covered) = (0, 0, 0);
    for word in words.iter().map(|word| split(word)) {
        if word.is_empty() {
            continue;
        }
        if let Some(offset) = said[at..].windows(word.len()).position(|w| w == word) {
            at += offset + word.len();
            found += 1;
            covered += word.len();
        }
    }
    found >= 3 && covered * 4 >= said.len() * 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_list_read_back_is_not_speech() {
        let words = ["Handy", "Qwen", "Claude Opus", "Codex"].map(String::from);
        assert!(echoes("Handy Qwen Claude Opus Codex.", &words));
        assert!(echoes("Handy，Qwen，Claude Opus", &words));
        assert!(!echoes("我用 Claude Opus 改了 Handy", &words));
        assert!(!echoes("好的。", &words));
        assert!(!echoes("", &words));
    }

    /// The real model in the real program, with real speech. Needs
    /// HANDY_TEST_PROGRAM (an installed copy) and HANDY_TEST_SPEECH (a folder
    /// of 16 kHz recordings `<name>.wav` with their text in `<name>.txt`).
    /// GitHub runs it before each release.
    #[test]
    #[ignore]
    fn local_model_hears_every_word() {
        use crate::cloud_stt::segments::join;
        download::set_folder(std::env::temp_dir().join("handy-models"));
        tauri::async_runtime::block_on(async {
            // Interrupted once, then picked up where it stopped.
            if !download::model_path().unwrap().exists() {
                download::fetch(Some(50_000_000)).await.unwrap_err();
                assert!(download::partial_size() >= 50_000_000);
            }
            download::fetch(None).await.unwrap();
        });

        let folder = PathBuf::from(std::env::var("HANDY_TEST_SPEECH").unwrap());
        let mut all_audio = Vec::new();
        let mut all_text = String::new();
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "wav") {
                continue;
            }
            let audio: Vec<f32> = hound::WavReader::open(&path)
                .unwrap()
                .samples::<i16>()
                .map(|s| f32::from(s.unwrap()) / 32768.0)
                .collect();
            let expected = std::fs::read_to_string(path.with_extension("txt")).unwrap();
            let started = Instant::now();
            let text = transcribe(&audio, &["Handy".into()], cancel_mark()).unwrap();
            println!(
                "{}: {:.1}s of audio in {:.1?} on {:?}\n  said:  {}\n  heard: {text}",
                path.file_stem().unwrap().to_string_lossy(),
                audio.len() as f64 / 16_000.0,
                started.elapsed(),
                device(),
                expected.trim(),
            );
            assert!(errors(&expected, &text) <= 0.1, "too many mistakes");
            all_audio.extend(audio);
            all_audio.extend(vec![0.0; SAMPLE_RATE]);
            all_text = join(&all_text, expected.trim());
        }
        assert!(!all_text.is_empty());

        // The same, as a dictation.
        let typed = live::tests::dictate_for_real(all_audio);
        println!("dictated: {typed:?}");
        assert!(typed.len() >= 2, "should be typed piece by piece");
        let whole = typed
            .iter()
            .fold(String::new(), |all, piece| join(&all, piece));
        assert!(errors(&all_text, &whole) <= 0.1, "too many mistakes");

        // Silence is not speech.
        let silence = transcribe(&vec![0.0; SAMPLE_RATE * 3], &[], cancel_mark()).unwrap();
        println!("silence: {silence:?}");

        // A worker that dies is replaced.
        ENGINE
            .lock()
            .unwrap()
            .worker
            .as_mut()
            .unwrap()
            .child
            .kill()
            .unwrap();
        assert!(transcribe(&vec![0.0; SAMPLE_RATE], &[], cancel_mark()).is_ok());
        unload();
    }

    /// Wrong, missing and extra letters, as a share of the letters expected.
    fn errors(expected: &str, heard: &str) -> f64 {
        let letters = |s: &str| -> Vec<char> {
            s.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        };
        let (a, b) = (letters(expected), letters(heard));
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, x) in a.iter().enumerate() {
            let mut corner = row[0];
            row[0] = i + 1;
            for (j, y) in b.iter().enumerate() {
                let next = (corner + usize::from(x != y))
                    .min(row[j] + 1)
                    .min(row[j + 1] + 1);
                corner = std::mem::replace(&mut row[j + 1], next);
            }
        }
        row[b.len()] as f64 / a.len().max(1) as f64
    }

    #[test]
    fn counts_mistakes() {
        assert_eq!(errors("你好，世界", "你好世界。"), 0.0);
        assert_eq!(errors("你好世界", "你号世"), 0.5);
    }
}
