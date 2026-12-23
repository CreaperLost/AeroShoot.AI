//! Screen and window recording: Windows Graphics Capture frames are scaled
//! and converted on the GPU and encoded as H.264 MP4 segments.
//!
//! Capture only delivers a frame when the picture changes, so output is paced
//! at a constant frame rate that repeats the latest picture. Every tick is a
//! recorded sample, which also keeps static screens from looking stalled.
//!
//! Ticks are encoded a little after their time, from frames queued with the
//! time they were on screen. A recorder held up by a game that fills the GPU
//! therefore catches up afterwards instead of leaving holes in the video.
use super::clock::{now_hns, tick_at_or_after, tick_hns, RecordingClock, HNS_PER_SECOND};
use super::encoder::{SharedDeviceManager, VideoFormat};
use super::frames;
use super::gpu::{self, Converter, Gpu};
use super::performance::CaptureThreadPriority;
use super::screen_capture::{Keep, Pacing, Pick, ScreenCapture, ScreenTarget};
use super::track::{next_command, TrackCommand, TrackContext};
use super::video_track::VideoSegments;
use crate::capture::windows::ComApartment;
use ::windows::Win32::Graphics::Direct3D11::{ID3D11Texture2D, D3D11_TEXTURE2D_DESC};
use ::windows::Win32::Media::MediaFoundation::{
    MFShutdown, MFStartup, MFSTARTUP_NOSOCKET, MF_VERSION,
};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The live preview only monitors a recording; 15 fps is enough.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(66);

/// How long after its time a tick is encoded. Frames reach us late and
/// unevenly when a game keeps the GPU full or generates frames.
const DELIVERY_DELAY_HNS: u64 = 300_000;

/// The same for a game. With 40 ms GPU jobs, frames were measured arriving up
/// to 170 ms late, and nothing shows the recording live, so waiting is free.
const GAME_DELIVERY_DELAY_HNS: u64 = 1_500_000;

/// Ticks further behind than this are dropped: encoding is not keeping up.
const MAX_BACKLOG_HNS: u64 = HNS_PER_SECOND;

pub struct ScreenOptions {
    pub format: VideoFormat,
    pub show_cursor: bool,
    /// Feed the live preview while recording (off in game mode).
    pub live_preview: bool,
    /// Record a game's frames in turn, evenly spaced, rather than exactly when
    /// each was shown; see [`Pick::InTurn`].
    pub even_frames: bool,
}

pub fn spawn(
    context: TrackContext,
    target: ScreenTarget,
    options: ScreenOptions,
    clock: RecordingClock,
    commands: Receiver<TrackCommand>,
) -> Result<JoinHandle<()>, String> {
    let (ready_tx, ready_rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("aeroshoot-screen".into())
        .spawn(move || {
            let com = match ComApartment::enter() {
                Ok(com) => com,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            if let Err(error) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) } {
                let _ = ready_tx.send(Err(format!("Media Foundation is unavailable: {error}")));
                return;
            }
            let _priority = CaptureThreadPriority::raise();
            match ScreenRecorder::open(context, target, options, clock) {
                Ok(recorder) => {
                    let _ = ready_tx.send(Ok(()));
                    recorder.run(&commands);
                }
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                }
            }
            let _ = unsafe { MFShutdown() };
            drop(com);
        })
        .map_err(|e| format!("Could not start the screen thread: {e}"))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(thread),
        Ok(Err(error)) => {
            let _ = thread.join();
            Err(error)
        }
        Err(_) => {
            let _ = thread.join();
            Err("The screen thread exited during startup".into())
        }
    }
}

/// The captured frames that ticks from `next` on can use.
fn keep(even_frames: bool, next: u64, interval: u64) -> Keep {
    if even_frames {
        // Three quarters of a tick: never drops frames of a game at the
        // recording's rate, however unevenly it spaces them.
        Keep::All {
            spacing: interval * 3 / 4,
        }
    } else {
        Keep::Sampled(Pacing { next, interval })
    }
}

