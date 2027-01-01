//! Device-independent microphone capture seam for the `practice --mic` path.
//!
//! A [`CaptureSource`] yields the session's only supported audio encoding,
//! `pcm_s16le_16000_mono`, in 100 ms [`CHUNK_BYTES`]-sized chunks. Tests use
//! [`ScriptedSource`]; a real default input device is read through `cpal` by
//! [`MicrophoneSource`]. Nothing here resamples audio: a device that cannot be
//! opened at 16 kHz mono PCM16 fails with a typed error naming the device and
//! the configurations it does support.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Sample rate every GlotCap session requests and stores.
pub const SAMPLE_RATE_HZ: u32 = 16_000;
/// Channel count every GlotCap session requests and stores.
pub const CHANNEL_COUNT: u16 = 1;
/// Bytes in one 100 ms chunk of `pcm_s16le_16000_mono` audio (1600 samples).
pub const CHUNK_BYTES: usize = 3_200;
/// Session format label shared with the session core.
pub const SAMPLE_FORMAT_LABEL: &str = "pcm_s16le_16000_mono";
const SAMPLES_PER_CHUNK: usize = CHUNK_BYTES / 2;
const CAPTURE_POLL: Duration = Duration::from_millis(100);

/// A documented capture failure. `Interrupted` is a normal stop request from
/// the caller, not a device error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// No default input device exists on this host.
    NoInputDevice(String),
    /// The device cannot be opened at the requested configuration; `supported`
    /// lists the configurations the backend reported instead.
    UnsupportedConfiguration {
        device: String,
        requested: String,
        supported: Vec<String>,
    },
    /// Opening, starting or running the capture stream failed.
    Stream(String),
    /// The caller asked the source to stop.
    Interrupted,
}

impl fmt::Display for CaptureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoInputDevice(detail) => write!(formatter, "no input device: {detail}"),
            Self::UnsupportedConfiguration {
                device,
                requested,
                supported,
            } => write!(
                formatter,
                "device {device} does not support {requested}; supported configurations: {}",
                if supported.is_empty() {
                    "none reported by the backend".to_string()
                } else {
                    supported.join(", ")
                }
            ),
            Self::Stream(detail) => write!(formatter, "microphone capture failed: {detail}"),
            Self::Interrupted => formatter.write_str("capture interrupted"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// A source of `pcm_s16le_16000_mono` chunks for one practice session.
///
/// Implementations return `Ok(None)` when the source ends normally and a
/// [`CaptureError`] when it cannot continue. `stop` is polled so a SIGINT can
/// end capture without waiting for the next device callback.
pub trait CaptureSource: Send {
    /// Block for the next chunk. Implementations must return
    /// [`CaptureError::Interrupted`] promptly after `stop` is set.
    fn next_chunk(&mut self, stop: &AtomicBool) -> Result<Option<Vec<u8>>, CaptureError>;
}

/// Deterministic test source: a bounded list of chunks, an optional per-chunk
/// delay, and an optional documented failure after the chunks are exhausted.
pub struct ScriptedSource {
    chunks: VecDeque<Vec<u8>>,
    delay: Option<Duration>,
    failure: Option<CaptureError>,
}

impl ScriptedSource {
    /// Build a source that yields exactly the supplied chunks, then ends.
    pub fn new(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            chunks: chunks.into(),
            delay: None,
            failure: None,
        }
    }

    /// Delay each chunk to model a real-time device in tests.
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    /// Yield the supplied chunks, then return `failure` once.
    pub fn failing_after(chunks: Vec<Vec<u8>>, failure: CaptureError) -> Self {
        Self {
            chunks: chunks.into(),
            delay: None,
            failure: Some(failure),
        }
    }
}

impl CaptureSource for ScriptedSource {
    fn next_chunk(&mut self, stop: &AtomicBool) -> Result<Option<Vec<u8>>, CaptureError> {
        if stop.load(Ordering::SeqCst) {
            return Err(CaptureError::Interrupted);
        }
        if let Some(delay) = self.delay {
            thread::sleep(delay.min(CAPTURE_POLL));
        }
        if stop.load(Ordering::SeqCst) {
            return Err(CaptureError::Interrupted);
        }
        if let Some(chunk) = self.chunks.pop_front() {
            return Ok(Some(chunk));
        }
        if let Some(failure) = self.failure.take() {
            return Err(failure);
        }
        Ok(None)
    }
}

