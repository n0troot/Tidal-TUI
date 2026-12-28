//! Streaming audio engine: segments are downloaded, decoded and played as they arrive.
//!
//! One thread owns the decoder and the output device. Decoded samples pass through a lock-free
//! ring buffer to the device callback. Consecutive tracks with the same sample rate share that
//! buffer, which makes the transition gapless.

use crate::{api::Stream, dash::Manifest};
use anyhow::{Context, Result, anyhow};
use cpal::{
    ErrorKind, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    collections::VecDeque,
    io::Read,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};
use symphonia::core::{
    codecs::audio::{AudioDecoder, AudioDecoderOptions},
    errors::Error as SymError,
    formats::{FormatReader, TrackType, probe::Hint},
    io::{MediaSourceStream, ReadOnlySource},
};
use tokio::{sync::mpsc as tmpsc, task::AbortHandle};

/// Identifies one play of one track, so late events can be told apart from current ones.
pub type PlayId = u64;

#[derive(Debug)]
pub enum Event {
    /// This track has become audible.
    Started(PlayId),
    /// Everything queued has finished.
    Finished,
    Failed(PlayId, String),
    /// A queued track was discarded before it started; queue it again if it is still wanted.
    Dropped,
    /// The output device went away; reload at the current position.
    DeviceLost,
}

const SCOPE: usize = 2048;

struct Shared {
    volume: AtomicU32,
    paused: AtomicBool,
    position: AtomicU64,
    sample_rate: AtomicU32,
    device_lost: AtomicBool,
    /// Number of commands sent, so the engine can tell when it should stop waiting.
    sent: AtomicU32,
    /// The most recent mono samples, for the visualiser.
    scope: Mutex<VecDeque<f32>>,
}

type Chunk = Result<Vec<u8>, String>;

/// A track ready to be decoded, with its download running in the background.
pub struct Source {
    id: PlayId,
    rx: tmpsc::Receiver<Chunk>,
    abort: AbortHandle,
    /// Position of the first downloaded sample, in seconds.
    base: f64,
    start: f64,
    gain: f32,
}

impl Source {
    /// Starts downloading from the segment that contains `start`.
    pub fn open(id: PlayId, http: reqwest::Client, stream: &Stream, start: f64) -> Self {
        let Manifest { init_url, segments, duration } = &stream.manifest;
        let start = start.clamp(0.0, (duration - 0.5).max(0.0));
        let first = stream.manifest.segment_at(start);
        let base = segments[first].start;
        let urls: Vec<String> =
            std::iter::once(init_url.clone()).chain(segments[first..].iter().map(|s| s.url.clone())).collect();
        // The bound is how far ahead of playback we download: about 30 seconds.
        let (tx, rx) = tmpsc::channel(8);
        let abort = tokio::spawn(async move {
            for url in urls {
                let chunk = download(&http, &url).await.map_err(|e| format!("{e:#}"));
                let failed = chunk.is_err();
                if tx.send(chunk).await.is_err() || failed {
                    return;
                }
            }
            let _ = tx.send(Ok(Vec::new())).await; // empty chunk = clean end of stream
        })
        .abort_handle();
        Self { id, rx, abort, base, start, gain: stream.gain }
    }
}

async fn download(http: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let mut attempt = 0;
    loop {
        let result = async {
            let res = http.get(url).timeout(Duration::from_secs(30)).send().await?.error_for_status()?;
            res.bytes().await
        }
        .await;
        match result {
            Ok(bytes) => return Ok(bytes.to_vec()),
            // Stream addresses carry signatures, so keep them out of messages.
            Err(e) if attempt >= 3 => return Err(e.without_url()).context("audio download failed"),
            Err(_) => tokio::time::sleep(Duration::from_millis(300 << attempt)).await,
        }
        attempt += 1;
    }
}

/// Presents the downloaded chunks as one continuous byte stream.
struct ChunkReader {
    rx: tmpsc::Receiver<Chunk>,
    chunk: std::io::Cursor<Vec<u8>>,
    done: bool,
    error: Arc<Mutex<Option<String>>>,
}

