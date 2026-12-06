// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Local playback: a backend-agnostic [`PlaybackService`] and the real
//! [`FfmpegAudioBackend`].
//!
//! Upstream plays through Qt Multimedia, which decodes every container yt-dlp
//! delivers (WebM/Opus, M4A/AAC, MP3, ...). The rewrite gets the same format
//! coverage by letting the already required `ffmpeg` decode to PCM, which `rodio`
//! sends to the default audio device. Seeking restarts the decoder at the new
//! position.

use crate::model::{Track, TrackStatus};
use crate::settings::clamp_volume;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Output sample rate of the decoder.
pub const SAMPLE_RATE: u32 = 44_100;
/// Output channels of the decoder.
pub const CHANNELS: u16 = 2;

/// Local playback cannot start or change state.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PlaybackError(pub String);

/// Something the backend observed since the last poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackEvent {
    /// The current track ended normally.
    Finished,
    /// The current track could not be decoded; playback stops without
    /// continuing to another track.
    Failed(String),
}

/// Audio output used by [`PlaybackService`].
pub trait PlaybackBackend: Send {
    /// Start playing `path` from the beginning.
    ///
    /// # Errors
    /// Decoder or device errors.
    fn play(&mut self, path: &Path) -> Result<(), PlaybackError>;
    /// Pause output.
    fn pause(&mut self);
    /// Resume output.
    fn resume(&mut self);
    /// Stop and release the current track.
    fn stop(&mut self);
    /// Jump to `position_ms`.
    ///
    /// # Errors
    /// Decoder errors.
    fn seek(&mut self, position_ms: u64) -> Result<(), PlaybackError>;
    /// Current position.
    fn position_ms(&self) -> u64;
    /// Duration of the current track (0 when unknown).
    fn duration_ms(&self) -> u64;
    /// Volume in percent (perceptual scale).
    fn set_volume(&mut self, volume_percent: u8);
    /// Mute or unmute.
    fn set_muted(&mut self, muted: bool);
    /// Collect events since the last call.
    fn poll_events(&mut self) -> Vec<PlaybackEvent>;
}

/// Validates tracks and coordinates playback state transitions.
pub struct PlaybackService {
    backend: Box<dyn PlaybackBackend>,
    current: Option<Track>,
    paused: bool,
}

impl std::fmt::Debug for PlaybackService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackService")
            .field("current", &self.current)
            .field("paused", &self.paused)
            .finish_non_exhaustive()
    }
}

impl PlaybackService {
    /// A service over `backend`.
    #[must_use]
    pub fn new(backend: Box<dyn PlaybackBackend>) -> Self {
        Self {
            backend,
            current: None,
            paused: false,
        }
    }

    /// The loaded track.
    #[must_use]
    pub fn current_track(&self) -> Option<&Track> {
        self.current.as_ref()
    }

    /// Whether a loaded track is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Play `track` (it must be downloaded and its file must exist).
    ///
    /// # Errors
    /// Validation or backend errors.
    pub fn play(&mut self, track: &Track) -> Result<(), PlaybackError> {
        let path = validated_local_path(track)?;
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.cache_key() != track.cache_key())
        {
            self.backend.stop();
        }
        log::info!("Starting playback for {} - {}", track.artist, track.title);
        self.backend.play(&path)?;
        self.current = Some(track.clone());
        self.paused = false;
        Ok(())
    }

    /// Pause the current track.
    ///
    /// # Errors
    /// When nothing is playing.
    pub fn pause(&mut self) -> Result<(), PlaybackError> {
        if self.current.is_none() {
            return Err(PlaybackError("No track is currently playing".into()));
        }
        self.backend.pause();
        self.paused = true;
        Ok(())
    }

    /// Resume paused playback.
    ///
    /// # Errors
    /// When nothing is paused.
    pub fn resume(&mut self) -> Result<(), PlaybackError> {
        if self.current.is_none() || !self.paused {
            return Err(PlaybackError("No paused track to resume".into()));
        }
        self.backend.resume();
        self.paused = false;
        Ok(())
    }

    /// Stop playback and return the track that was playing.
    pub fn stop(&mut self) -> Option<Track> {
        let stopped = self.current.take()?;
        self.backend.stop();
        self.paused = false;
        Some(stopped)
    }

    /// Forget the finished track without touching the backend.
    pub fn finish_current(&mut self) -> Option<Track> {
        self.paused = false;
        self.current.take()
    }

    /// Seek the current track.
    ///
    /// # Errors
    /// When nothing is playing or the backend fails.
    pub fn seek(&mut self, position_ms: u64) -> Result<(), PlaybackError> {
        if self.current.is_none() {
            return Err(PlaybackError("No track is currently playing".into()));
        }
        self.backend.seek(position_ms)
    }

    /// Current position.
    #[must_use]
    pub fn position_ms(&self) -> u64 {
        self.backend.position_ms()
    }

    /// Current duration.
    #[must_use]
    pub fn duration_ms(&self) -> u64 {
        self.backend.duration_ms()
    }

    /// Set the volume (clamped to 0..=100).
    pub fn set_volume(&mut self, volume_percent: i64) {
        self.backend.set_volume(clamp_volume(volume_percent));
    }

    /// Mute or unmute.
    pub fn set_muted(&mut self, muted: bool) {
        self.backend.set_muted(muted);
    }

    /// Events since the last poll.
    pub fn poll_events(&mut self) -> Vec<PlaybackEvent> {
        self.backend.poll_events()
    }
}

