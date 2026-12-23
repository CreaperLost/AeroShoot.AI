//! WASAPI microphone and system-audio (loopback) recording into WAV segments.
//!
//! Windows converts every device to 48 kHz 16-bit PCM for us (mono mic,
//! stereo system audio). Packets carry performance-counter positions, which
//! place them on the session timeline. Loopback capture delivers nothing
//! while the system is silent, so its track is padded with silence to stay
//! continuous; the mic pads only real gaps between packets.
use super::clock::RecordingClock;
use super::performance::CaptureThreadPriority;
use super::track::{
    job, next_command, Job, Publisher, Reply, TrackCommand, TrackContext, SEGMENT_TARGET_US,
};
use super::wav::{WavSegment, SAMPLE_RATE};
use crate::capture::windows::ComApartment;
use ::windows::core::HSTRING;
use ::windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use ::windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// A later packet may still fill this much of the recent past, so idle
/// loopback silence is only committed behind it.
const LOOPBACK_LATENCY_US: u64 = 100_000;
/// Packet timing jitter tolerated before a gap is filled or overlap trimmed.
const GAP_TOLERANCE_US: u64 = 20_000;
const REOPEN_INTERVAL: Duration = Duration::from_millis(500);
/// Every full segment is exactly this long, so the next starts where it ends.
const SEGMENT_FRAMES: u64 = SEGMENT_TARGET_US / 1_000_000 * SAMPLE_RATE as u64;
/// Average distance between the sound and its place in the file that is left
/// alone. Beyond it, packets are stretched or squeezed by one frame at a time.
const DRIFT_TOLERANCE_US: f64 = 2_000.0;
/// Weight of one packet in that average: about a second of 10 ms packets.
const DRIFT_SMOOTHING: f64 = 0.01;

pub enum AudioSource {
    Microphone { endpoint_id: String, gain_db: f32 },
    SystemLoopback,
}

impl AudioSource {
    fn channels(&self) -> u16 {
        match self {
            Self::Microphone { .. } => 1,
            Self::SystemLoopback => 2,
        }
    }

    fn is_loopback(&self) -> bool {
        matches!(self, Self::SystemLoopback)
    }
}