/// Capture from the host's default input device through `cpal`.
pub struct MicrophoneSource {
    chunks: Receiver<Result<Vec<u8>, CaptureError>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MicrophoneSource {
    /// Open the default input device at 16 kHz mono PCM16 with no resampling.
    pub fn open_default() -> Result<Self, CaptureError> {
        let (ready_tx, ready_rx) = channel::<Result<(), CaptureError>>();
        let (chunk_tx, chunk_rx) = channel::<Result<Vec<u8>, CaptureError>>();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread = thread::Builder::new()
            .name("glotcap-capture".to_string())
            .spawn(move || capture_thread(thread_stop, ready_tx, chunk_tx))
            .map_err(|error| {
                CaptureError::Stream(format!("failed to start the capture thread: {error}"))
            })?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                chunks: chunk_rx,
                stop,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(CaptureError::Stream(
                    "the capture thread exited before opening the microphone".to_string(),
                ))
            }
        }
    }
}

impl CaptureSource for MicrophoneSource {
    fn next_chunk(&mut self, stop: &AtomicBool) -> Result<Option<Vec<u8>>, CaptureError> {
        loop {
            if stop.load(Ordering::SeqCst) || self.stop.load(Ordering::SeqCst) {
                return Err(CaptureError::Interrupted);
            }
            match self.chunks.recv_timeout(CAPTURE_POLL) {
                Ok(Ok(chunk)) => {
                    if chunk.len() != CHUNK_BYTES {
                        return Err(CaptureError::Stream(format!(
                            "capture produced {} bytes, expected {CHUNK_BYTES}",
                            chunk.len()
                        )));
                    }
                    return Ok(Some(chunk));
                }
                Ok(Err(error)) => return Err(error),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(CaptureError::Stream(
                        "the microphone stream ended unexpectedly".to_string(),
                    ));
                }
            }
        }
    }
}

impl Drop for MicrophoneSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn capture_thread(
    stop: Arc<AtomicBool>,
    ready: Sender<Result<(), CaptureError>>,
    chunks: Sender<Result<Vec<u8>, CaptureError>>,
) {
    let host = cpal::default_host();
    let Some(device) = host.default_input_device() else {
        let _ = ready.send(Err(CaptureError::NoInputDevice(
            "no default input device is available on this host; connect a microphone and retry"
                .to_string(),
        )));
        return;
    };
    let device_name = device.to_string();
    let requested = format!("{SAMPLE_RATE_HZ} Hz, mono, PCM16 (i16)");
    let mut supported = Vec::new();
    let mut chosen = None;
    match device.supported_input_configs() {
        Ok(configs) => {
            for range in configs {
                supported.push(describe_config(&range));
                if chosen.is_none()
                    && range.channels() == CHANNEL_COUNT
                    && range.sample_format() == SampleFormat::I16
                    && range.min_sample_rate() <= SAMPLE_RATE_HZ
                    && SAMPLE_RATE_HZ <= range.max_sample_rate()
                {
                    chosen = range.try_with_sample_rate(SAMPLE_RATE_HZ);
                }
            }
        }
        Err(error) => {
            let detail =
                format!("device {device_name} could not report its input configurations: {error}");
            let _ = ready.send(Err(match error.kind() {
                cpal::ErrorKind::DeviceNotAvailable
                | cpal::ErrorKind::HostUnavailable
                | cpal::ErrorKind::UnsupportedOperation => CaptureError::NoInputDevice(detail),
                _ => CaptureError::Stream(detail),
            }));
            return;
        }
    }
    let Some(config) = chosen else {
        let _ = ready.send(Err(CaptureError::UnsupportedConfiguration {
            device: device_name,
            requested,
            supported,
        }));
        return;
    };
    let stream_config: StreamConfig = config.into();
    let mut buffer: Vec<i16> = Vec::with_capacity(SAMPLES_PER_CHUNK);
    let data_chunks = chunks.clone();
    let data_callback = move |data: &[i16], _info: &cpal::InputCallbackInfo| {
        for sample in data {
            buffer.push(*sample);
            if buffer.len() == SAMPLES_PER_CHUNK {
                let mut bytes = Vec::with_capacity(CHUNK_BYTES);
                for sample in buffer.drain(..) {
                    bytes.extend_from_slice(&sample.to_le_bytes());
                }
                if data_chunks.send(Ok(bytes)).is_err() {
                    return;
                }
            }
        }
    };
    let error_chunks = chunks;
    let error_callback = move |error: cpal::Error| {
        let _ = error_chunks.send(Err(CaptureError::Stream(format!(
            "the input stream reported an error: {error}"
        ))));
    };
    let stream = match device.build_input_stream::<i16, _, _>(
        stream_config,
        data_callback,
        error_callback,
        None,
    ) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = ready.send(Err(CaptureError::Stream(format!(
                "device {device_name} could not open {requested}: {error}"
            ))));
            return;
        }
    };
    if let Err(error) = stream.play() {
        let _ = ready.send(Err(CaptureError::Stream(format!(
            "device {device_name} could not start capture: {error}"
        ))));
        return;
    }
    let _ = ready.send(Ok(()));
    while !stop.load(Ordering::SeqCst) {
        thread::sleep(CAPTURE_POLL);
    }
}