fn validated_local_path(track: &Track) -> Result<PathBuf, PlaybackError> {
    if track.status != TrackStatus::Downloaded {
        return Err(PlaybackError("Selected track is not downloaded".into()));
    }
    let Some(path) = track.local_path.as_deref().filter(|path| !path.is_empty()) else {
        return Err(PlaybackError(
            "Selected track has no local file path".into(),
        ));
    };
    let path = PathBuf::from(path);
    if !path.is_file() {
        return Err(PlaybackError(format!(
            "Local audio file does not exist: {}",
            path.display()
        )));
    }
    Ok(path)
}

/// Convert a 0-100 slider value to a linear amplitude like Qt's
/// `QAudio::convertVolume(LogarithmicVolumeScale -> LinearVolumeScale)`.
#[must_use]
pub fn linear_volume(volume_percent: u8) -> f32 {
    let volume = f64::from(volume_percent.min(100)) / 100.0;
    if volume > 0.99 {
        return 1.0;
    }
    #[allow(clippy::cast_possible_truncation)] // the result lies in 0..=1
    let amplitude = (-(1.0 - volume).ln() / 100_f64.ln()) as f32;
    amplitude
}

/// Upper bound for one `ffprobe` call; playback starts on the UI thread, so a
/// stalled file system must not freeze the window.
pub const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Ask `ffprobe` for the duration of `path` in milliseconds (0 when unknown,
/// failed or timed out after [`PROBE_TIMEOUT`]).
#[must_use]
pub fn probe_duration_ms(path: &Path) -> u64 {
    use crate::work::{CancelToken, CommandRunner as _, SystemCommandRunner};
    let command = [
        "ffprobe".to_owned(),
        "-v".to_owned(),
        "error".to_owned(),
        "-show_entries".to_owned(),
        "format=duration".to_owned(),
        "-of".to_owned(),
        "default=nw=1:nk=1".to_owned(),
        path.to_string_lossy().into_owned(),
    ];
    SystemCommandRunner
        .run(&command, &CancelToken::new(), PROBE_TIMEOUT)
        .ok()
        .filter(|output| output.status == 0)
        .and_then(|output| output.stdout.trim().parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .map_or(0, |seconds| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let millis = (seconds * 1000.0).round() as u64;
            millis
        })
}

/// PCM stream decoded by an `ffmpeg` child process (interleaved `f32`).
pub struct FfmpegPcmStream {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
    start_ms: u64,
    samples_read: Arc<AtomicU64>,
    finished: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
}

impl std::fmt::Debug for FfmpegPcmStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfmpegPcmStream").finish_non_exhaustive()
    }
}

impl FfmpegPcmStream {
    /// Start decoding `path` at `start_ms`.
    ///
    /// # Errors
    /// When `ffmpeg` cannot be started.
    pub fn spawn(path: &Path, start_ms: u64) -> Result<Self, PlaybackError> {
        Self::spawn_decoder("ffmpeg", path, start_ms)
    }

    fn spawn_decoder(program: &str, path: &Path, start_ms: u64) -> Result<Self, PlaybackError> {
        let start = format!("{}.{:03}", start_ms / 1000, start_ms % 1000);
        let mut child = Command::new(program)
            .args(["-nostdin", "-v", "error", "-ss", &start, "-i"])
            .arg(path)
            .args([
                "-vn",
                "-f",
                "f32le",
                "-ac",
                &CHANNELS.to_string(),
                "-ar",
                &SAMPLE_RATE.to_string(),
                "-",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| PlaybackError(format!("Could not start ffmpeg: {error}")))?;
        let stdout = child.stdout.take().expect("stdout is piped");
        Ok(Self {
            child,
            reader: BufReader::with_capacity(64 * 1024, stdout),
            start_ms,
            samples_read: Arc::new(AtomicU64::new(0)),
            finished: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Counter of samples handed out so far (shared with the backend).
    #[must_use]
    pub fn samples_read(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.samples_read)
    }

    /// Flag set once the decoder ran dry (shared with the backend).
    #[must_use]
    pub fn finished_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.finished)
    }

    /// Flag set when the decoder ended with an error status, or produced no
    /// audio at all from the start of the file (shared with the backend).
    #[must_use]
    pub fn failed_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.failed)
    }
}