/// Open the device, then record on a dedicated thread. Returns once the
/// device is capturing, or with the reason it could not be opened.
pub fn spawn(
    context: TrackContext,
    source: AudioSource,
    clock: RecordingClock,
    commands: Receiver<TrackCommand>,
) -> Result<JoinHandle<()>, String> {
    let (ready_tx, ready_rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name(format!("aeroshoot-{}", context.track_id))
        .spawn(move || {
            let com = match ComApartment::enter() {
                Ok(com) => com,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            let _priority = CaptureThreadPriority::raise();
            let stream = match Stream::open(&source) {
                Ok(stream) => stream,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            let recorder = match AudioRecorder::new(context, source, clock) {
                Ok(recorder) => recorder,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(()));
            recorder.run(stream, &commands);
            drop(com);
        })
        .map_err(|e| format!("Could not start the audio thread: {e}"))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(thread),
        Ok(Err(error)) => {
            let _ = thread.join();
            Err(error)
        }
        Err(_) => {
            let _ = thread.join();
            Err("The audio thread exited during startup".into())
        }
    }
}

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

impl Stream {
    fn open(source: &AudioSource) -> Result<Self, String> {
        let describe = |e: ::windows::core::Error| match source {
            AudioSource::Microphone { .. } => format!("Could not open the microphone: {e}"),
            AudioSource::SystemLoopback => format!("Could not capture system audio: {e}"),
        };
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(describe)?;
            let device = match source {
                AudioSource::Microphone { endpoint_id, .. } => {
                    enumerator.GetDevice(&HSTRING::from(endpoint_id.as_str()))
                }
                AudioSource::SystemLoopback => {
                    enumerator.GetDefaultAudioEndpoint(eRender, eConsole)
                }
            }
            .map_err(describe)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(describe)?;
            let channels = source.channels();
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: channels,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * u32::from(channels) * 2,
                nBlockAlign: channels * 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if source.is_loopback() {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            // 200 ms of device buffering; polled every 10 ms.
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)
                .map_err(describe)?;
            let capture: IAudioCaptureClient = client.GetService().map_err(describe)?;
            client.Start().map_err(describe)?;
            Ok(Self { client, capture })
        }
    }

    /// Drain every packet the device has ready: (QPC time in hns, samples).
    fn read_packets(&self, channels: u16) -> ::windows::core::Result<Vec<(u64, Vec<i16>, bool)>> {
        let mut packets = Vec::new();
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                let mut qpc = 0u64;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                let count = frames as usize * usize::from(channels);
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let samples = if silent || data.is_null() {
                    vec![0i16; count]
                } else {
                    std::slice::from_raw_parts(data as *const i16, count).to_vec()
                };
                self.capture.ReleaseBuffer(frames)?;
                let discontinuity = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
                packets.push((qpc, samples, discontinuity));
            }
        }
        Ok(packets)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

struct OpenSegment {
    wav: WavSegment,
    anchor_us: u64,
}

impl OpenSegment {
    fn end_us(&self) -> u64 {
        self.anchor_us + self.wav.duration_us()
    }
}

struct AudioRecorder {
    context: TrackContext,
    source: AudioSource,
    clock: RecordingClock,
    channels: u16,
    gain: f32,
    segment: Option<OpenSegment>,
    /// End of the segment that just filled up: where the next one starts.
    continues_at: Option<u64>,
    /// Loopback only: since when there has been neither sound nor a segment.
    idle_since: Option<u64>,
    /// How much later than its place in the file the sound was captured (us,
    /// averaged). The device's 48 kHz is not exactly the clock's.
    drift_us: f64,
    next_index: u32,
    publisher: Publisher,
}

impl AudioRecorder {
    fn new(
        context: TrackContext,
        source: AudioSource,
        clock: RecordingClock,
    ) -> Result<Self, String> {
        let gain = match &source {
            AudioSource::Microphone { gain_db, .. } => {
                10f32.powf(gain_db.clamp(-24.0, 24.0) / 20.0)
            }
            AudioSource::SystemLoopback => 1.0,
        };
        Ok(Self {
            channels: source.channels(),
            publisher: Publisher::start(&context)?,
            context,
            source,
            clock,
            gain,
            segment: None,
            continues_at: None,
            idle_since: None,
            drift_us: 0.0,
            next_index: 0,
        })
    }

    fn run(mut self, stream: Stream, commands: &Receiver<TrackCommand>) {
        let mut stream = Some(stream);
        let mut last_reopen = Instant::now();
        loop {
            match next_command(commands) {
                Some(TrackCommand::Stop) => {
                    if let Err(error) = self.close_segment(None) {
                        self.context.fail(error);
                    }
                    self.publisher.finish();
                    return;
                }
                Some(TrackCommand::Finalize(reply)) => {
                    let _ = self.close_segment(Some(reply));
                }
                None => {}
            }

            if stream.is_none() && last_reopen.elapsed() >= REOPEN_INTERVAL {
                last_reopen = Instant::now();
                stream = Stream::open(&self.source).ok();
            }
            if let Some(active) = &stream {
                match active.read_packets(self.channels) {
                    Ok(packets) => {
                        for (qpc, samples, discontinuity) in packets {
                            if let Err(error) = self.handle_packet(qpc, samples, discontinuity) {
                                return self.fail_and_wait(error, commands);
                            }
                        }
                    }
                    // The default output device changed or went away: keep the
                    // track continuous with silence and follow the new device.
                    Err(_) if self.source.is_loopback() => {
                        stream = None;
                        self.context.stats.gaps.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => {
                        return self.fail_and_wait(
                            format!("Microphone capture stopped: {error}"),
                            commands,
                        );
                    }
                }
            }
            if self.source.is_loopback() {
                if let Err(error) = self.pad_idle_loopback() {
                    return self.fail_and_wait(error, commands);
                }
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// After a fatal error, keep answering the session so Pause and Stop
    /// report the failure instead of hanging.
    fn fail_and_wait(mut self, error: String, commands: &Receiver<TrackCommand>) {
        self.context.fail(error.clone());
        // Keep whatever was captured; the discarded tail is covered by the error.
        let _ = self.close_segment(None);
        self.publisher.finish();
        while let Ok(command) = commands.recv() {
            match command {
                TrackCommand::Stop => return,
                TrackCommand::Finalize(reply) => {
                    let _ = reply.send(Err(error.clone()));
                }
            }
        }
    }

    fn handle_packet(
        &mut self,
        qpc_hns: u64,
        mut samples: Vec<i16>,
        discontinuity: bool,
    ) -> Result<(), String> {
        let channels = usize::from(self.channels);
        self.context.stats.record_sample();
        if self.gain != 1.0 {
            for sample in &mut samples {
                *sample = (f32::from(*sample) * self.gain).clamp(-32768.0, 32767.0) as i16;
            }
        }
        let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        self.context.stats.set_peak_db(peak_dbfs(peak));

        if self.context.is_paused() {
            return Ok(());
        }
        // Drop the part of the packet that precedes recording time zero.
        let frames = (samples.len() / channels) as u64;
        let start_hns = self.clock.start_hns();
        let mut packet_hns = qpc_hns;
        if packet_hns < start_hns {
            let early = frames_for_us((start_hns - packet_hns) / 10).min(frames);
            samples.drain(..early as usize * channels);
            packet_hns = start_hns;
        }
        if samples.is_empty() {
            return Ok(());
        }
        let Some(packet_us) = self.clock.session_us(packet_hns) else {
            return Ok(());
        };

        let expected_us = self.open_segment(packet_us)?.end_us();
        if packet_us > expected_us + GAP_TOLERANCE_US {
            self.append_silence(frames_for_us(packet_us - expected_us))?;
            self.drift_us = 0.0;
            if !self.source.is_loopback() || discontinuity {
                self.context.stats.gaps.fetch_add(1, Ordering::Relaxed);
            }
        } else if packet_us + GAP_TOLERANCE_US < expected_us {
            // Already covered (by loopback silence padding): keep only the tail.
            let overlap =
                frames_for_us(expected_us - packet_us).min((samples.len() / channels) as u64);
            samples.drain(..overlap as usize * channels);
            self.drift_us = 0.0;
        } else {
            let error_us = packet_us as f64 - expected_us as f64;
            self.drift_us += (error_us - self.drift_us) * DRIFT_SMOOTHING;
            if self.drift_us.abs() > DRIFT_TOLERANCE_US {
                let late = self.drift_us > 0.0;
                samples = resize_by_one(&samples, channels, late);
                self.drift_us -= self.drift_us.signum() * 1_000_000.0 / f64::from(SAMPLE_RATE);
            }
        }
        self.append(&samples)
    }

    /// Write samples, going on in a new segment wherever one fills up.
    fn append(&mut self, mut samples: &[i16]) -> Result<(), String> {
        let (track_id, channels) = (self.context.track_id, usize::from(self.channels));
        while !samples.is_empty() {
            let wav = &mut self.current_segment()?.wav;
            let room = (SEGMENT_FRAMES - wav.frames()) as usize * channels;
            let (now, later) = samples.split_at(room.min(samples.len()));
            wav.write(now).map_err(|e| write_error(track_id, e))?;
            samples = later;
            self.rotate_if_full()?;
        }
        Ok(())
    }

    /// [`Self::append`] for silence.
    fn append_silence(&mut self, mut frames: u64) -> Result<(), String> {
        let track_id = self.context.track_id;
        while frames > 0 {
            let wav = &mut self.current_segment()?.wav;
            let now = frames.min(SEGMENT_FRAMES - wav.frames());
            wav.write_silence(now)
                .map_err(|e| write_error(track_id, e))?;
            frames -= now;
            self.rotate_if_full()?;
        }
        Ok(())
    }

    /// The open segment, or the one that continues the segment just filled.
    fn current_segment(&mut self) -> Result<&mut OpenSegment, String> {
        let anchor_us = self.continues_at.unwrap_or(0);
        debug_assert!(self.segment.is_some() || self.continues_at.is_some());
        self.open_segment(anchor_us)
    }

    /// Publish a full segment as it is. The sound that follows is still on its
    /// way from the device, so nothing is padded here.
    fn rotate_if_full(&mut self) -> Result<(), String> {
        let end_us = match &self.segment {
            Some(segment) if segment.wav.frames() >= SEGMENT_FRAMES => segment.end_us(),
            _ => return Ok(()),
        };
        let full = self.take_segment();
        self.continues_at = Some(end_us);
        self.publisher.close(Ok(full), None)
    }

    /// Loopback only: commit silence up to `now - latency` when no packets
    /// arrived, so a silent system still yields a continuous track.
    fn pad_idle_loopback(&mut self) -> Result<(), String> {
        if self.context.is_paused() {
            return Ok(());
        }
        let Some(now_us) = self.clock.started_ago_us() else {
            return Ok(());
        };
        let until_us = now_us.saturating_sub(LOOPBACK_LATENCY_US);
        if self.segment.is_none() && self.continues_at.is_none() {
            // Sound from this moment may still arrive and knows its own start.
            let idle_since = *self.idle_since.get_or_insert(now_us);
            if until_us < idle_since {
                return Ok(());
            }
            self.open_segment(idle_since)?;
        }
        self.pad_until(until_us)
    }

    /// Extend the track with silence up to session time `until_us`.
    fn pad_until(&mut self, until_us: u64) -> Result<(), String> {
        let end_us = self.segment.as_ref().map(OpenSegment::end_us);
        match end_us.or(self.continues_at) {
            Some(end_us) if until_us > end_us => {
                self.append_silence(frames_for_us(until_us - end_us))
            }
            _ => Ok(()),
        }
    }

    /// The open segment. A new one starts at the end of the segment before it,
    /// or at `anchor_us` when there is none to continue.
    fn open_segment(&mut self, anchor_us: u64) -> Result<&mut OpenSegment, String> {
        if self.segment.is_none() {
            let path = self.context.segment_path(self.next_index);
            let wav = WavSegment::create(&path, self.channels)
                .map_err(|e| write_error(self.context.track_id, e))?;
            let anchor_us = match self.continues_at.take() {
                Some(end_us) => end_us,
                None => {
                    self.drift_us = 0.0;
                    anchor_us
                }
            };
            self.idle_since = None;
            self.segment = Some(OpenSegment { wav, anchor_us });
        }
        Ok(self.segment.as_mut().expect("segment is open"))
    }

    /// End the track for a pause or stop and hand its last segment to the
    /// publisher; `reply` hears once it is committed. Loopback is first padded
    /// to now, which on Pause is the moment recording paused.
    fn close_segment(&mut self, reply: Option<Reply>) -> Result<(), String> {
        let closed = self.take_closed();
        self.publisher.close(closed, reply)
    }

    fn take_closed(&mut self) -> Result<Option<Job>, String> {
        if self.source.is_loopback() {
            if let Some(now_us) = self.clock.started_ago_us() {
                self.pad_until(now_us)?;
            }
        }
        // What follows a pause does not continue what came before it.
        self.continues_at = None;
        self.idle_since = None;
        Ok(self.take_segment())
    }

    fn take_segment(&mut self) -> Option<Job> {
        let segment = self.segment.take()?;
        if segment.wav.frames() == 0 {
            let _ = std::fs::remove_file(segment.wav.path());
            return None;
        }
        let index = self.next_index;
        self.next_index += 1;
        let context = self.context.clone();
        Some(job(move || {
            let path = segment
                .wav
                .finish()
                .map_err(|e| write_error(context.track_id, e))?;
            context.publish(index, segment.anchor_us, &path)
        }))
    }
}

fn write_error(track_id: &str, error: std::io::Error) -> String {
    format!("Could not write the {track_id} audio segment: {error}")
}

fn frames_for_us(us: u64) -> u64 {
    us * u64::from(SAMPLE_RATE) / 1_000_000
}

/// The same sound one frame longer or shorter, interpolated so there is no
/// click. On a 10 ms packet that is a 0.2% change of pitch.
fn resize_by_one(samples: &[i16], channels: usize, longer: bool) -> Vec<i16> {
    let frames = samples.len() / channels;
    if frames < 3 {
        return samples.to_vec();
    }
    let resized = if longer { frames + 1 } else { frames - 1 };
    let step = (frames - 1) as f64 / (resized - 1) as f64;
    let mut output = Vec::with_capacity(resized * channels);
    for frame in 0..resized {
        let at = frame as f64 * step;
        let left = (at as usize).min(frames - 2);
        let weight = at - left as f64;
        for channel in 0..channels {
            let a = f64::from(samples[left * channels + channel]);
            let b = f64::from(samples[(left + 1) * channels + channel]);
            output.push((a + (b - a) * weight).round() as i16);
        }
    }
    output
}

fn peak_dbfs(peak: u16) -> f64 {
    if peak == 0 {
        -160.0
    } else {
        (20.0 * (f64::from(peak) / 32_768.0).log10()).max(-160.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_levels_are_dbfs() {
        assert_eq!(peak_dbfs(0), -160.0);
        assert!((peak_dbfs(32_767) - 0.0).abs() < 0.01);
        assert!((peak_dbfs(16_384) + 6.02).abs() < 0.01);
    }

    #[test]
    fn frame_counts_follow_48k() {
        assert_eq!(frames_for_us(1_000_000), 48_000);
        assert_eq!(frames_for_us(10_000), 480);
    }

    /// A system-audio recorder whose recording began `ago_us` ago. There is no
    /// session, so its closed segments stay behind as `.tmp` files.
    fn loopback(dir: &std::path::Path, ago_us: u64) -> AudioRecorder {
        let context = TrackContext {
            track_id: "system",
            track_type: crate::project::manifest::TrackType::SystemAudio,
            project_path: dir.to_path_buf(),
            stats: super::super::track::TrackStats::new(),
            paused: Default::default(),
        };
        let clock = RecordingClock::started_ago(ago_us);
        AudioRecorder::new(context, AudioSource::SystemLoopback, clock).unwrap()
    }

    /// Feed `count` 10 ms packets of a constant level, `spacing_us` apart.
    fn feed(recorder: &mut AudioRecorder, from_us: u64, count: u64, spacing_us: f64) {
        for packet in 0..count {
            let at_us = from_us + (packet as f64 * spacing_us) as u64;
            let qpc = recorder.clock.start_hns() + at_us * 10;
            recorder
                .handle_packet(qpc, vec![1_000; 960], false)
                .unwrap();
        }
    }

    fn samples(dir: &std::path::Path, number: u32) -> Vec<i16> {
        let path = dir.join(format!("media/system/{number:06}.wav.tmp"));
        std::fs::read(path).unwrap()[44..]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect()
    }

    #[test]
    fn sound_runs_through_a_segment_boundary_without_silence() {
        // The poll after the boundary comes 60 ms after the sound's own time,
        // or 160 ms before it: some outputs stamp sound that far ahead.
        for poll_us in [55_063_000, 54_843_000] {
            let dir = tempfile::tempdir().unwrap();
            let mut recorder = loopback(dir.path(), 56_000_000);
            feed(&mut recorder, 3_000, 5_500, 10_000.0);
            // Set here because feeding takes real time.
            recorder.clock = RecordingClock::started_ago(poll_us);
            recorder.pad_idle_loopback().unwrap();
            feed(&mut recorder, 55_003_000, 10, 10_000.0);
            let second = recorder.segment.as_ref().unwrap();
            assert_eq!(second.anchor_us, 55_003_000);
            assert_eq!(second.wav.frames(), 4_800);
            recorder.publisher.finish();

            let first = samples(dir.path(), 1);
            assert_eq!(first.len() as u64, SEGMENT_FRAMES * 2);
            assert!(first.iter().all(|&s| s == 1_000));
        }
    }

    #[test]
    fn a_packet_across_the_boundary_is_split() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = loopback(dir.path(), 0);
        recorder.open_segment(0).unwrap();
        recorder.append_silence(SEGMENT_FRAMES - 100).unwrap();
        feed(&mut recorder, 54_997_916, 1, 0.0);
        let second = recorder.segment.as_ref().unwrap();
        assert_eq!(second.anchor_us, 55_000_000);
        assert_eq!(second.wav.frames(), 380);
        recorder.publisher.finish();
        let first = samples(dir.path(), 1);
        assert_eq!(first.len() as u64, SEGMENT_FRAMES * 2);
        assert_eq!(first[first.len() - 201..][..2], [0, 1_000]);
    }

    #[test]
    fn long_silence_fills_whole_segments() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = loopback(dir.path(), 120_000_000);
        recorder.idle_since = Some(0);
        recorder.pad_idle_loopback().unwrap();
        let third = recorder.segment.as_ref().unwrap();
        assert_eq!((recorder.next_index, third.anchor_us), (2, 110_000_000));
    }

    #[test]
    fn a_pause_is_not_bridged() {
        let dir = tempfile::tempdir().unwrap();
        let mut recorder = loopback(dir.path(), 0);
        feed(&mut recorder, 0, 100, 10_000.0);
        recorder.close_segment(None).unwrap();
        feed(&mut recorder, 5_000_000, 1, 0.0);
        assert_eq!(recorder.segment.as_ref().unwrap().anchor_us, 5_000_000);
    }

    #[test]
    fn a_device_clock_that_drifts_is_followed_without_holes() {
        for spacing_us in [9_998.0, 10_002.0] {
            let dir = tempfile::tempdir().unwrap();
            let mut recorder = loopback(dir.path(), 0);
            // Two minutes, 200 ppm off: 24 ms without correction.
            feed(&mut recorder, 0, 12_000, spacing_us);
            let sound_us = 12_000.0 * spacing_us;
            let end_us = recorder.segment.as_ref().unwrap().end_us() as f64;
            assert!((end_us - sound_us).abs() < 3_000.0, "{end_us} {sound_us}");
            recorder.publisher.finish();
            assert!(samples(dir.path(), 1).iter().all(|&s| s == 1_000));
        }
    }

    #[test]
    fn resizing_keeps_both_ends_and_channels() {
        let samples = [0, 100, 10, 110, 20, 120, 30, 130];
        let longer = resize_by_one(&samples, 2, true);
        assert_eq!(longer, [0, 100, 8, 108, 15, 115, 23, 123, 30, 130]);
        assert_eq!(
            resize_by_one(&samples, 2, false),
            [0, 100, 15, 115, 30, 130]
        );
    }
}

/// Linear multiplier for a mic gain in dB, within the slider's +/-24 dB range.
pub fn linear_gain(gain_db: f32) -> f32 {
    10f32.powf(gain_db.clamp(-24.0, 24.0) / 20.0)
}

/// Level meter for the live preview: opens the device on its own thread and
/// keeps `peak_db` (an `f64` stored as bits, NaN until the first packet)
/// current until `stop` is set. `gain` is the linear meter gain as `f32`
/// bits, re-read on every pass so the slider can change it live. Returns
/// once the device is capturing.
pub fn spawn_meter(
    source: AudioSource,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    peak_db: std::sync::Arc<std::sync::atomic::AtomicU64>,
    gain: std::sync::Arc<std::sync::atomic::AtomicU32>,
) -> Result<JoinHandle<()>, String> {
    let (ready_tx, ready_rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("aeroshoot-meter".into())
        .spawn(move || {
            let _com = match ComApartment::enter() {
                Ok(com) => com,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            let stream = match Stream::open(&source) {
                Ok(stream) => stream,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(()));
            let mut quiet_since = Instant::now();
            while !stop.load(Ordering::SeqCst) {
                let gain = f32::from_bits(gain.load(Ordering::Relaxed));
                let packets = stream.read_packets(source.channels()).unwrap_or_default();
                let peak = packets
                    .iter()
                    .flat_map(|(_, samples, _)| samples.iter())
                    .map(|&s| ((f32::from(s) * gain).abs().min(32767.0)) as u16)
                    .max();
                match peak {
                    Some(peak) => {
                        peak_db.store(peak_dbfs(peak).to_bits(), Ordering::Relaxed);
                        quiet_since = Instant::now();
                    }
                    // Loopback delivers nothing while the system is silent.
                    None if quiet_since.elapsed() > Duration::from_millis(300) => {
                        peak_db.store((-160.0f64).to_bits(), Ordering::Relaxed);
                    }
                    None => {}
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        })
        .map_err(|e| format!("Could not start the level meter: {e}"))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(thread),
        Ok(Err(error)) => {
            let _ = thread.join();
            Err(error)
        }
        Err(_) => Err("The level meter exited during startup".into()),
    }
}