impl Read for ChunkReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let n = self.chunk.read(buf)?;
            if n > 0 || self.done || buf.is_empty() {
                return Ok(n);
            }
            match self.rx.blocking_recv() {
                Some(Ok(c)) if c.is_empty() => self.done = true,
                Some(Ok(c)) => self.chunk = std::io::Cursor::new(c),
                Some(Err(e)) => {
                    self.done = true;
                    *self.error.lock().unwrap() = Some(e.clone());
                    return Err(std::io::Error::other(e));
                }
                None => {
                    self.done = true;
                    return Err(std::io::Error::other("cancelled"));
                }
            }
        }
    }
}

/// Turns a byte stream into interleaved stereo samples.
struct Decoder {
    format: Box<dyn FormatReader>,
    codec: Box<dyn AudioDecoder>,
    track_id: u32,
    rate: u32,
    /// Frames still to drop, to land exactly on the requested start.
    skip: usize,
    gain: f32,
    scratch: Vec<f32>,
    error: Arc<Mutex<Option<String>>>,
}

impl Decoder {
    fn new(source: Source) -> Result<(Self, PlayId, f64, AbortHandle)> {
        let Source { id, rx, abort, base, start, gain } = source;
        let error = Arc::new(Mutex::new(None));
        let reader = ChunkReader { rx, chunk: Default::default(), done: false, error: error.clone() };
        let built = Self::from_reader(reader, start - base, gain);
        let real_error = error.lock().unwrap().take();
        let mut decoder = built.map_err(|e| real_error.map_or(e, |m| anyhow!(m)))?;
        decoder.error = error;
        Ok((decoder, id, start, abort))
    }

    fn from_reader(reader: impl Read + Send + Sync + 'static, skip_secs: f64, gain: f32) -> Result<Self> {
        let mss = MediaSourceStream::new(Box::new(ReadOnlySource::new(reader)), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("mp4");
        let format = symphonia::default::get_probe()
            .probe(&hint, mss, Default::default(), Default::default())
            .context("unrecognised audio stream")?;
        let track = format.default_track(TrackType::Audio).context("stream has no audio")?;
        let params = track.codec_params.as_ref().and_then(|p| p.audio()).context("unknown audio codec")?;
        let rate = params.sample_rate.context("unknown sample rate")?;
        let codec = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .context("unsupported audio codec")?;
        let track_id = track.id;
        Ok(Self {
            format,
            codec,
            track_id,
            rate,
            skip: (skip_secs.max(0.0) * rate as f64).round() as usize,
            gain,
            scratch: Vec::new(),
            error: Default::default(),
        })
    }

    /// Appends the next block of stereo samples to `out`. Returns `false` at the end.
    fn next(&mut self, out: &mut VecDeque<f32>) -> Result<bool> {
        let packet = match self.format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(false),
            Err(e) => {
                return Err(match self.error.lock().unwrap().take() {
                    Some(m) => anyhow!(m),
                    None => e.into(),
                });
            }
        };
        if packet.track_id != self.track_id {
            return Ok(true);
        }
        let audio = match self.codec.decode(&packet) {
            Ok(a) => a,
            Err(SymError::DecodeError(_)) => return Ok(true), // skip a damaged packet
            Err(e) => return Err(e.into()),
        };
        let channels = audio.num_planes().max(1);
        audio.copy_to_vec_interleaved(&mut self.scratch);
        let frames = self.scratch.len() / channels;
        let drop = self.skip.min(frames);
        self.skip -= drop;
        for f in self.scratch.chunks_exact(channels).skip(drop) {
            out.push_back(f[0] * self.gain);
            out.push_back(f[channels.min(2) - 1] * self.gain);
        }
        Ok(true)
    }
}

struct Output {
    _stream: cpal::Stream,
    ring: rtrb::Producer<f32>,
    played: Arc<AtomicU64>,
    rate: u32,
}