impl Iterator for FfmpegPcmStream {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let mut bytes = [0_u8; 4];
        if self.reader.read_exact(&mut bytes).is_err() {
            if !self.finished.load(Ordering::SeqCst) {
                let exited_cleanly = self.child.wait().is_ok_and(|status| status.success());
                let nothing_decoded =
                    self.start_ms == 0 && self.samples_read.load(Ordering::Relaxed) == 0;
                if !exited_cleanly || nothing_decoded {
                    self.failed.store(true, Ordering::SeqCst);
                }
                self.finished.store(true, Ordering::SeqCst);
            }
            return None;
        }
        self.samples_read.fetch_add(1, Ordering::Relaxed);
        Some(f32::from_le_bytes(bytes))
    }
}

impl Drop for FfmpegPcmStream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl rodio::Source for FfmpegPcmStream {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        std::num::NonZero::new(CHANNELS).unwrap_or(std::num::NonZero::<u16>::MIN)
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        std::num::NonZero::new(SAMPLE_RATE).unwrap_or(std::num::NonZero::<u32>::MIN)
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Convert a sample count of the decoder output into milliseconds.
#[must_use]
pub fn samples_to_ms(samples: u64) -> u64 {
    samples * 1000 / (u64::from(SAMPLE_RATE) * u64::from(CHANNELS))
}

struct Loaded {
    path: PathBuf,
    player: rodio::Player,
    offset_ms: u64,
    samples_read: Arc<AtomicU64>,
    finished: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    reported: bool,
}

/// An opened audio output: keeps the device alive and hands out its mixer.
trait AudioOutput: Send {
    fn mixer(&self) -> &rodio::mixer::Mixer;
}

impl AudioOutput for rodio::MixerDeviceSink {
    fn mixer(&self) -> &rodio::mixer::Mixer {
        rodio::MixerDeviceSink::mixer(self)
    }
}

/// Opens the audio output on first use.
type OutputOpener = fn() -> Result<Box<dyn AudioOutput>, PlaybackError>;

fn device_error(error: impl std::fmt::Display) -> PlaybackError {
    PlaybackError(format!("Could not open the audio device: {error}"))
}

/// Open the system's default audio device.
fn open_default_output() -> Result<Box<dyn AudioOutput>, PlaybackError> {
    let mut sink = rodio::DeviceSinkBuilder::open_default_sink().map_err(device_error)?;
    sink.log_on_drop(false);
    Ok(Box::new(sink))
}

/// The real backend: `ffmpeg` decodes, `rodio` plays on the default device.
pub struct FfmpegAudioBackend {
    open_output: OutputOpener,
    output: Option<Box<dyn AudioOutput>>,
    loaded: Option<Loaded>,
    duration_ms: u64,
    volume: u8,
    muted: bool,
    paused: bool,
}

impl FfmpegAudioBackend {
    /// A backend that opens the audio device on first use.
    #[must_use]
    pub fn new() -> Self {
        Self::with_output(open_default_output)
    }

    fn with_output(open_output: OutputOpener) -> Self {
        Self {
            open_output,
            output: None,
            loaded: None,
            duration_ms: 0,
            volume: 100,
            muted: false,
            paused: false,
        }
    }

    fn effective_volume(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            linear_volume(self.volume)
        }
    }

    fn start(&mut self, path: &Path, offset_ms: u64) -> Result<(), PlaybackError> {
        let output = match self.output.take() {
            Some(output) => output,
            None => (self.open_output)()?,
        };
        let mixer = self.output.insert(output).mixer().clone();
        let stream = FfmpegPcmStream::spawn(path, offset_ms)?;
        let samples_read = stream.samples_read();
        let finished = stream.finished_flag();
        let failed = stream.failed_flag();
        let player = rodio::Player::connect_new(&mixer);
        player.set_volume(self.effective_volume());
        player.append(stream);
        if self.paused {
            player.pause();
        }
        if let Some(previous) = self.loaded.take() {
            previous.player.stop();
        }
        self.loaded = Some(Loaded {
            path: path.to_path_buf(),
            player,
            offset_ms,
            samples_read,
            finished,
            failed,
            reported: false,
        });
        Ok(())
    }
}

