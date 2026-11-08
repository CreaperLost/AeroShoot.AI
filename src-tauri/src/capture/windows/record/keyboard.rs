//! Keyboard telemetry on Windows (`telemetry/keys.jsonl`, specified in
//! `docs/keyboard-telemetry.md`): a low-level keyboard hook (`WH_KEYBOARD_LL`,
//! no permission needed) on its own message-pump thread, like the mouse hook,
//! classified by the shared `telemetry::keys` rules.
//!
//! The hook callback only copies the key, the held modifiers and the time,
//! then queues them: Windows silently removes a low-level hook whose callback
//! is slow. Typed characters are never looked up: the layout is asked for a
//! key's label only when that key is written as a shortcut.
use super::clock::{now_hns, RecordingClock};
use super::mouse::{install_low_level_hook, MouseSource, SharedGeometry};
use crate::telemetry::keys::{
    key_spec, Caret, Held, KeyClass, KeyContext, KeyEvent, KeyTelemetry, Platform,
    GAP_QUEUE_OVERFLOW,
};
use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use ::windows::Win32::Graphics::Gdi::{ClientToScreen, MonitorFromWindow, MONITOR_DEFAULTTONULL};
use ::windows::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetWindowDpiAwarenessContext,
    LogicalToPhysicalPointForPerMonitorDPI, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_PER_MONITOR_AWARE,
};
use ::windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, MapVirtualKeyW, ToUnicodeEx, MAPVK_VK_TO_VSC_EX,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetAncestor, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
    PostThreadMessageW, GA_ROOT, GA_ROOTOWNER, GUITHREADINFO, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Ticks end idle typing runs and flush the file, on the mouse stream's cadence.
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const QUEUE_CAPACITY: usize = 1_024;
/// `ToUnicodeEx` flag: do not change the keyboard state (Windows 10 1607+),
/// so a label lookup never disturbs dead keys the user is typing.
const TO_UNICODE_KEEP_STATE: u32 = 0x4;

/// Modifier keys and their `Held` bits, read in the hook callback.
const MODIFIER_KEYS: [(i32, Held); 8] = [
    (0xA2, Held::CTRL_LEFT),   // VK_LCONTROL
    (0xA3, Held::CTRL_RIGHT),  // VK_RCONTROL
    (0xA4, Held::ALT_LEFT),    // VK_LMENU
    (0xA5, Held::ALT_RIGHT),   // VK_RMENU
    (0xA0, Held::SHIFT_LEFT),  // VK_LSHIFT
    (0xA1, Held::SHIFT_RIGHT), // VK_RSHIFT
    (0x5B, Held::META_LEFT),   // VK_LWIN
    (0x5C, Held::META_RIGHT),  // VK_RWIN
];

/// One hook callback, copied out as-is.
#[derive(Clone, Copy, Debug)]
pub struct RawKey {
    pub vk: u32,
    pub scan: u32,
    pub extended: bool,
    pub down: bool,
    /// Modifiers down before this event (its own transition is not applied yet).
    pub held: Held,
    pub time_hns: u64,
}