impl Output {
    fn open(rate: u32, shared: &Arc<Shared>) -> Result<Self> {
        let device = cpal::default_host().default_output_device().context("no audio output device")?;
        // Always stereo at the track's own rate; Windows converts to the device format if needed.
        let config = StreamConfig { channels: 2, sample_rate: rate, buffer_size: cpal::BufferSize::Default };
        let (ring, mut consumer) = rtrb::RingBuffer::<f32>::new(rate as usize * 2);
        let played = Arc::new(AtomicU64::new(0));
        let (state, counter, errors) = (shared.clone(), played.clone(), shared.clone());
        let mut level = 0.0f32; // glides towards the target, so pausing and volume never click
        let step = 1.0 / (rate as f32 * 0.02);
        let stream = device.build_output_stream(
            config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let paused = state.paused.load(Relaxed);
                let volume = f32::from_bits(state.volume.load(Relaxed));
                let target = if paused { 0.0 } else { volume * volume }; // roughly perceptual
                let mut scope = state.scope.try_lock().ok();
                let mut frames = 0;
                for frame in data.chunks_exact_mut(2) {
                    level += (target - level).clamp(-step, step);
                    if (paused && level == 0.0) || consumer.slots() < 2 {
                        frame.fill(0.0);
                        continue;
                    }
                    let l = consumer.pop().unwrap_or(0.0);
                    let r = consumer.pop().unwrap_or(0.0);
                    frame[0] = (l * level).clamp(-1.0, 1.0);
                    frame[1] = (r * level).clamp(-1.0, 1.0);
                    frames += 1;
                    if let Some(s) = scope.as_mut() {
                        if s.len() >= SCOPE {
                            s.pop_front();
                        }
                        s.push_back((l + r) * 0.5);
                    }
                }
                counter.fetch_add(frames, Relaxed);
            },
            move |e: cpal::Error| {
                if !matches!(e.kind(), ErrorKind::Xrun | ErrorKind::RealtimeDenied) {
                    errors.device_lost.store(true, Relaxed);
                }
            },
            None,
        )?;
        stream.play()?;
        shared.sample_rate.store(rate, Relaxed);
        Ok(Self { _stream: stream, ring, played, rate })
    }

    fn drained(&self) -> bool {
        self.ring.slots() == self.ring.buffer().capacity()
    }
}

enum Command {
    Load(Source),
    Enqueue(Source),
    ClearNext,
    Stop,
}

/// Handle to the audio thread.
pub struct Player {
    tx: mpsc::Sender<Command>,
    shared: Arc<Shared>,
    downloads: Mutex<Vec<AbortHandle>>,
}

impl Player {
    pub fn spawn(events: tmpsc::UnboundedSender<Event>) -> Self {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            volume: AtomicU32::new(1f32.to_bits()),
            paused: AtomicBool::new(false),
            position: AtomicU64::new(0),
            sample_rate: AtomicU32::new(0),
            device_lost: AtomicBool::new(false),
            sent: AtomicU32::new(0),
            scope: Mutex::new(VecDeque::with_capacity(SCOPE)),
        });
        let engine = Engine { rx, events, shared: shared.clone(), output: None, current: None, next: None, pending: VecDeque::new(), marks: VecDeque::new(), written: 0, clock: None, handled: 0 };
        std::thread::Builder::new().name("audio".into()).spawn(move || engine.run()).expect("can start a thread");
        Self { tx, shared, downloads: Mutex::new(Vec::new()) }
    }

    /// Plays `source` now, replacing everything else.
    pub fn load(&self, source: Source) {
        self.cancel_downloads();
        self.downloads.lock().unwrap().push(source.abort.clone());
        self.shared.paused.store(false, Relaxed);
        self.send(Command::Load(source));
    }

    /// Plays `source` after the current track, without a gap.
    pub fn enqueue(&self, source: Source) {
        self.downloads.lock().unwrap().push(source.abort.clone());
        self.send(Command::Enqueue(source));
    }

    pub fn clear_next(&self) {
        self.send(Command::ClearNext);
    }

    pub fn stop(&self) {
        self.cancel_downloads();
        self.send(Command::Stop);
    }

    fn send(&self, command: Command) {
        self.shared.sent.fetch_add(1, Relaxed);
        let _ = self.tx.send(command);
    }

    /// Aborting downloads also wakes the audio thread if it is waiting for data.
    fn cancel_downloads(&self) {
        for d in self.downloads.lock().unwrap().drain(..) {
            d.abort();
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Relaxed);
    }
    pub fn set_volume(&self, v: f32) {
        self.shared.volume.store(v.clamp(0.0, 1.0).to_bits(), Relaxed);
    }
    pub fn position(&self) -> f64 {
        f64::from_bits(self.shared.position.load(Relaxed))
    }
    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate.load(Relaxed)
    }
    pub fn scope(&self) -> Vec<f32> {
        self.shared.scope.lock().unwrap().iter().copied().collect()
    }
}

