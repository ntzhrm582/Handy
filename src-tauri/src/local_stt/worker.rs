//! The process the model runs in: `handy.exe --local-worker <model>`. Reads
//! requests from its input until that closes, which it does when the app ends.

use super::{Reply, Request, REPLY};
use log::{LevelFilter, Log, Metadata, Record};
use std::io::{BufRead, Read, Write};
use std::path::Path;
use transcribe_cpp::{BackendMask, DeviceType, Feature, Model, ModelOptions, RunOptions, Session};

pub fn run(model: &Path, cpu_only: bool) -> i32 {
    static LOGGER: StderrLogger = StderrLogger;
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(LevelFilter::Info);
    transcribe_cpp::init_logging();

    let (mut session, takes_words) = match load(model, cpu_only) {
        Ok((session, takes_words, ready)) => {
            reply(&ready);
            (session, takes_words)
        }
        Err(message) => {
            reply(&Reply::LoadFailed(message));
            return 1;
        }
    };

    let mut input = std::io::stdin().lock();
    loop {
        let mut line = String::new();
        match input.read_line(&mut line) {
            Ok(0) => return 0,
            Ok(_) => {}
            Err(_) => return 1,
        }
        let Ok(request) = serde_json::from_str::<Request>(&line) else {
            return 1;
        };
        let mut bytes = vec![0; request.samples * size_of::<f32>()];
        if input.read_exact(&mut bytes).is_err() {
            return 1;
        }
        let samples: Vec<f32> = bytes
            .chunks_exact(size_of::<f32>())
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        let options = RunOptions {
            // No language: the model detects, and follows mixed speech.
            vocabulary: if takes_words {
                request.words
            } else {
                Vec::new()
            },
            ..Default::default()
        };
        let id = request.id;
        reply(&match session.run(&samples, &options) {
            Ok(transcript) => Reply::Text {
                id,
                text: transcript.text,
            },
            Err(e) => Reply::RunFailed {
                id,
                message: e.to_string(),
            },
        });
    }
}

fn load(path: &Path, cpu_only: bool) -> Result<(Session, bool, Reply), String> {
    // Keeps a broken graphics driver from being touched at all.
    if cpu_only {
        transcribe_cpp::init_backends_with(None::<&Path>, BackendMask::CPU)
    } else {
        transcribe_cpp::init_backends_default()
    }
    .map_err(|e| e.to_string())?;
    let model = Model::load_with(path, &ModelOptions::default()).map_err(|e| e.to_string())?;
    let session = model.session().map_err(|e| e.to_string())?;
    let device = model.device().map_err(|e| e.to_string())?;
    let gpu = matches!(device.device_type, DeviceType::Gpu | DeviceType::Igpu);
    let device = if device.description.is_empty() {
        device.name.trim().to_string()
    } else {
        device.description.trim().to_string()
    };
    let takes_words = model.supports(Feature::Vocabulary);
    Ok((session, takes_words, Reply::Ready { gpu, device }))
}

fn reply(reply: &Reply) {
    let json = serde_json::to_string(reply).expect("plain data");
    let mut output = std::io::stdout().lock();
    let _ = writeln!(output, "{REPLY}{json}");
    let _ = output.flush();
}

struct StderrLogger;

impl Log for StderrLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= LevelFilter::Info
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{}: {}", record.level(), record.args());
        }
    }

    fn flush(&self) {}
}
