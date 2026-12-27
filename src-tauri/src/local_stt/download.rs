//! Gets the model file, once, from Hugging Face.

use log::{info, warn};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

/// A fixed revision, so that the checksum always fits.
const URL: &str = "https://huggingface.co/handy-computer/Qwen3-ASR-1.7B-gguf/resolve/92282af1610a2db19d66f2bef1e260f5deca782d/Qwen3-ASR-1.7B-Q8_0.gguf";
const FILE: &str = "Qwen3-ASR-1.7B-Q8_0.gguf";
const SIZE: u64 = 2_185_030_624;
const SHA256: &str = "9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Tries in a row that bring nothing new before giving up.
const MAX_FAILURES: u32 = 5;
const ANNOUNCE_EVERY: Duration = Duration::from_millis(250);

static FOLDER: OnceLock<PathBuf> = OnceLock::new();
static APP: OnceLock<AppHandle> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static CHECKING: AtomicBool = AtomicBool::new(false);
static DONE: AtomicU64 = AtomicU64::new(0);
static ERROR: Mutex<Option<String>> = Mutex::new(None);

/// What the window shows.
#[derive(Serialize, Clone, Debug, specta::Type)]
pub struct Status {
    state: State,
    percent: u32,
    /// What the model runs on, once it has.
    device: Option<String>,
    gpu: bool,
    error: Option<String>,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, specta::Type)]
#[serde(rename_all = "lowercase")]
enum State {
    Missing,
    Downloading,
    Checking,
    Ready,
}

pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
    match crate::portable::app_data_dir(app) {
        Ok(folder) => set_folder(folder.join("models")),
        Err(e) => warn!("No folder for the local model: {e}"),
    }
}

pub fn set_folder(folder: PathBuf) {
    let _ = FOLDER.set(folder);
}

/// Where the model is, or will be.
pub fn model_path() -> Option<PathBuf> {
    FOLDER.get().map(|folder| folder.join(FILE))
}

pub fn is_ready() -> bool {
    model_path().is_some_and(|path| path.exists())
}

fn partial_path() -> Option<PathBuf> {
    FOLDER
        .get()
        .map(|folder| folder.join(format!("{FILE}.part")))
}

pub fn partial_size() -> u64 {
    partial_path()
        .and_then(|path| path.metadata().ok())
        .map_or(0, |metadata| metadata.len())
}

pub fn status() -> Status {
    let state = if CHECKING.load(Ordering::Relaxed) {
        State::Checking
    } else if BUSY.load(Ordering::Relaxed) {
        State::Downloading
    } else if is_ready() {
        State::Ready
    } else {
        State::Missing
    };
    let done = if state == State::Downloading {
        DONE.load(Ordering::Relaxed)
    } else {
        partial_size()
    };
    let device = super::device();
    Status {
        state,
        percent: (done * 100 / SIZE).min(100) as u32,
        gpu: device.as_ref().is_some_and(|(gpu, _)| *gpu),
        device: device.map(|(_, name)| name),
        error: ERROR.lock().unwrap().clone(),
    }
}

/// Tells the window about the current status.
pub fn announce() {
    if let Some(app) = APP.get() {
        let _ = app.emit("local-model", status());
    }
}

/// Downloads the model in the background, or goes on with it.
pub fn start() {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    STOP.store(false, Ordering::SeqCst);
    *ERROR.lock().unwrap() = None;
    tauri::async_runtime::spawn(async {
        let result = fetch(None).await;
        BUSY.store(false, Ordering::SeqCst);
        CHECKING.store(false, Ordering::SeqCst);
        match result {
            Ok(()) => {
                info!("The local model is ready");
                super::warm_up();
            }
            Err(_) if STOP.load(Ordering::SeqCst) => info!("Paused the local model's download"),
            Err(message) => {
                warn!("Downloading the local model failed: {message}");
                *ERROR.lock().unwrap() = Some(message);
            }
        }
        announce();
    });
    announce();
}

/// Pauses the download; `start` goes on from there.
pub fn pause() {
    STOP.store(true, Ordering::SeqCst);
}

pub fn delete() -> Result<(), String> {
    if BUSY.load(Ordering::SeqCst) {
        return Err("正在下载，请先暂停".into());
    }
    super::unload();
    for path in [model_path(), partial_path()].into_iter().flatten() {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("删不掉模型文件：{e}"))
            }
            _ => {}
        }
    }
    announce();
    Ok(())
}

/// Downloads what is missing and checks the result. Stops with an error at
/// `limit` bytes.
pub async fn fetch(limit: Option<u64>) -> Result<(), String> {
    let (Some(path), Some(partial)) = (model_path(), partial_path()) else {
        return Err("没有存放模型的文件夹".into());
    };
    if path.exists() {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("建不了模型文件夹：{e}"))?;
    }
    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;

    let mut failures = 0;
    while partial_size() < SIZE {
        let before = partial_size();
        match append(&client, &partial, before, limit).await {
            Ok(()) => {}
            Err(Problem::Final(message)) => return Err(message),
            Err(Problem::Network(message)) => {
                failures = if partial_size() > before {
                    1
                } else {
                    failures + 1
                };
                warn!("The local model's download broke off: {message}");
                if failures >= MAX_FAILURES {
                    return Err("网络断了，点“继续下载”会接着下".into());
                }
                tokio::time::sleep(Duration::from_secs(u64::from(failures) * 2)).await;
            }
        }
    }

    CHECKING.store(true, Ordering::SeqCst);
    announce();
    let checked = partial.clone();
    let sum = tauri::async_runtime::spawn_blocking(move || checksum(&checked))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("读不了下载的文件：{e}"))?;
    if sum != SHA256 {
        let _ = std::fs::remove_file(&partial);
        return Err("下载的文件坏了，请重新下载".into());
    }
    std::fs::rename(&partial, &path).map_err(|e| format!("保存不了模型：{e}"))
}

enum Problem {
    Network(String),
    Final(String),
}

/// Adds to the partial file from `from` on.
async fn append(
    client: &reqwest::Client,
    partial: &PathBuf,
    from: u64,
    limit: Option<u64>,
) -> Result<(), Problem> {
    let network = |e: reqwest::Error| Problem::Network(e.without_url().to_string());
    let disk = |e: std::io::Error| Problem::Final(format!("写不进硬盘，可能空间不够：{e}"));
    let mut response = client
        .get(URL)
        .header("Range", format!("bytes={from}-"))
        .send()
        .await
        .map_err(network)?;
    let status = response.status().as_u16();
    // 200 means the server starts from the beginning.
    let resumed = status == 206;
    if !resumed && status != 200 {
        return Err(Problem::Network(format!("HTTP {status}")));
    }
    let mut file = File::options()
        .create(true)
        .append(resumed)
        .write(true)
        .truncate(!resumed)
        .open(partial)
        .map_err(disk)?;
    let mut done = if resumed { from } else { 0 };
    let mut announced = Instant::now();
    while let Some(bytes) = response.chunk().await.map_err(network)? {
        file.write_all(&bytes).map_err(disk)?;
        done += bytes.len() as u64;
        DONE.store(done, Ordering::Relaxed);
        if STOP.load(Ordering::SeqCst) || limit.is_some_and(|limit| done >= limit) {
            return Err(Problem::Final("已暂停".into()));
        }
        if announced.elapsed() > ANNOUNCE_EVERY {
            announced = Instant::now();
            announce();
        }
    }
    Ok(())
}

fn checksum(path: &PathBuf) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}