/// Waiting fills the queue, so at most half of it: the rest is for stalls.
fn delivery_delay(even_frames: bool, capacity: usize, interval: u64) -> u64 {
    if even_frames {
        (capacity as u64 / 2 * interval).clamp(DELIVERY_DELAY_HNS, GAME_DELIVERY_DELAY_HNS)
    } else {
        DELIVERY_DELAY_HNS
    }
}

struct ScreenRecorder {
    context: TrackContext,
    clock: RecordingClock,
    format: VideoFormat,
    gpu: Arc<Gpu>,
    capture: ScreenCapture,
    converter: Option<Converter>,
    /// The newest picture, already converted. Ticks without a new frame encode
    /// it again without touching the GPU's 3D engine.
    picture: Option<ID3D11Texture2D>,
    video: VideoSegments,
    /// One frame interval, rounded: for waiting and pacing. Tick times come
    /// from [`tick_hns`], which does not add the rounding up.
    tick_hns: u64,
    next_tick: u64,
    even_frames: bool,
    /// How long after its time a tick is encoded.
    delay: u64,
    /// Paused, with everything before the pause encoded.
    held: bool,
    live_preview: bool,
    last_preview: Option<Instant>,
}

impl ScreenRecorder {
    fn open(
        context: TrackContext,
        target: ScreenTarget,
        options: ScreenOptions,
        clock: RecordingClock,
    ) -> Result<Self, String> {
        let gpu = gpu::shared()?;
        let tick_hns = HNS_PER_SECOND / u64::from(options.format.fps.max(1));
        let capture = ScreenCapture::open(
            &gpu,
            target,
            options.show_cursor,
            keep(options.even_frames, clock.start_hns(), tick_hns),
        )?;
        let video = VideoSegments::new(
            &context,
            options.format,
            Some(SharedDeviceManager(gpu.manager.clone())),
        )?;
        Ok(Self {
            tick_hns,
            next_tick: 0,
            even_frames: options.even_frames,
            delay: delivery_delay(options.even_frames, capture.capacity(), tick_hns),
            held: false,
            context,
            clock,
            format: options.format,
            gpu,
            capture,
            converter: None,
            picture: None,
            video,
            live_preview: options.live_preview,
            last_preview: None,
        })
    }