/// Process-wide: Windows delivers low-level hook callbacks to a plain function.
static HOOK_QUEUE: Mutex<Option<SyncSender<RawKey>>> = Mutex::new(None);
static HOOK_DROPPED: AtomicU64 = AtomicU64::new(0);

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let message = wparam.0 as u32;
        // Read here, not in the worker: by then the keys may have changed.
        // The hook runs before the asynchronous state takes this event, so a
        // modifier never counts itself as held on its own key-down.
        let held = MODIFIER_KEYS
            .iter()
            .filter(|(vk, _)| unsafe { GetAsyncKeyState(*vk) } as u16 & 0x8000 != 0)
            .fold(Held::NONE, |held, (_, bit)| held.with(*bit));
        let event = RawKey {
            vk: info.vkCode,
            scan: info.scanCode,
            extended: info.flags.0 & LLKHF_EXTENDED.0 != 0,
            down: message == WM_KEYDOWN || message == WM_SYSKEYDOWN,
            held,
            time_hns: now_hns(),
        };
        // Never block input: a contended or full queue drops the event and
        // the worker records a gap.
        let sent = HOOK_QUEUE
            .try_lock()
            .ok()
            .and_then(|queue| queue.as_ref().map(|sender| sender.try_send(event).is_ok()))
            .unwrap_or(false);
        if !sent {
            HOOK_DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub struct KeyboardConfig {
    /// The recorded display or window, for `focus_inside_source`.
    pub source: Option<MouseSource>,
    /// The mouse stream's geometry, for carets; `None` without mouse telemetry.
    pub geometry: Option<SharedGeometry>,
}

pub struct KeyboardTracker {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<(), String>>>,
    hook_thread: Option<(u32, JoinHandle<()>)>,
}

impl KeyboardTracker {
    /// Create `keys.jsonl` and install the hook. Without the hook the file
    /// records a `hook_unavailable` gap over the whole recording.
    pub fn start(
        project: &Path,
        config: KeyboardConfig,
        clock: RecordingClock,
        paused: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let telemetry =
            KeyTelemetry::create(project, Platform::Windows, config.geometry.is_some())?;
        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        HOOK_DROPPED.store(0, Ordering::Relaxed);
        *HOOK_QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);

        let hook_thread =
            install_low_level_hook(WH_KEYBOARD_LL, hook_proc, "aeroshoot-keyboard-hook");
        let hooked = hook_thread.is_ok();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = std::thread::Builder::new()
            .name("aeroshoot-keyboard".into())
            .spawn(move || {
                // Caret positions in physical pixels, like the mouse geometry.
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
                let mut worker = Worker {
                    telemetry,
                    config,
                    clock,
                    paused,
                    dropped_reported: 0,
                };
                worker.run(&receiver, &worker_stop, hooked)
            })
            .map_err(|e| format!("Could not start keyboard tracking: {e}"))?;
        Ok(Self {
            stop,
            worker: Some(worker),
            hook_thread: hook_thread.ok(),
        })
    }

    /// Remove the hook, write the final records, and close the file.
    pub fn stop(mut self) -> Result<(), String> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<(), String> {
        if let Some((thread_id, thread)) = self.hook_thread.take() {
            let _ = unsafe { PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = thread.join();
        }
        *HOOK_QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.stop.store(true, Ordering::SeqCst);
        match self.worker.take() {
            Some(worker) => worker
                .join()
                .map_err(|_| "Keyboard telemetry stopped unexpectedly".to_string())?,
            None => Ok(()),
        }
    }
}

impl Drop for KeyboardTracker {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

struct Worker {
    telemetry: KeyTelemetry,
    config: KeyboardConfig,
    clock: RecordingClock,
    paused: Arc<AtomicBool>,
    dropped_reported: u64,
}

impl Worker {
    fn run(
        &mut self,
        events: &Receiver<RawKey>,
        stop: &AtomicBool,
        hooked: bool,
    ) -> Result<(), String> {
        // Nothing is recorded during the countdown.
        while self.clock.started_ago_us().is_none() {
            if stop.load(Ordering::SeqCst) {
                return self.telemetry.finish(0);
            }
            while events.try_recv().is_ok() {}
            std::thread::sleep(Duration::from_millis(5));
        }
        if !hooked {
            self.telemetry.hook_lost(0)?;
        }
        let mut next_poll = now_hns();
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let wait_hns = next_poll.saturating_sub(now_hns());
            match events.recv_timeout(Duration::from_nanos(wait_hns * 100)) {
                Ok(event) => self.handle(event)?,
                Err(RecvTimeoutError::Timeout) => {
                    self.poll()?;
                    next_poll = now_hns() + POLL_INTERVAL.as_nanos() as u64 / 100;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        while let Ok(event) = events.try_recv() {
            self.handle(event)?;
        }
        let now = self.now_us();
        self.report_dropped(now)?;
        self.telemetry.finish(now)
    }

    fn now_us(&self) -> u64 {
        self.clock.started_ago_us().unwrap_or(0)
    }

    fn poll(&mut self) -> Result<(), String> {
        let now = self.now_us();
        self.telemetry
            .set_paused(self.paused.load(Ordering::SeqCst), now)?;
        self.report_dropped(now)?;
        self.telemetry.tick(now)?;
        self.telemetry.flush()
    }

    fn report_dropped(&mut self, now: u64) -> Result<(), String> {
        let dropped = HOOK_DROPPED.load(Ordering::Relaxed);
        if dropped > self.dropped_reported {
            let count = dropped - self.dropped_reported;
            self.dropped_reported = dropped;
            let start = now.saturating_sub(POLL_INTERVAL.as_micros() as u64);
            self.telemetry.gap(GAP_QUEUE_OVERFLOW, start, now, count)?;
        }
        Ok(())
    }

    fn handle(&mut self, raw: RawKey) -> Result<(), String> {
        self.telemetry
            .set_paused(self.paused.load(Ordering::SeqCst), self.now_us())?;
        let Some(time) = self.clock.session_us(raw.time_hns) else {
            return Ok(());
        };
        let code = code_for(raw.vk, raw.scan, raw.extended);
        let mut held = raw.held;
        // A modifier's key-up still sees itself as held.
        if let Some(KeyClass::Modifier(bit)) = code.and_then(key_spec).map(|spec| spec.class) {
            held = held.without(bit);
        }
        let event = KeyEvent {
            t_us: time,
            code,
            down: raw.down,
            held,
        };
        let mut context = WinKeyContext {
            raw,
            config: &self.config,
            foreground: None,
        };
        self.telemetry.key(event, &mut context)
    }
}

/// Label, caret and focus for one key, looked up only when the classifier asks.
struct WinKeyContext<'a> {
    raw: RawKey,
    config: &'a KeyboardConfig,
    foreground: Option<HWND>,
}

impl WinKeyContext<'_> {
    fn foreground(&mut self) -> Option<HWND> {
        if self.foreground.is_none() {
            let window = unsafe { GetForegroundWindow() };
            self.foreground = (!window.is_invalid()).then_some(window);
        }
        self.foreground
    }

    fn foreground_thread(&mut self) -> Option<u32> {
        let window = self.foreground()?;
        let thread = unsafe { GetWindowThreadProcessId(window, None) };
        (thread != 0).then_some(thread)
    }
}

impl KeyContext for WinKeyContext<'_> {
    /// The key in the foreground window's layout, with no modifiers.
    fn label(&mut self) -> Option<String> {
        let layout = unsafe { GetKeyboardLayout(self.foreground_thread().unwrap_or(0)) };
        let state = [0u8; 256];
        let mut buffer = [0u16; 8];
        let count = unsafe {
            ToUnicodeEx(
                self.raw.vk,
                self.raw.scan,
                &state,
                &mut buffer,
                TO_UNICODE_KEEP_STATE,
                Some(layout),
            )
        };
        // A negative count is a dead key; its accent is in the buffer.
        let length = match count {
            count if count > 0 => count as usize,
            count if count < 0 => 1,
            _ => return None,
        };
        String::from_utf16(&buffer[..length.min(buffer.len())]).ok()
    }

    /// `GetGUIThreadInfo` on the foreground thread. Many apps (Chromium,
    /// Electron, most terminals) report no caret.
    fn caret(&mut self) -> Option<Caret> {
        let geometry = self.config.geometry.as_ref()?;
        let thread = self.foreground_thread()?;
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetGUIThreadInfo(thread, &mut info) }.ok()?;
        let window = info.hwndCaret;
        if window.is_invalid() {
            return None;
        }
        let rect = info.rcCaret;
        let point = POINT {
            x: rect.left,
            y: (rect.top + rect.bottom) / 2,
        };
        let (x, y) = physical_screen_point(window, point)?;
        let shared = geometry.lock().unwrap_or_else(|e| e.into_inner());
        let (id, bounds) = shared.as_ref()?;
        Caret::in_source(id, *bounds, f64::from(x), f64::from(y))
    }

    fn focus_inside_source(&mut self) -> Option<bool> {
        let source = self.config.source?;
        let window = self.foreground()?;
        match source {
            MouseSource::Display(number) => {
                let monitor = crate::capture::windows::sources::monitor_for_display(number)?;
                Some(unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONULL) } == monitor)
            }
            MouseSource::Window(handle) => {
                let recorded = HWND(handle as *mut _);
                let root = unsafe { GetAncestor(window, GA_ROOT) };
                let owner = unsafe { GetAncestor(window, GA_ROOTOWNER) };
                Some(window == recorded || root == recorded || owner == recorded)
            }
        }
    }
}

