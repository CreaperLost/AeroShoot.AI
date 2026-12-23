//! Windows Graphics Capture of a display or window on the shared device.
//! Used by the screen recorder and the live preview.
use super::clock::now_hns;
use super::gpu::Gpu;
use ::windows::core::{factory, Interface};
use ::windows::Foundation::{TimeSpan, TypedEventHandler};
use ::windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use ::windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use ::windows::Graphics::DirectX::DirectXPixelFormat;
use ::windows::Graphics::SizeInt32;
use ::windows::Win32::Foundation::HWND;
use ::windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use ::windows::Win32::Graphics::Dxgi::IDXGIDevice;
use ::windows::Win32::Graphics::Gdi::HMONITOR;
use ::windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use ::windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use ::windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, IsWindow, CURSORINFO, CURSOR_SHOWING,
};
use std::collections::VecDeque;
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Clone, Copy)]
pub enum ScreenTarget {
    Display(HMONITOR),
    Window(HWND),
}

// SAFETY: HMONITOR and HWND are plain system handles, valid from any thread.
unsafe impl Send for ScreenTarget {}

impl ScreenTarget {
    /// Resolve a `display:<n>` or `window:<hwnd>` source ID.
    pub fn from_source_id(source_id: &str) -> Result<Self, String> {
        if let Some(number) = source_id
            .strip_prefix("display:")
            .and_then(|n| n.parse().ok())
        {
            return crate::capture::windows::sources::monitor_for_display(number)
                .map(Self::Display)
                .ok_or_else(|| format!("Display {number} is not connected"));
        }
        if let Some(handle) = source_id
            .strip_prefix("window:")
            .and_then(|h| h.parse::<usize>().ok())
        {
            let hwnd = HWND(handle as *mut _);
            if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                return Ok(Self::Window(hwnd));
            }
            return Err("The selected window has been closed".into());
        }
        Err(format!("Unsupported capture source {source_id}"))
    }
}

/// Capture buffers for a live view, which only wants the newest picture.
const LIVE_BUFFERS: i32 = 8;

/// Video memory a recording may use to hold frames while the recorder is
/// stalled: half a second at 1080p60.
const BACKLOG_BYTES: u64 = 256 * 1024 * 1024;

/// Windows stops capturing while every buffer is in use, so this many are
/// never queued.
const SPARE_BUFFERS: usize = 2;

fn buffer_count(size: SizeInt32, paced: bool) -> i32 {
    if !paced {
        return LIVE_BUFFERS;
    }
    let bytes = size.Width.max(1) as u64 * size.Height.max(1) as u64 * 4;
    (BACKLOG_BYTES / bytes).clamp(LIVE_BUFFERS as u64, 32) as i32
}

/// The instants a recording samples the screen at: `next`, then every
/// `interval`.
#[derive(Clone, Copy, Debug)]
pub struct Pacing {
    pub next: u64,
    pub interval: u64,
}

impl Pacing {
    /// Which upcoming sample a frame shown at `time` is for.
    fn slot(&self, time: u64) -> u64 {
        time.saturating_sub(self.next).div_ceil(self.interval)
    }
}

/// Let Windows capture up to 250 frames a second. Its default of one frame per
/// 16 ms beats against a 60 fps recording: some recorded frames repeat and
/// others skip ahead, which looks like lag although nothing is dropped.
const MIN_CAPTURE_INTERVAL_HNS: i64 = 40_000;

/// Frames taken from the pool the moment they are delivered.
struct Arrivals {
    queue: Mutex<FrameQueue<Direct3D11CaptureFrame>>,
    delivered: AtomicU32,
    log: Option<FrameLog>,
}