struct Current {
    decoder: Decoder,
    id: PlayId,
    abort: AbortHandle,
}

struct Engine {
    rx: mpsc::Receiver<Command>,
    events: tmpsc::UnboundedSender<Event>,
    shared: Arc<Shared>,
    output: Option<Output>,
    current: Option<Current>,
    next: Option<Source>,
    /// Decoded samples that did not fit in the ring buffer yet.
    pending: VecDeque<f32>,
    /// (output frame at which a track becomes audible, its id, its start in seconds)
    marks: VecDeque<(u64, PlayId, f64)>,
    /// Frames handed to the current output so far.
    written: u64,
    /// The audible track: (output frame it began at, its start in seconds)
    clock: Option<(u64, f64)>,
    handled: u32,
}

impl Engine {
    fn run(mut self) {
        loop {
            let busy = self.current.is_some() && self.pending.is_empty();
            let command = if busy { self.rx.try_recv().ok() } else { self.rx.recv_timeout(Duration::from_millis(8)).ok() };
            if command.is_some() {
                self.handled = self.handled.wrapping_add(1);
            }
            match command {
                Some(Command::Load(s)) => {
                    self.reset();
                    self.begin(s);
                }
                Some(Command::Enqueue(s)) => {
                    if let Some(old) = self.next.replace(s) {
                        old.abort.abort();
                    }
                }
                Some(Command::ClearNext) => {
                    if let Some(old) = self.next.take() {
                        old.abort.abort();
                    }
                }
                Some(Command::Stop) => self.reset(),
                None => {}
            }
            if Arc::strong_count(&self.shared) == 1 && self.output.is_none() {
                return; // the app is gone
            }
            if self.shared.device_lost.swap(false, Relaxed) && self.output.is_some() {
                self.reset();
                let _ = self.events.send(Event::DeviceLost);
            }
            self.decode();
            self.flush();
            self.track_clock();
            self.advance();
        }
    }

    fn reset(&mut self) {
        for abort in [self.current.take().map(|c| c.abort), self.next.take().map(|n| n.abort)].into_iter().flatten() {
            abort.abort();
        }
        self.output = None;
        self.pending.clear();
        self.marks.clear();
        self.written = 0;
        self.clock = None;
    }

    /// Opens a track. It becomes audible once everything already written has played.
    fn begin(&mut self, source: Source) {
        let id = source.id;
        let start = source.start;
        if self.output.is_none() {
            self.shared.position.store(start.to_bits(), Relaxed);
        }
        let abort = source.abort.clone();
        let result = Decoder::new(source).and_then(|(decoder, id, start, abort)| {
            if self.output.as_ref().is_none_or(|o| o.rate != decoder.rate) {
                self.output = Some(Output::open(decoder.rate, &self.shared)?);
                self.written = 0;
                self.clock = None;
            }
            self.marks.push_back((self.written, id, start));
            self.current = Some(Current { decoder, id, abort });
            Ok(())
        });
        if let Err(e) = result {
            // An aborted download is a deliberate skip, not a failure.
            let cancelled = abort.is_finished() && e.to_string().contains("cancelled");
            abort.abort();
            if !cancelled {
                let _ = self.events.send(Event::Failed(id, format!("{e:#}")));
            }
        }
    }

    fn decode(&mut self) {
        if !self.pending.is_empty() {
            return;
        }
        let Some(current) = &mut self.current else { return };
        // Malformed audio must not be able to take the whole audio thread down.
        let pending = &mut self.pending;
        let decoded = catch_unwind(AssertUnwindSafe(|| current.decoder.next(pending)))
            .unwrap_or_else(|_| Err(anyhow!("the audio decoder crashed on this track")));
        match decoded {
            Ok(true) => {}
            Ok(false) => self.current = None,
            Err(e) => {
                let (id, message) = (current.id, format!("{e:#}"));
                self.current = None;
                if !message.contains("cancelled") {
                    let _ = self.events.send(Event::Failed(id, message));
                }
            }
        }
    }