/// A point in `window`'s client area as physical virtual-screen pixels, the
/// mouse geometry's units, whatever the window's DPI awareness.
fn physical_screen_point(window: HWND, mut point: POINT) -> Option<(i32, i32)> {
    unsafe {
        // Convert in the window's own coordinate space, then to physical.
        let context = GetWindowDpiAwarenessContext(window);
        let previous = SetThreadDpiAwarenessContext(context);
        let converted = ClientToScreen(window, &mut point).as_bool();
        SetThreadDpiAwarenessContext(previous);
        if !converted {
            return None;
        }
        if GetAwarenessFromDpiAwarenessContext(context) != DPI_AWARENESS_PER_MONITOR_AWARE {
            let _ = LogicalToPhysicalPointForPerMonitorDPI(Some(window), &mut point);
        }
    }
    Some((point.x, point.y))
}

/// The W3C `KeyboardEvent.code` of a hook key: from the scan code, which names
/// the physical key whatever the layout, with the virtual key for the few keys
/// whose scan codes are ambiguous or missing (injected keys may carry none).
fn code_for(vk: u32, scan: u32, extended: bool) -> Option<&'static str> {
    match vk {
        0x13 | 0x03 => return Some("Pause"), // VK_PAUSE, VK_CANCEL (Ctrl+Break)
        0x2C => return Some("PrintScreen"),  // VK_SNAPSHOT
        0x90 => return None,                 // VK_NUMLOCK shares Pause's scan code
        0xE7 => return None,                 // VK_PACKET: injected text, no key
        _ => {}
    }
    // The AltGr's synthetic LeftCtrl carries 0x21D; only the low byte names the key.
    let (scan, extended) = match scan & 0xFF {
        0 => {
            let mapped = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
            // Navigation keys share scan codes with the number pad; their
            // virtual keys mean the extended (navigation) key.
            let navigation = matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x6F | 0x5B..=0x5D);
            (mapped & 0xFF, extended || navigation || mapped >> 8 == 0xE0)
        }
        scan => (scan, extended),
    };
    scan_code(scan, extended)
}