impl Arrivals {
    fn lock(&self) -> MutexGuard<'_, FrameQueue<Direct3D11CaptureFrame>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A frame that must be handed back when it is no longer needed.
trait Release {
    fn release(self);
}

impl Release for Direct3D11CaptureFrame {
    fn release(self) {
        let _ = self.Close();
    }
}

struct Queued<F> {
    time: u64,
    /// Only the pointer moved.
    minor: bool,
    frame: F,
}

/// Which queued frames a capture keeps.
#[derive(Clone, Copy, Debug)]
pub enum Keep {
    /// Only the newest, for a live view.
    Newest,
    /// The last one before each sample of a recording.
    Sampled(Pacing),
    /// Every one, for a recording that evens them out. A minor update only
    /// stays until the next frame: it must not take that one's turn. Frames
    /// are dropped only where the ones around them are within `spacing`, so a
    /// game far faster than the recording does not fill the queue.
    All { spacing: u64 },
}

/// Which frame to take.
#[derive(Clone, Copy, Debug)]
pub enum Pick {
    Newest,
    /// The one on screen at this time, unless it was already taken.
    ShownAt(u64),
    /// The next one, if it was shown within `tolerance` of `at`.
    ///
    /// A game at the recording's frame rate, as most are with generated
    /// frames, never spaces them perfectly. Asking what was on screen at each
    /// tick then finds two new frames at some ticks and none at others: one is
    /// lost and another repeats. Taking them in turn records each once, evenly
    /// spaced, as they were meant to be seen. Only a game at another rate
    /// drifts out of tolerance, and skips or repeats a single frame.
    InTurn {
        at: u64,
        tolerance: u64,
    },
}

/// Frames in delivery order, each with the time it was on screen.
struct FrameQueue<F> {
    frames: VecDeque<Queued<F>>,
    keep: Keep,
    capacity: usize,
}

impl<F: Release> FrameQueue<F> {
    fn new(capacity: usize, keep: Keep) -> Self {
        Self {
            frames: VecDeque::new(),
            keep,
            capacity,
        }
    }

    fn push(&mut self, time: u64, minor: bool, frame: F) {
        let superseded = self.frames.back().is_some_and(|last| match self.keep {
            Keep::Newest => true,
            Keep::Sampled(pacing) => pacing.slot(last.time) == pacing.slot(time),
            Keep::All { spacing } => {
                let before = self.frames.iter().rev().nth(1);
                last.minor || before.is_some_and(|before| time <= before.time + spacing)
            }
        });
        if superseded {
            if let Some(last) = self.frames.pop_back() {
                last.frame.release();
            }
        }
        self.frames.push_back(Queued { time, minor, frame });
        if self.frames.len() > self.capacity {
            self.thin();
        }
    }

    /// Drop the frame that leaves the smallest hole, so a stall longer than
    /// the queue costs smoothness evenly instead of freezing the picture.
    fn thin(&mut self) {
        let hole = |i: usize| self.frames[i + 1].time - self.frames[i - 1].time;
        let Some(index) = (1..self.frames.len().saturating_sub(1)).min_by_key(|&i| hole(i)) else {
            return;
        };
        if let Some(old) = self.frames.remove(index) {
            old.frame.release();
        }
    }

    fn take(&mut self, pick: Pick) -> Option<Queued<F>> {
        // A frame is passed over once the one after it is wanted as well.
        let (wanted_until, passed_until) = match pick {
            Pick::Newest => (u64::MAX, u64::MAX),
            Pick::ShownAt(at) => (at, at),
            Pick::InTurn { at, tolerance } => {
                while self.frames.len() > 1 && self.frames[0].time + tolerance < at {
                    self.frames.pop_front()?.frame.release();
                }
                (at + tolerance, 0)
            }
        };
        while self.frames.get(1).is_some_and(|f| f.time <= passed_until) {
            self.frames.pop_front()?.frame.release();
        }
        self.frames
            .front()
            .is_some_and(|f| f.time <= wanted_until)
            .then(|| self.frames.pop_front())?
    }

    fn clear(&mut self) {
        for queued in self.frames.drain(..) {
            queued.frame.release();
        }
    }
}

/// The largest pointer picture: 128 by 128 pixels.
const POINTER_AREA: i64 = 128 * 128;

/// How many pixels changed since the last frame, if Windows tells (from
/// Windows 11 24H2).
fn changed_area(frame: &Direct3D11CaptureFrame) -> Option<i64> {
    let mut area = 0;
    for region in frame.DirtyRegions().ok()? {
        area += i64::from(region.Width) * i64::from(region.Height);
    }
    Some(area)
}

/// Only the pointer moved. Deliberately narrow: what Windows reports as
/// changed cannot be trusted to include all of a game's generated frame, and
/// games hide the pointer while playing.
fn is_minor_update(changed: Option<i64>) -> bool {
    changed.is_some_and(|area| (1..=POINTER_AREA).contains(&area)) && pointer_visible()
}

fn pointer_visible() -> bool {
    let mut info = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut info) }.is_ok() && info.flags.0 & CURSOR_SHOWING.0 != 0
}