    fn flush(&mut self) {
        let Some(out) = &mut self.output else { return };
        let n = out.ring.slots().min(self.pending.len()) & !1;
        for s in self.pending.drain(..n) {
            let _ = out.ring.push(s);
        }
        self.written += n as u64 / 2;
    }

    fn track_clock(&mut self) {
        let Some(out) = &self.output else { return };
        let played = out.played.load(Relaxed);
        while let Some(&(frame, id, start)) = self.marks.front() {
            if played < frame || (played == frame && self.written == frame) {
                break;
            }
            self.marks.pop_front();
            self.clock = Some((frame, start));
            let _ = self.events.send(Event::Started(id));
        }
        if let Some((frame, start)) = self.clock {
            let position = start + played.saturating_sub(frame) as f64 / out.rate as f64;
            self.shared.position.store(position.to_bits(), Relaxed);
        }
    }

    /// When the current track is fully decoded, moves on to the next or finishes.
    fn advance(&mut self) {
        if self.current.is_some() || !self.pending.is_empty() || self.output.is_none() {
            return;
        }
        let drained = self.output.as_ref().is_some_and(Output::drained);
        if let Some(next) = self.next.take() {
            // The rate is only known after opening, so probe first. A different rate needs a new
            // output, which must wait until the old one has played out.
            let id = next.id;
            match Decoder::new(next) {
                Ok((decoder, id, start, abort)) => {
                    let same = self.output.as_ref().is_some_and(|o| o.rate == decoder.rate);
                    if !same {
                        if !self.wait_until_drained() {
                            // A newer command takes priority; keep the track only if it still applies.
                            abort.abort();
                            let _ = self.events.send(Event::Dropped);
                            return;
                        }
                        match Output::open(decoder.rate, &self.shared) {
                            Ok(o) => self.output = Some(o),
                            Err(e) => {
                                let _ = self.events.send(Event::Failed(id, format!("{e:#}")));
                                return;
                            }
                        }
                        self.written = 0;
                        self.clock = None;
                    }
                    self.marks.push_back((self.written, id, start));
                    self.current = Some(Current { decoder, id, abort });
                }
                Err(e) if e.to_string().contains("cancelled") => {}
                Err(e) => {
                    let _ = self.events.send(Event::Failed(id, format!("{e:#}")));
                }
            }
        } else if drained {
            self.reset();
            let _ = self.events.send(Event::Finished);
        }
    }