fn describe_config(range: &cpal::SupportedStreamConfigRange) -> String {
    let rate = if range.min_sample_rate() == range.max_sample_rate() {
        format!("{} Hz", range.min_sample_rate())
    } else {
        format!("{}-{} Hz", range.min_sample_rate(), range.max_sample_rate())
    };
    format!(
        "{rate}, {} channel(s), {:?}",
        range.channels(),
        range.sample_format()
    )
}

/// Handle over a capture source being drained on a blocking task.
pub struct CaptureHandle {
    chunks: tokio::sync::mpsc::Receiver<Result<Vec<u8>, CaptureError>>,
    stop: Arc<AtomicBool>,
}

impl CaptureHandle {
    /// Ask the source to stop at its next chunk boundary.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start draining `source` on a blocking task into an async channel.
pub fn start(source: Box<dyn CaptureSource>) -> CaptureHandle {
    let (sender, chunks) = tokio::sync::mpsc::channel(8);
    let stop = Arc::new(AtomicBool::new(false));
    let task_stop = stop.clone();
    tokio::task::spawn_blocking(move || {
        let mut source = source;
        loop {
            if task_stop.load(Ordering::SeqCst) {
                break;
            }
            match source.next_chunk(&task_stop) {
                Ok(Some(chunk)) => {
                    if sender.blocking_send(Ok(chunk)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(CaptureError::Interrupted) => break,
                Err(error) => {
                    let _ = sender.blocking_send(Err(error));
                    break;
                }
            }
        }
    });
    CaptureHandle { chunks, stop }
}

impl CaptureHandle {
    /// Receive the next captured chunk or terminal error.
    pub async fn next(&mut self) -> Option<Result<Vec<u8>, CaptureError>> {
        self.chunks.recv().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripted_source_yields_exactly_3200_byte_chunks() {
        let source = ScriptedSource::new(vec![vec![7u8; CHUNK_BYTES]; 2]);
        let stop = AtomicBool::new(false);
        let mut source = source;
        assert_eq!(
            source.next_chunk(&stop).unwrap().unwrap().len(),
            CHUNK_BYTES
        );
        assert_eq!(
            source.next_chunk(&stop).unwrap().unwrap().len(),
            CHUNK_BYTES
        );
        assert!(source.next_chunk(&stop).unwrap().is_none());
    }

    #[test]
    fn scripted_source_reports_its_documented_failure() {
        let failure = CaptureError::NoInputDevice("test device".to_string());
        let mut source = ScriptedSource::failing_after(vec![], failure.clone());
        let stop = AtomicBool::new(false);
        assert_eq!(source.next_chunk(&stop), Err(failure));
    }

    #[test]
    fn unsupported_configuration_error_names_the_device_and_a_supported_shape() {
        let error = CaptureError::UnsupportedConfiguration {
            device: "Test Mic".to_string(),
            requested: "16000 Hz, mono, PCM16 (i16)".to_string(),
            supported: vec!["48000 Hz, 2 channel(s), F32".to_string()],
        };
        let text = error.to_string();
        assert!(text.contains("Test Mic"), "{text}");
        assert!(text.contains("48000 Hz, 2 channel(s), F32"), "{text}");
    }
}