/// Every frame Windows delivered and every one recorded, to find out where a
/// game's frames get lost. Kept in memory and written when capture ends, to
/// `aeroshoot-frames.csv` in the temporary folder, replacing the last one.
struct FrameLog(Mutex<String>);

impl FrameLog {
    /// About an hour.
    const MAX_BYTES: usize = 24 * 1024 * 1024;

    fn add(&self, line: std::fmt::Arguments) {
        let mut log = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if log.len() < Self::MAX_BYTES {
            let _ = writeln!(log, "{line}");
        }
    }
}

impl Drop for FrameLog {
    fn drop(&mut self) {
        let log = self.0.get_mut().unwrap_or_else(PoisonError::into_inner);
        let _ = std::fs::write(std::env::temp_dir().join("aeroshoot-frames.csv"), log);
    }
}

pub struct ScreenCapture {
    winrt_device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    arrivals: Arc<Arrivals>,
    pool_size: SizeInt32,
    buffers: i32,
    closed: Arc<AtomicBool>,
}

impl ScreenCapture {
    pub fn open(
        gpu: &Gpu,
        target: ScreenTarget,
        show_cursor: bool,
        keep: Keep,
    ) -> Result<Self, String> {
        let describe = |e: ::windows::core::Error| format!("Could not start screen capture: {e}");
        unsafe {
            let interop =
                factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(describe)?;
            let item: GraphicsCaptureItem = match target {
                ScreenTarget::Display(monitor) => interop.CreateForMonitor(monitor),
                ScreenTarget::Window(hwnd) => interop.CreateForWindow(hwnd),
            }
            .map_err(describe)?;
            let dxgi: IDXGIDevice = gpu.device.cast().map_err(describe)?;
            let winrt_device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .and_then(|device| device.cast())
                .map_err(describe)?;
            let pool_size = item.Size().map_err(describe)?;
            let buffers = buffer_count(pool_size, !matches!(keep, Keep::Newest));
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                buffers,
                pool_size,
            )
            .map_err(describe)?;
            let closed = Arc::new(AtomicBool::new(false));
            let flag = closed.clone();
            item.Closed(&TypedEventHandler::new(move |_, _| {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            }))
            .map_err(describe)?;
            let queue = FrameQueue::new(buffers as usize - SPARE_BUFFERS, keep);
            let arrivals = Arc::new(Arrivals {
                queue: Mutex::new(queue),
                delivered: AtomicU32::new(0),
                log: matches!(keep, Keep::All { .. })
                    .then(|| FrameLog(Mutex::new("event,shown,now,changed,minor\n".into()))),
            });
            let sink = arrivals.clone();
            pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, _>::new(
                move |pool, _| {
                    while let Some(Ok(frame)) = pool.as_ref().map(|p| p.TryGetNextFrame()) {
                        let time = frame.SystemRelativeTime()?.Duration.max(0) as u64;
                        let changed = changed_area(&frame);
                        let minor = is_minor_update(changed);
                        if let Some(log) = &sink.log {
                            let (now, area) = (now_hns(), changed.unwrap_or(-1));
                            log.add(format_args!("frame,{time},{now},{area},{minor}"));
                        }
                        sink.lock().push(time, minor, frame);
                        sink.delivered.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(())
                },
            ))
            .map_err(describe)?;
            let session = pool.CreateCaptureSession(&item).map_err(describe)?;
            let _ = session.SetIsCursorCaptureEnabled(show_cursor);
            // Windows 11 lets desktop apps hide the yellow capture border.
            let _ = session.SetIsBorderRequired(false);
            // Best effort: added in Windows 11 24H2; earlier versions have no cap.
            let _ = session.SetMinUpdateInterval(TimeSpan {
                Duration: MIN_CAPTURE_INTERVAL_HNS,
            });
            session.StartCapture().map_err(describe)?;
            Ok(Self {
                winrt_device,
                pool,
                session,
                arrivals,
                pool_size,
                buffers,
                closed,
            })
        }
    }

    /// The display was removed or the window closed.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn set_keep(&self, keep: Keep) {
        self.arrivals.lock().keep = keep;
    }

    /// The most frames that are ever queued.
    pub fn capacity(&self) -> usize {
        self.buffers as usize - SPARE_BUFFERS
    }

    /// Frames delivered since the last call.
    pub fn delivered(&self) -> u32 {
        self.arrivals.delivered.swap(0, Ordering::Relaxed)
    }

    /// Hand one frame, if there is one to pick, to `on_frame` with its picture
    /// size. The frame goes back to the pool right after the callback.
    pub fn take(
        &mut self,
        pick: Pick,
        on_frame: impl FnOnce(&ID3D11Texture2D, (u32, u32)) -> ::windows::core::Result<()>,
    ) -> Result<(), String> {
        let Some(Queued { frame, time, .. }) = self.arrivals.lock().take(pick) else {
            return Ok(());
        };
        if let (Some(log), Pick::InTurn { at, .. }) = (&self.arrivals.log, pick) {
            log.add(format_args!("taken,{time},{at},,"));
        }
        let result = (|| -> ::windows::core::Result<()> {
            let content = frame.ContentSize()?;
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
            on_frame(
                &texture,
                (content.Width.max(1) as u32, content.Height.max(1) as u32),
            )?;
            // A resized window: reallocate buffers at the new size.
            if content.Width != self.pool_size.Width || content.Height != self.pool_size.Height {
                self.pool_size = content;
                self.pool.Recreate(
                    &self.winrt_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    self.buffers,
                    content,
                )?;
            }
            Ok(())
        })();
        let _ = frame.Close();
        result.map_err(|e| format!("Screen capture failed: {e}"))?;
        Ok(())
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        // Stop deliveries first, then return what is still queued.
        let _ = self.session.Close();
        let _ = self.pool.Close();
        self.arrivals.lock().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Frame(u64, Rc<RefCell<Vec<u64>>>);

    impl Release for Frame {
        fn release(self) {
            self.1.borrow_mut().push(self.0);
        }
    }

    fn queue(
        times: &[u64],
        keep: Keep,
        capacity: usize,
    ) -> (FrameQueue<Frame>, Rc<RefCell<Vec<u64>>>) {
        let released = Rc::new(RefCell::new(Vec::new()));
        let mut queue = FrameQueue::new(capacity, keep);
        for &time in times {
            queue.push(time, false, Frame(time, released.clone()));
        }
        (queue, released)
    }

    fn times(queue: &FrameQueue<Frame>) -> Vec<u64> {
        queue.frames.iter().map(|f| f.time).collect()
    }

    const ALL: Keep = Keep::All { spacing: 0 };
    const EVERY_10: Keep = Keep::Sampled(Pacing {
        next: 10,
        interval: 10,
    });

    #[test]
    fn takes_the_frame_on_screen_at_the_requested_time() {
        let (mut queue, released) = queue(&[10, 20, 30, 40], EVERY_10, 8);
        assert_eq!(queue.take(Pick::ShownAt(35)).unwrap().time, 30);
        assert_eq!(*released.borrow(), [10, 20], "skipped frames go back");
        // 40 is not due yet, and 30 was already taken.
        assert!(queue.take(Pick::ShownAt(39)).is_none());
        assert_eq!(queue.take(Pick::ShownAt(40)).unwrap().time, 40);
    }

    #[test]
    fn keeps_only_the_newest_without_pacing() {
        let (mut queue, released) = queue(&[10, 20], Keep::Newest, 8);
        assert_eq!(*released.borrow(), [10]);
        assert_eq!(queue.take(Pick::Newest).unwrap().time, 20);
        assert!(queue.take(Pick::Newest).is_none());
    }

    #[test]
    fn keeps_the_last_frame_before_every_sample_of_a_fast_source() {
        // Samples at 10, 20 and 30; frames far more often than that.
        let (mut queue, _) = queue(&[2, 5, 9, 12, 16, 19, 23, 29], EVERY_10, 8);
        assert_eq!(times(&queue), [9, 19, 29]);
        assert_eq!(queue.take(Pick::ShownAt(20)).unwrap().time, 19);
    }

    /// Repeated and skipped frames over ten seconds of 60 fps recording, for a
    /// game at `fps` whose frames are each up to `jitter` late.
    fn repeats_and_skips(fps: u64, first: u64, jitter: u64, in_turn: bool) -> (usize, usize) {
        const TICK: u64 = 166_666;
        let mut noise = 12345u64;
        let mut late = || {
            noise = noise.wrapping_mul(6364136223846793005).wrapping_add(1);
            (noise >> 33) % (jitter + 1)
        };
        let shown: Vec<u64> = (0..fps * 11)
            .map(|i| 10_000_000 + first + i * 10_000_000 / fps + late())
            .collect();
        let (mut queue, _) = queue(&[], ALL, 22);
        let (mut arrived, mut last, mut repeats, mut skips) = (0, 0, 0, 0);
        for tick in 0..600u64 {
            let at = 10_000_000 + tick * TICK;
            // Ticks are encoded a little later than their time.
            while shown[arrived] <= at + 400_000 {
                queue.push(shown[arrived], false, Frame(arrived as u64, Rc::default()));
                arrived += 1;
            }
            let pick = if in_turn {
                Pick::InTurn {
                    at,
                    tolerance: TICK,
                }
            } else {
                Pick::ShownAt(at)
            };
            match queue.take(pick) {
                Some(taken) => {
                    let id = taken.frame.0;
                    skips += (id - last).saturating_sub(1) as usize;
                    last = id;
                }
                None => repeats += 1,
            }
        }
        (repeats, skips)
    }

    #[test]
    fn unevenly_generated_frames_are_each_recorded_once() {
        assert!(
            repeats_and_skips(60, 126_666, 80_000, false).0 > 60,
            "the problem"
        );
        for first in [0, 40_000, 83_333, 166_665] {
            // Up to 12 ms late, with 16.7 ms between frames.
            let (repeats, skips) = repeats_and_skips(60, first, 120_000, true);
            assert!(repeats <= 1 && skips <= 1, "{first}: {repeats} {skips}");
        }
    }

    #[test]
    fn a_very_fast_game_does_not_fill_the_queue() {
        let all: Vec<u64> = (0..=24).map(|i| i * 4).collect();
        let (queue, _) = queue(&all, Keep::All { spacing: 12 }, 50);
        let kept = times(&queue);
        assert!(kept.len() <= 14, "{kept:?}");
        assert!(kept.windows(2).all(|w| w[1] - w[0] <= 12), "{kept:?}");
    }

    #[test]
    fn a_moving_pointer_takes_no_turn_from_the_game() {
        let (mut queue, _) = queue(&[], ALL, 8);
        let updates = [(10, false), (14, true), (17, true), (20, false), (25, true)];
        for (time, minor) in updates {
            queue.push(time, minor, Frame(time, Rc::default()));
        }
        // The last pointer move is still shown if nothing follows it.
        assert_eq!(times(&queue), [10, 20, 25]);
    }

    #[test]
    fn other_frame_rates_repeat_or_skip_no_more_than_they_must() {
        let (repeats, skips) = repeats_and_skips(30, 0, 40_000, true);
        assert!((299..=301).contains(&repeats) && skips == 0);
        let (repeats, skips) = repeats_and_skips(59, 0, 40_000, true);
        assert!((9..=11).contains(&repeats) && skips <= 1);
        let (repeats, skips) = repeats_and_skips(120, 0, 20_000, true);
        assert!(
            repeats == 0 && (590..=602).contains(&skips),
            "{repeats} {skips}"
        );
    }

    #[test]
    fn a_stall_longer_than_the_queue_thins_it_evenly() {
        let all: Vec<u64> = (1..=16).map(|i| i * 10).collect();
        let (queue, released) = queue(&all, EVERY_10, 8);
        let kept = times(&queue);
        assert_eq!(kept.len(), 8, "never holds every capture buffer");
        assert_eq!(released.borrow().len(), 8);
        assert_eq!((kept[0], kept[7]), (10, 160));
        let widest = kept.windows(2).map(|w| w[1] - w[0]).max().unwrap();
        assert!(widest <= 40, "{kept:?}");
    }

    #[test]
    fn recording_buffers_stay_within_the_memory_budget() {
        let count = |w, h| {
            buffer_count(
                SizeInt32 {
                    Width: w,
                    Height: h,
                },
                true,
            )
        };
        assert_eq!(count(1920, 1080), 32);
        assert_eq!(count(2560, 1440), 18);
        assert_eq!(count(3840, 2160), 8);
    }
}