    /// Lets the old output play out. Returns `false` if a new command or a lost device cut it short.
    fn wait_until_drained(&mut self) -> bool {
        while self.output.as_ref().is_some_and(|o| !o.drained()) {
            if self.shared.device_lost.load(Relaxed) || self.shared.sent.load(Relaxed) != self.handled {
                return false;
            }
            self.track_clock();
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Process;

    /// Builds a fragmented MP4 of a 440 Hz tone. `None` if ffmpeg isn't installed.
    fn tone(codec: &[&str], rate: u32, secs: u32) -> Option<Vec<u8>> {
        let out = Process::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg(format!("sine=frequency=440:sample_rate={rate}:duration={secs}"))
            .args(["-ac", "2"])
            .args(codec)
            .args(["-movflags", "frag_keyframe+empty_moov+default_base_moof", "-frag_duration", "1000000", "-f", "mp4", "-"])
            .output()
            .ok()?;
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        Some(out.stdout)
    }

    fn decode_all(bytes: Vec<u8>, skip: f64) -> (u32, Vec<f32>) {
        let mut d = Decoder::from_reader(std::io::Cursor::new(bytes), skip, 1.0).unwrap();
        let mut out = VecDeque::new();
        while d.next(&mut out).unwrap() {}
        (d.rate, out.into())
    }

    /// Estimates frequency from upward zero crossings on the left channel.
    fn frequency(samples: &[f32], rate: u32) -> f32 {
        let left: Vec<f32> = samples.iter().step_by(2).copied().collect();
        let crossings = left.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        crossings as f32 * rate as f32 / left.len() as f32
    }

    #[test]
    fn decodes_streamed_flac_exactly() {
        // 16-bit CD quality and 24-bit hi-res, the two kinds Tidal serves.
        for (rate, fmt, bits) in [(44100, "s16", "16"), (96000, "s32", "24")] {
            let codec = ["-c:a", "flac", "-sample_fmt", fmt, "-bits_per_raw_sample", bits, "-strict", "-2"];
            let Some(b) = tone(&codec, rate, 3) else { return };
            let (r, s) = decode_all(b, 0.0);
            assert_eq!(r, rate);
            assert_eq!(s.len(), rate as usize * 3 * 2);
            assert!((frequency(&s, rate) - 440.0).abs() < 2.0);
        }
    }

    #[test]
    fn decodes_streamed_aac() {
        let Some(b) = tone(&["-c:a", "aac"], 44100, 3) else { return };
        let (rate, s) = decode_all(b, 0.0);
        // Measure the steady middle: AAC adds a silent lead-in and quiet noise at both ends.
        let second = rate as usize * 2;
        assert!((frequency(&s[second / 2..second * 5 / 2], rate) - 440.0).abs() < 2.0);
    }

    #[test]
    fn skips_to_the_exact_frame() {
        let Some(b) = tone(&["-c:a", "flac", "-strict", "-2"], 44100, 3) else { return };
        let (_, all) = decode_all(b.clone(), 0.0);
        let (_, tail) = decode_all(b, 1.25);
        assert_eq!(tail[..], all[(1.25 * 44100.0) as usize * 2..]);
    }

    fn source(id: PlayId, bytes: Vec<u8>) -> Source {
        let (tx, rx) = tmpsc::channel(2);
        tx.try_send(Ok(bytes)).unwrap();
        tx.try_send(Ok(Vec::new())).unwrap();
        // Stays alive like a real download, so aborting it is observable.
        let abort = tokio::spawn(async move { tx.closed().await }).abort_handle();
        Source { id, rx, abort, base: 0.0, start: 0.0, gain: 1.0 }
    }

    async fn next(events: &mut tmpsc::UnboundedReceiver<Event>) -> Event {
        tokio::time::timeout(Duration::from_secs(6), events.recv()).await.expect("engine went quiet").unwrap()
    }

    /// Needs a sound device, so it only runs on request: cargo test -- --ignored
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn plays_through_the_real_device() {
        let flac = |rate| tone(&["-c:a", "flac", "-strict", "-2"], rate, 2).unwrap();
        let (cd, hires) = (flac(44100), flac(96000));
        let (tx, mut events) = tmpsc::unbounded_channel();
        let player = Player::spawn(tx);
        player.set_volume(0.0);

        // Same rate: gapless. Different rate: reopens the device.
        player.load(source(1, cd.clone()));
        player.enqueue(source(2, cd.clone()));
        assert!(matches!(next(&mut events).await, Event::Started(1)));
        let began = std::time::Instant::now();
        assert!(matches!(next(&mut events).await, Event::Started(2)));
        let gap = began.elapsed().as_secs_f64() - 2.0;
        assert!(gap.abs() < 0.15, "transition was off by {gap:.3}s");
        player.enqueue(source(3, hires.clone()));
        assert!(matches!(next(&mut events).await, Event::Started(3)));
        assert_eq!(player.sample_rate(), 96000);
        assert!(matches!(next(&mut events).await, Event::Finished));

        // Pausing holds the position.
        player.load(source(4, cd.clone()));
        assert!(matches!(next(&mut events).await, Event::Started(4)));
        tokio::time::sleep(Duration::from_millis(400)).await;
        player.set_paused(true);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let held = player.position();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(held > 0.1 && (player.position() - held).abs() < 0.001);

        // Stopping while paused with a different-rate track queued must not hang.
        player.enqueue(source(5, hires));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        player.stop();
        player.load(source(6, cd));
        while !matches!(next(&mut events).await, Event::Started(6)) {}
    }
}