impl Default for FfmpegAudioBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackBackend for FfmpegAudioBackend {
    fn play(&mut self, path: &Path) -> Result<(), PlaybackError> {
        self.paused = false;
        self.duration_ms = probe_duration_ms(path);
        self.start(path, 0)
    }

    fn pause(&mut self) {
        self.paused = true;
        if let Some(loaded) = &self.loaded {
            loaded.player.pause();
        }
    }

    fn resume(&mut self) {
        self.paused = false;
        if let Some(loaded) = &self.loaded {
            loaded.player.play();
        }
    }

    fn stop(&mut self) {
        if let Some(loaded) = self.loaded.take() {
            loaded.player.stop();
        }
        self.duration_ms = 0;
        self.paused = false;
    }

    fn seek(&mut self, position_ms: u64) -> Result<(), PlaybackError> {
        let Some(path) = self.loaded.as_ref().map(|loaded| loaded.path.clone()) else {
            return Err(PlaybackError("No track is currently playing".into()));
        };
        let target = if self.duration_ms > 0 {
            position_ms.min(self.duration_ms)
        } else {
            position_ms
        };
        self.start(&path, target)
    }

    fn position_ms(&self) -> u64 {
        self.loaded.as_ref().map_or(0, |loaded| {
            loaded.offset_ms + samples_to_ms(loaded.samples_read.load(Ordering::Relaxed))
        })
    }

    fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    fn set_volume(&mut self, volume_percent: u8) {
        self.volume = volume_percent.min(100);
        let volume = self.effective_volume();
        if let Some(loaded) = &self.loaded {
            loaded.player.set_volume(volume);
        }
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        let volume = self.effective_volume();
        if let Some(loaded) = &self.loaded {
            loaded.player.set_volume(volume);
        }
    }

    fn poll_events(&mut self) -> Vec<PlaybackEvent> {
        let Some(loaded) = self.loaded.as_mut() else {
            return Vec::new();
        };
        if !loaded.reported && loaded.finished.load(Ordering::SeqCst) && loaded.player.empty() {
            loaded.reported = true;
            if loaded.failed.load(Ordering::SeqCst) {
                return vec![PlaybackEvent::Failed(format!(
                    "Could not decode audio file: {}",
                    loaded.path.display()
                ))];
            }
            return vec![PlaybackEvent::Finished];
        }
        Vec::new()
    }
}

/// Backend without an audio device: it advances a clock in real time and
/// reports the end of the track, so the full workflow (continuation, scrobbling)
/// works in containers, CI and end-to-end tests. Selected with
/// `MY_RUST_FM_PLAYER_AUDIO=null`.
#[derive(Debug, Default)]
pub struct SilentBackend {
    started: Option<std::time::Instant>,
    offset_ms: u64,
    paused_at: Option<u64>,
    duration_ms: u64,
    finished_reported: bool,
}

impl SilentBackend {
    /// A stopped backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl PlaybackBackend for SilentBackend {
    fn play(&mut self, path: &Path) -> Result<(), PlaybackError> {
        let duration_ms = probe_duration_ms(path);
        if duration_ms == 0 {
            // Without a known length the simulated track would end at once and
            // continuation would skip through the library in a tight loop.
            return Err(PlaybackError(format!(
                "Could not read the duration of audio file: {}",
                path.display()
            )));
        }
        self.duration_ms = duration_ms;
        self.offset_ms = 0;
        self.paused_at = None;
        self.finished_reported = false;
        self.started = Some(std::time::Instant::now());
        Ok(())
    }

    fn pause(&mut self) {
        if self.started.is_some() && self.paused_at.is_none() {
            self.paused_at = Some(self.position_ms());
        }
    }

    fn resume(&mut self) {
        if let Some(position) = self.paused_at.take() {
            self.offset_ms = position;
            self.started = Some(std::time::Instant::now());
        }
    }

    fn stop(&mut self) {
        *self = Self::default();
    }

    fn seek(&mut self, position_ms: u64) -> Result<(), PlaybackError> {
        if self.started.is_none() {
            return Err(PlaybackError("No track is currently playing".into()));
        }
        self.offset_ms = position_ms.min(self.duration_ms);
        self.started = Some(std::time::Instant::now());
        if self.paused_at.is_some() {
            self.paused_at = Some(self.offset_ms);
        }
        Ok(())
    }

    fn position_ms(&self) -> u64 {
        if let Some(position) = self.paused_at {
            return position;
        }
        self.started.map_or(0, |started| {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            (self.offset_ms + elapsed).min(self.duration_ms)
        })
    }

    fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    fn set_volume(&mut self, _volume_percent: u8) {}

    fn set_muted(&mut self, _muted: bool) {}

