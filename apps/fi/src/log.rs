// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The log: one file a day, with a JSON line per event, per span that ends and per metric.

use std::{
    error::Error,
    fs::DirBuilder,
    io,
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
};

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use serde::{Deserialize, de::IntoDeserializer as _};
use tracing::info;
use tracing_appender::rolling::{InitError, RollingFileAppender, Rotation};
use tracing_subscriber::{
    filter::{LevelFilter, Targets},
    fmt::{self, format::FmtSpan},
    layer::SubscriberExt as _,
    util::{SubscriberInitExt as _, TryInitError},
};

/// The files kept: 14 days, and one more that a start may delete.
const FILES: usize = 15;

/// How much the crates of fi log. Every other crate logs its warnings and errors only, since at
/// a lower level one may write what a command or an answer holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Nothing.
    Off,
    /// Errors.
    Error,
    /// Warnings and errors.
    Warn,
    /// What each prompt did and cost.
    #[default]
    Info,
    /// More.
    Debug,
    /// Everything.
    Trace,
}

impl Level {
    /// The level called `name`, as `FI_LOG` gives it.
    ///
    /// # Errors
    ///
    /// When no level has this name. The error lists those that exist.
    pub fn named(name: &str) -> Result<Self, serde::de::value::Error> {
        Self::deserialize(name.into_deserializer())
    }
}

impl From<Level> for LevelFilter {
    fn from(level: Level) -> Self {
        match level {
            Level::Off => Self::OFF,
            Level::Error => Self::ERROR,
            Level::Warn => Self::WARN,
            Level::Info => Self::INFO,
            Level::Debug => Self::DEBUG,
            Level::Trace => Self::TRACE,
        }
    }
}

/// Why there is no log.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// The directory of the log could not be created.
    #[error("cannot create the log directory {}", path.display())]
    Directory {
        /// The directory.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The file of the day could not be opened.
    #[error("cannot open a log file in {}", path.display())]
    File {
        /// The directory.
        path: PathBuf,
        /// Why.
        #[source]
        source: InitError,
    },
    /// The process has a log already.
    #[error("cannot start the log")]
    Start(#[source] TryInitError),
    /// The metrics of the process go somewhere else already.
    #[error("the metrics are already collected")]
    Metrics(#[source] Box<dyn Error + Send + Sync>),
}

/// The log of the process.
#[derive(Debug)]
pub struct Log {
    metrics: Snapshotter,
}

impl Log {
    /// Writes the metrics that changed since the last call, one line each.
    pub fn write_metrics(&self) {
        for (key, _, _, value) in self.metrics.snapshot().into_vec() {
            let metric: &str = key.key().name();
            // One text, so that lines can be grouped by it.
            let labels: Vec<String> = key
                .key()
                .labels()
                .map(|label| format!("{}={}", label.key(), label.value()))
                .collect();
            let labels: String = labels.join(" ");
            match value {
                DebugValue::Counter(value) if value > 0 => {
                    info!(metric, labels, value, "metric");
                }
                DebugValue::Histogram(values) if !values.is_empty() => {
                    let sum: f64 = values.iter().map(|value| value.into_inner()).sum();
                    info!(metric, labels, count = values.len(), sum, "metric");
                }
                // Unchanged, or a kind fi does not use.
                DebugValue::Counter(_) | DebugValue::Histogram(_) | DebugValue::Gauge(_) => {}
            }
        }
    }
}

/// Sends the spans, events and metrics of the process to the files of `directory`.
///
/// # Errors
///
/// When the directory or the file cannot be created, or the process has a log already.
pub fn start(directory: &Path, level: Level) -> Result<Log, LogError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|source| LogError::Directory {
            path: directory.to_owned(),
            source,
        })?;
    let files = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("fi")
        .filename_suffix("jsonl")
        .max_log_files(FILES)
        .build(directory)
        .map_err(|source| LogError::File {
            path: directory.to_owned(),
            source,
        })?;
    let filter = Targets::new()
        .with_default(LevelFilter::WARN)
        // It quotes what a server sent.
        .with_target("rmcp", LevelFilter::OFF)
        .with_target("fi::", level)
        .with_target("fi_", level);
    let lines = fmt::layer()
        .json()
        .flatten_event(true)
        .with_current_span(true)
        .with_span_list(true)
        .with_span_events(FmtSpan::CLOSE)
        // It would write to stderr, which is the user's.
        .log_internal_errors(false)
        .with_writer(files);
    tracing_subscriber::registry()
        .with(filter)
        .with(lines)
        .try_init()
        .map_err(LogError::Start)?;
    let recorder = DebuggingRecorder::new();
    let metrics = recorder.snapshotter();
    recorder
        .install()
        .map_err(|error| LogError::Metrics(error.into()))?;
    Ok(Log { metrics })
}