/// Scan code set 1 to W3C codes (the Windows column of the UI Events
/// KeyboardEvent code table).
fn scan_code(scan: u32, extended: bool) -> Option<&'static str> {
    const LETTERS_Q: [&str; 10] = [
        "KeyQ", "KeyW", "KeyE", "KeyR", "KeyT", "KeyY", "KeyU", "KeyI", "KeyO", "KeyP",
    ];
    const LETTERS_A: [&str; 9] = [
        "KeyA", "KeyS", "KeyD", "KeyF", "KeyG", "KeyH", "KeyJ", "KeyK", "KeyL",
    ];
    const LETTERS_Z: [&str; 7] = ["KeyZ", "KeyX", "KeyC", "KeyV", "KeyB", "KeyN", "KeyM"];
    const DIGITS: [&str; 10] = [
        "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9",
        "Digit0",
    ];
    const F1_F10: [&str; 10] = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10"];
    const F13_F23: [&str; 11] = [
        "F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23",
    ];
    let pick = |plain: &'static str, with_e0: &'static str| if extended { with_e0 } else { plain };
    Some(match scan {
        0x01 => "Escape",
        0x02..=0x0B => DIGITS[(scan - 0x02) as usize],
        0x0C => "Minus",
        0x0D => "Equal",
        0x0E => "Backspace",
        0x0F => "Tab",
        0x10..=0x19 => LETTERS_Q[(scan - 0x10) as usize],
        0x1A => "BracketLeft",
        0x1B => "BracketRight",
        0x1C => pick("Enter", "NumpadEnter"),
        0x1D => pick("ControlLeft", "ControlRight"),
        0x1E..=0x26 => LETTERS_A[(scan - 0x1E) as usize],
        0x27 => "Semicolon",
        0x28 => "Quote",
        0x29 => "Backquote",
        0x2A => "ShiftLeft",
        0x2B => "Backslash",
        0x2C..=0x32 => LETTERS_Z[(scan - 0x2C) as usize],
        0x33 => "Comma",
        0x34 => "Period",
        0x35 => pick("Slash", "NumpadDivide"),
        0x36 => "ShiftRight",
        0x37 => pick("NumpadMultiply", "PrintScreen"),
        0x38 => pick("AltLeft", "AltRight"),
        0x39 => "Space",
        0x3B..=0x44 => F1_F10[(scan - 0x3B) as usize],
        0x47 => pick("Numpad7", "Home"),
        0x48 => pick("Numpad8", "ArrowUp"),
        0x49 => pick("Numpad9", "PageUp"),
        0x4A => "NumpadSubtract",
        0x4B => pick("Numpad4", "ArrowLeft"),
        0x4C => "Numpad5",
        0x4D => pick("Numpad6", "ArrowRight"),
        0x4E => "NumpadAdd",
        0x4F => pick("Numpad1", "End"),
        0x50 => pick("Numpad2", "ArrowDown"),
        0x51 => pick("Numpad3", "PageDown"),
        0x52 => pick("Numpad0", "Insert"),
        0x53 => pick("NumpadDecimal", "Delete"),
        0x56 => "IntlBackslash",
        0x57 => "F11",
        0x58 => "F12",
        0x59 => "NumpadEqual",
        0x5B if extended => "MetaLeft",
        0x5C if extended => "MetaRight",
        0x5D if extended => "ContextMenu",
        0x64..=0x6E => F13_F23[(scan - 0x64) as usize],
        0x73 => "IntlRo",
        0x76 => "F24",
        0x7D => "IntlYen",
        0x7E => "NumpadComma",
        // Caps Lock, Scroll Lock, IME and media keys are not recorded.
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_codes_name_physical_keys() {
        assert_eq!(code_for(0x50, 0x19, false), Some("KeyP"));
        assert_eq!(code_for(0x31, 0x02, false), Some("Digit1"));
        assert_eq!(code_for(0xBF, 0x35, false), Some("Slash"));
        assert_eq!(code_for(0x6F, 0x35, true), Some("NumpadDivide"));
        assert_eq!(code_for(0x0D, 0x1C, true), Some("NumpadEnter"));
        assert_eq!(code_for(0x26, 0x48, true), Some("ArrowUp"));
        assert_eq!(code_for(0x68, 0x48, false), Some("Numpad8"));
        assert_eq!(code_for(0x5B, 0x5B, true), Some("MetaLeft"));
        assert_eq!(code_for(0x74, 0x3F, false), Some("F5"));
        assert_eq!(code_for(0x7B, 0x58, false), Some("F12"));
        assert_eq!(code_for(0x13, 0x45, false), Some("Pause"));
        assert_eq!(code_for(0x90, 0x45, true), None, "Num Lock");
        assert_eq!(code_for(0x14, 0x3A, false), None, "Caps Lock");
        assert_eq!(code_for(0xE7, 0, false), None, "injected text");
        // AltGr: a synthetic LeftCtrl (scan 0x21D) and RightAlt.
        assert_eq!(code_for(0xA2, 0x21D, false), Some("ControlLeft"));
        assert_eq!(code_for(0xA5, 0x38, true), Some("AltRight"));
        // Every code the table produces is one the classifier knows.
        for scan in 0..0x80 {
            for extended in [false, true] {
                if let Some(code) = scan_code(scan, extended) {
                    assert!(key_spec(code).is_some(), "{code}");
                }
            }
        }
    }

    #[test]
    fn injected_keys_without_a_scan_code_use_the_virtual_key() {
        assert_eq!(code_for(0x41, 0, false), Some("KeyA")); // 'A'
        assert_eq!(code_for(0x2E, 0, false), Some("Delete")); // VK_DELETE, extended
    }
}