    fn poll_events(&mut self) -> Vec<PlaybackEvent> {
        if self.started.is_some()
            && !self.finished_reported
            && self.paused_at.is_none()
            && self.position_ms() >= self.duration_ms
        {
            self.finished_reported = true;
            return vec![PlaybackEvent::Finished];
        }
        Vec::new()
    }
}

/// The backend selected by `MY_RUST_FM_PLAYER_AUDIO` (`null` = silent).
#[must_use]
pub fn backend_from_environment() -> Box<dyn PlaybackBackend> {
    backend_for(std::env::var("MY_RUST_FM_PLAYER_AUDIO").ok().as_deref())
}

fn backend_for(setting: Option<&str>) -> Box<dyn PlaybackBackend> {
    match setting {
        Some("null") => Box::new(SilentBackend::new()),
        _ => Box::new(FfmpegAudioBackend::new()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Recording backend for service and controller tests.
    #[derive(Default)]
    pub(crate) struct FakeBackend {
        pub log: Arc<Mutex<Vec<String>>>,
        pub events: Arc<Mutex<Vec<PlaybackEvent>>>,
        pub position: Arc<AtomicU64>,
        pub duration: u64,
        pub fail_play: bool,
    }

    impl PlaybackBackend for FakeBackend {
        fn play(&mut self, path: &Path) -> Result<(), PlaybackError> {
            if self.fail_play {
                return Err(PlaybackError("device busy".into()));
            }
            self.log
                .lock()
                .unwrap()
                .push(format!("play {}", path.display()));
            Ok(())
        }
        fn pause(&mut self) {
            self.log.lock().unwrap().push("pause".into());
        }
        fn resume(&mut self) {
            self.log.lock().unwrap().push("resume".into());
        }
        fn stop(&mut self) {
            self.log.lock().unwrap().push("stop".into());
        }
        fn seek(&mut self, position_ms: u64) -> Result<(), PlaybackError> {
            self.position.store(position_ms, Ordering::SeqCst);
            self.log.lock().unwrap().push(format!("seek {position_ms}"));
            Ok(())
        }
        fn position_ms(&self) -> u64 {
            self.position.load(Ordering::SeqCst)
        }
        fn duration_ms(&self) -> u64 {
            self.duration
        }
        fn set_volume(&mut self, volume_percent: u8) {
            self.log
                .lock()
                .unwrap()
                .push(format!("volume {volume_percent}"));
        }
        fn set_muted(&mut self, muted: bool) {
            self.log.lock().unwrap().push(format!("muted {muted}"));
        }
        fn poll_events(&mut self) -> Vec<PlaybackEvent> {
            std::mem::take(&mut *self.events.lock().unwrap())
        }
    }

    fn downloaded(dir: &Path, name: &str) -> Track {
        let path = dir.join(format!("{name}.webm"));
        std::fs::write(&path, b"x").unwrap();
        Track {
            local_path: Some(path.to_string_lossy().into_owned()),
            status: TrackStatus::Downloaded,
            ..Track::new(name, "t").unwrap()
        }
    }

    #[test]
    fn service_state_machine() {
        let dir = tempfile::TempDir::new().unwrap();
        let backend = FakeBackend {
            duration: 9000,
            ..FakeBackend::default()
        };
        let log = Arc::clone(&backend.log);
        let events = Arc::clone(&backend.events);
        let mut service = PlaybackService::new(Box::new(backend));
        assert!(service.pause().is_err());
        assert!(service.resume().is_err());
        assert!(service.seek(1).is_err());
        assert_eq!(service.stop(), None);
        assert_eq!(service.finish_current(), None);
        let first = downloaded(dir.path(), "a");
        let second = downloaded(dir.path(), "b");
        service.play(&first).unwrap();
        service.play(&first).unwrap();
        service.play(&second).unwrap();
        let play_log: Vec<String> = log
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with("play") || *line == "stop")
            .cloned()
            .collect();
        let play_of = |track: &Track| format!("play {}", track.local_path.as_deref().unwrap());
        assert_eq!(
            play_log,
            vec![
                play_of(&first),
                play_of(&first),
                "stop".to_owned(),
                play_of(&second)
            ],
            "only switching to another track stops the backend"
        );
        assert_eq!(service.current_track(), Some(&second));
        service.pause().unwrap();
        assert!(service.is_paused());
        service.resume().unwrap();
        assert!(service.resume().is_err());
        service.seek(1234).unwrap();
        assert_eq!(service.position_ms(), 1234);
        assert_eq!(service.duration_ms(), 9000);
        service.set_volume(150);
        service.set_muted(true);
        events.lock().unwrap().push(PlaybackEvent::Finished);
        assert_eq!(service.poll_events(), vec![PlaybackEvent::Finished]);
        assert_eq!(service.finish_current(), Some(second.clone()));
        service.play(&first).unwrap();
        assert_eq!(service.stop(), Some(first));
        assert!(format!("{service:?}").contains("paused"));
        let log = log.lock().unwrap().clone();
        assert_eq!(
            log.iter().filter(|line| *line == "stop").count(),
            2,
            "switching tracks and stopping stop the backend: {log:?}"
        );
        assert!(log.contains(&"volume 100".to_owned()));
        assert!(log.contains(&"muted true".to_owned()));
    }

    #[test]
    fn service_validates_tracks() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut service = PlaybackService::new(Box::new(FakeBackend::default()));
        let fetched = Track::new("a", "b").unwrap();
        assert_eq!(
            service.play(&fetched).unwrap_err().0,
            "Selected track is not downloaded"
        );
        let no_path = fetched.with_status(TrackStatus::Downloaded, None);
        assert_eq!(
            service.play(&no_path).unwrap_err().0,
            "Selected track has no local file path"
        );
        let missing = Track {
            local_path: Some("/missing.webm".into()),
            ..no_path
        };
        assert!(
            service
                .play(&missing)
                .unwrap_err()
                .0
                .starts_with("Local audio file does not exist")
        );
        let mut failing = PlaybackService::new(Box::new(FakeBackend {
            fail_play: true,
            ..FakeBackend::default()
        }));
        assert!(failing.play(&downloaded(dir.path(), "c")).is_err());
        assert!(failing.current_track().is_none());
    }

    #[test]
    fn volume_conversion_matches_qt() {
        assert!((linear_volume(0) - 0.0).abs() < f32::EPSILON);
        assert!((linear_volume(100) - 1.0).abs() < f32::EPSILON);
        assert!((linear_volume(50) - 0.150_515).abs() < 1e-5);
        assert!((linear_volume(200) - 1.0).abs() < f32::EPSILON);
        assert_eq!(samples_to_ms(88_200), 1000);
    }

    fn sine(dir: &Path) -> PathBuf {
        sine_of(dir, 1)
    }

    fn sine_of(dir: &Path, seconds: u32) -> PathBuf {
        let path = dir.join(format!("sine{seconds}.ogg"));
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency=440:duration={seconds}"),
                "-c:a",
                "libvorbis",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        path
    }

    #[test]
    fn ffmpeg_stream_decodes_and_probes() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = sine(dir.path());
        let duration = probe_duration_ms(&path);
        assert!((900..=1100).contains(&duration), "{duration}");
        assert_eq!(probe_duration_ms(&dir.path().join("missing.ogg")), 0);
        let stream = FfmpegPcmStream::spawn(&path, 500).unwrap();
        let counter = stream.samples_read();
        let finished = stream.finished_flag();
        assert!(format!("{stream:?}").contains("FfmpegPcmStream"));
        assert_eq!(rodio::Source::channels(&stream).get(), 2);
        assert_eq!(rodio::Source::sample_rate(&stream).get(), 44_100);
        assert_eq!(rodio::Source::current_span_len(&stream), None);
        assert_eq!(rodio::Source::total_duration(&stream), None);
        let samples = stream.count();
        assert!(samples > 30_000 && samples < 60_000, "{samples}");
        assert_eq!(
            counter.load(Ordering::SeqCst),
            u64::try_from(samples).unwrap()
        );
        assert!(finished.load(Ordering::SeqCst));
    }

    #[test]
    fn silent_backend_simulates_playback() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = sine(dir.path());
        let mut backend = SilentBackend::new();
        assert!(backend.seek(5).is_err());
        backend.pause();
        backend.resume();
        // Pausing and resuming without a track must not start the clock.
        assert!(backend.seek(5).is_err());
        assert_eq!(backend.position_ms(), 0);
        backend.play(&path).unwrap();
        backend.set_volume(10);
        backend.set_muted(true);
        assert!(backend.duration_ms() > 900);
        backend.pause();
        let paused = backend.position_ms();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(backend.position_ms(), paused);
        assert!(backend.poll_events().is_empty());
        backend.seek(200).unwrap();
        assert_eq!(backend.position_ms(), 200);
        backend.resume();
        backend.seek(backend.duration_ms()).unwrap();
        assert_eq!(backend.poll_events(), vec![PlaybackEvent::Finished]);
        assert!(backend.poll_events().is_empty());
        backend.stop();
        assert_eq!(backend.position_ms(), 0);
        let _ = backend_from_environment();
    }

    #[test]
    fn broken_files_are_reported_as_failures() {
        let dir = tempfile::TempDir::new().unwrap();
        let broken = dir.path().join("broken.webm");
        std::fs::write(&broken, b"not audio at all").unwrap();
        let mut silent = SilentBackend::new();
        let error = silent.play(&broken).unwrap_err();
        assert!(error.0.contains("Could not read the duration"), "{error}");
        assert!(silent.poll_events().is_empty());

        let stream = FfmpegPcmStream::spawn(&broken, 0).unwrap();
        let (finished, failed) = (stream.finished_flag(), stream.failed_flag());
        assert_eq!(stream.count(), 0);
        assert!(finished.load(Ordering::SeqCst) && failed.load(Ordering::SeqCst));

        // Seeking past the end of a good file is a normal end, not a failure.
        let good = sine(dir.path());
        let stream = FfmpegPcmStream::spawn(&good, 60_000).unwrap();
        let (finished, failed) = (stream.finished_flag(), stream.failed_flag());
        let _ = stream.count();
        assert!(finished.load(Ordering::SeqCst));
        assert!(!failed.load(Ordering::SeqCst));
    }

    #[test]
    fn real_backend_without_track_is_inert() {
        let mut backend = FfmpegAudioBackend::default();
        assert_eq!(backend.volume, 100);
        backend.pause();
        backend.resume();
        backend.set_volume(40);
        backend.set_muted(true);
        assert!((backend.effective_volume() - 0.0).abs() < f32::EPSILON);
        backend.set_muted(false);
        assert!(backend.effective_volume() > 0.0);
        assert!(backend.seek(10).is_err());
        assert_eq!(backend.position_ms(), 0);
        assert_eq!(backend.duration_ms(), 0);
        assert!(backend.poll_events().is_empty());
        backend.stop();
    }

    #[test]
    fn default_output_opens_or_fails_cleanly() {
        // Only opens the device (nothing is played); CI machines have no
        // sound card, where opening must fail with a clear message.
        let opened = open_default_output().map(|output| output.mixer().clone());
        let error = opened.err().map(|error| error.0);
        assert!(
            error.as_ref().is_none_or(|e| e.contains("audio device")),
            "{error:?}"
        );
        assert_eq!(
            device_error("no card").0,
            "Could not open the audio device: no card"
        );
    }

    /// A device-less output: its mixer is never pulled, so nothing is heard.
    struct MutedOutput(rodio::mixer::Mixer);

    impl AudioOutput for MutedOutput {
        fn mixer(&self) -> &rodio::mixer::Mixer {
            &self.0
        }
    }

    fn muted_output() -> Result<Box<dyn AudioOutput>, PlaybackError> {
        let channels = std::num::NonZero::new(CHANNELS).unwrap();
        let rate = std::num::NonZero::new(SAMPLE_RATE).unwrap();
        Ok(Box::new(MutedOutput(rodio::mixer::mixer(channels, rate).0)))
    }

    fn missing_output() -> Result<Box<dyn AudioOutput>, PlaybackError> {
        Err(device_error("no card"))
    }

    #[test]
    fn real_backend_reports_a_missing_device() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut backend = FfmpegAudioBackend::with_output(missing_output);
        let error = backend.play(&sine(dir.path())).unwrap_err();
        assert_eq!(error.0, "Could not open the audio device: no card");
        assert!(backend.output.is_none() && backend.loaded.is_none());
    }

    #[test]
    fn real_backend_starts_seeks_and_keeps_pause_state() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = sine(dir.path());
        let mut backend = FfmpegAudioBackend::with_output(muted_output);
        backend.play(&path).unwrap();
        assert!(backend.duration_ms() > 0);
        assert!(backend.output.is_some());
        assert!(!player(&backend).is_paused());
        backend.pause();
        backend.seek(60_000).unwrap();
        let loaded = backend.loaded.as_ref().unwrap();
        assert_eq!(loaded.offset_ms, backend.duration_ms(), "clamped");
        assert!(loaded.player.is_paused(), "a seek keeps the pause");
        // Without a known duration the requested position is used as is.
        backend.duration_ms = 0;
        backend.seek(60_000).unwrap();
        assert_eq!(backend.loaded.as_ref().unwrap().offset_ms, 60_000);
        backend.stop();
        assert!(backend.loaded.is_none());
    }

    #[test]
    fn missing_decoder_is_reported() {
        let error =
            FfmpegPcmStream::spawn_decoder("/nonexistent/ffmpeg", Path::new("a"), 0).unwrap_err();
        assert!(error.0.starts_with("Could not start ffmpeg: "), "{error}");
    }

    #[test]
    fn audio_setting_selects_the_backend() {
        for setting in [None, Some("null"), Some("rodio")] {
            let mut backend = backend_for(setting);
            assert_eq!(backend.position_ms(), 0);
            assert!(backend.seek(1).is_err(), "nothing loaded yet");
        }
    }

    #[test]
    fn probe_scales_seconds_to_milliseconds() {
        let dir = tempfile::TempDir::new().unwrap();
        let duration = probe_duration_ms(&sine_of(dir.path(), 3));
        assert!((2900..=3100).contains(&duration), "{duration}");
    }

    #[test]
    fn ffmpeg_stream_flags_only_real_failures() {
        let dir = tempfile::TempDir::new().unwrap();
        // A normal decode from the start is neither failed nor unfinished.
        let stream = FfmpegPcmStream::spawn(&sine(dir.path()), 0).unwrap();
        let (finished, failed) = (stream.finished_flag(), stream.failed_flag());
        assert!(stream.count() > 60_000);
        assert!(finished.load(Ordering::SeqCst));
        assert!(!failed.load(Ordering::SeqCst));
        // A valid but empty file decodes cleanly yet yields nothing: a failure.
        let empty = dir.path().join("empty.wav");
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .args(["anullsrc=r=44100:cl=stereo", "-t", "0"])
            .arg(&empty)
            .status()
            .unwrap();
        assert!(status.success());
        let mut stream = FfmpegPcmStream::spawn(&empty, 0).unwrap();
        let (finished, failed) = (stream.finished_flag(), stream.failed_flag());
        assert_eq!(stream.by_ref().count(), 0);
        assert!(finished.load(Ordering::SeqCst));
        assert!(failed.load(Ordering::SeqCst));
        // Polling a drained decoder again stays at the end.
        assert_eq!(stream.next(), None);
        assert!(failed.load(Ordering::SeqCst));
    }

    #[test]
    fn dropping_a_stream_reaps_the_decoder() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut stream = FfmpegPcmStream::spawn(&sine_of(dir.path(), 5), 0).unwrap();
        assert!(stream.next().is_some());
        let proc_entry = PathBuf::from(format!("/proc/{}", stream.child.id()));
        assert!(proc_entry.exists());
        drop(stream);
        assert!(!proc_entry.exists(), "ffmpeg must be killed and reaped");
    }

    /// A real backend with a device-less `rodio` player already loaded.
    fn loaded_backend() -> (FfmpegAudioBackend, rodio::queue::SourcesQueueOutput) {
        let (player, output) = rodio::Player::new();
        let mut backend = FfmpegAudioBackend::new();
        backend.duration_ms = 5000;
        backend.loaded = Some(Loaded {
            path: PathBuf::from("/music/a.webm"),
            player,
            offset_ms: 1000,
            samples_read: Arc::new(AtomicU64::new(0)),
            finished: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
            reported: false,
        });
        (backend, output)
    }

    fn player(backend: &FfmpegAudioBackend) -> &rodio::Player {
        &backend.loaded.as_ref().unwrap().player
    }

    #[test]
    fn real_backend_controls_the_loaded_player() {
        let (mut backend, _output) = loaded_backend();
        assert_eq!(backend.duration_ms(), 5000);
        let samples = Arc::clone(&backend.loaded.as_ref().unwrap().samples_read);
        samples.store(88_200, Ordering::Relaxed);
        assert_eq!(backend.position_ms(), 2000);
        backend.pause();
        assert!(backend.paused && player(&backend).is_paused());
        backend.resume();
        assert!(!backend.paused && !player(&backend).is_paused());
        backend.set_volume(50);
        assert!((player(&backend).volume() - linear_volume(50)).abs() < 1e-6);
        backend.set_muted(true);
        assert!(player(&backend).volume().abs() < f32::EPSILON);
        backend.pause();
        backend.stop();
        assert!(backend.loaded.is_none() && !backend.paused);
        assert_eq!(backend.duration_ms(), 0);
        assert_eq!(backend.position_ms(), 0);
    }

    #[test]
    fn real_backend_reports_the_end_once() {
        let (mut backend, _output) = loaded_backend();
        assert!(backend.poll_events().is_empty(), "decoder still running");
        let finished = Arc::clone(&backend.loaded.as_ref().unwrap().finished);
        finished.store(true, Ordering::SeqCst);
        assert_eq!(backend.poll_events(), vec![PlaybackEvent::Finished]);
        assert!(backend.poll_events().is_empty());

        let (mut backend, _output) = loaded_backend();
        let loaded = backend.loaded.as_ref().unwrap();
        loaded.finished.store(true, Ordering::SeqCst);
        loaded.failed.store(true, Ordering::SeqCst);
        assert_eq!(
            backend.poll_events(),
            vec![PlaybackEvent::Failed(
                "Could not decode audio file: /music/a.webm".into()
            )]
        );
        assert!(backend.poll_events().is_empty());
    }
}