    fn run(mut self, commands: &Receiver<TrackCommand>) {
        let start = self.clock.start_hns();
        // Without a countdown, time zero passed while the recorder opened.
        self.next_tick = tick_at_or_after(now_hns().saturating_sub(start), self.format.fps);
        self.expect_next();
        loop {
            match next_command(commands) {
                Some(TrackCommand::Stop) => {
                    if let Err(error) = self.hold().and_then(|()| self.video.close(None)) {
                        self.context.fail(error);
                    }
                    self.video.finish();
                    return;
                }
                Some(TrackCommand::Finalize(reply)) => {
                    if let Err(error) = self.hold() {
                        let _ = reply.send(Err(error.clone()));
                        return self.fail_and_wait(error, commands);
                    }
                    let _ = self.video.close(Some(reply));
                }
                None => {}
            }
            if self.capture.is_closed() {
                return self.fail_and_wait(
                    "The captured screen or window is no longer available".into(),
                    commands,
                );
            }

            let now = now_hns();
            if now < start {
                if let Err(error) = self.take_frame(Pick::Newest) {
                    return self.fail_and_wait(error, commands);
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            if self.context.is_paused() {
                if let Err(error) = self.hold().and_then(|()| self.take_frame(Pick::Newest)) {
                    return self.fail_and_wait(error, commands);
                }
                std::thread::sleep(Duration::from_nanos(self.tick_hns * 100));
                continue;
            }
            if self.held {
                self.held = false;
                self.next_tick = tick_at_or_after(now - start + 1, self.format.fps);
                self.expect_next();
            }
            // A frame up to a tick later than its time can still be wanted.
            let ready = self.tick_time() + self.tick_hns + self.delay;
            if now < ready {
                std::thread::sleep(Duration::from_nanos((ready - now) * 100));
                continue;
            }
            if now - ready > MAX_BACKLOG_HNS {
                let missed = (now - ready) / self.tick_hns;
                // Only ticks inside an open segment are lost frames.
                if self.video.is_open() {
                    self.context
                        .stats
                        .dropped
                        .fetch_add(missed, Ordering::Relaxed);
                }
                self.next_tick += missed;
            }
            if let Err(error) = self.record_tick() {
                return self.fail_and_wait(error, commands);
            }
        }
    }

    fn tick_time(&self) -> u64 {
        self.clock.start_hns() + tick_hns(self.next_tick, self.format.fps)
    }

    /// Tell the capture which frames the next ticks will ask for.
    fn expect_next(&self) {
        self.capture
            .set_keep(keep(self.even_frames, self.tick_time(), self.tick_hns));
    }

    /// Encode the next tick with the frame that belongs to it.
    fn record_tick(&mut self) -> Result<(), String> {
        let at = self.tick_time();
        self.take_frame(if self.even_frames {
            Pick::InTurn {
                at,
                tolerance: self.tick_hns,
            }
        } else {
            Pick::ShownAt(at)
        })?;
        self.encode_tick(self.next_tick)?;
        self.next_tick += 1;
        self.expect_next();
        Ok(())
    }

    /// Before a pause or stop: encode every tick up to now, once.
    fn hold(&mut self) -> Result<(), String> {
        if self.held {
            return Ok(());
        }
        let now = now_hns();
        while self.tick_time() <= now {
            self.record_tick()?;
        }
        self.held = true;
        self.capture.set_keep(Keep::Newest);
        Ok(())
    }

    /// Take a captured frame, if there is one to pick, and convert it.
    fn take_frame(&mut self, pick: Pick) -> Result<(), String> {
        let gpu = &self.gpu;
        let output = (self.format.width, self.format.height);
        let fps = self.format.fps;
        let converter = &mut self.converter;
        let picture = &mut self.picture;
        let last_preview = &mut self.last_preview;
        let live_preview = self.live_preview;
        self.capture.take(pick, |texture, content| {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut desc) };
            let size = (desc.Width, desc.Height);
            if converter.as_ref().map(|c| c.source_size()) != Some(size) {
                *converter = Some(Converter::new(gpu, size, output, fps)?);
            }
            let converter = converter.as_mut().expect("converter created above");
            *picture = Some(converter.convert(texture, content)?);
            if live_preview && last_preview.is_none_or(|last| last.elapsed() >= PREVIEW_INTERVAL) {
                // Best effort: the preview never affects the recording.
                let _ = frames::offer_screen(gpu, texture, content);
                *last_preview = Some(Instant::now());
            }
            Ok(())
        })?;
        if self.capture.delivered() > 0 && !self.video.is_open() {
            // Warm-up and pause: count delivery so readiness sees the source.
            self.context.stats.record_sample();
        }
        Ok(())
    }

    fn encode_tick(&mut self, tick: u64) -> Result<(), String> {
        let Some(texture) = self.picture.clone() else {
            // No picture yet.
            return Ok(());
        };
        let time_hns = tick_hns(tick, self.format.fps);
        let duration_hns = tick_hns(tick + 1, self.format.fps) - time_hns;
        self.video
            .write_texture(&texture, time_hns / 10, time_hns, duration_hns)?;
        self.context.stats.record_sample();
        Ok(())
    }

    fn fail_and_wait(mut self, error: String, commands: &Receiver<TrackCommand>) {
        self.context.fail(error.clone());
        let _ = self.video.close(None);
        self.video.finish();
        while let Ok(command) = commands.recv() {
            match command {
                TrackCommand::Stop => return,
                TrackCommand::Finalize(reply) => {
                    let _ = reply.send(Err(error.clone()));
                }
            }
        }
    }
}
