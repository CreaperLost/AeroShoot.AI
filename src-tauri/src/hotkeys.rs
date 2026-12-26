//! Global recording keys on Windows: Page Up starts, pauses and resumes; Page
//! Down stops. `RegisterHotKey` works over full-screen games, unlike a keyboard
//! hook, which slows every key down. While registered, the key does not reach
//! other apps, so Page Down is registered only during a recording.
//!
//! Windows delivers a hotkey only while no other modifier is held, and a game
//! can turn hotkeys off. Players hold Shift or Ctrl all the time, so while the
//! keys are registered their state is also looked at a few times a second.
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT, VIRTUAL_KEY, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetMessageW, GetWindowRect, KillTimer, PeekMessageW, PostThreadMessageW,
    SetTimer, MSG, PM_NOREMOVE, WM_APP, WM_HOTKEY, WM_TIMER,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    /// Start, or pause and resume the running recording.
    Record,
    Stop,
}

impl HotkeyAction {
    pub fn name(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::Stop => "stop",
        }
    }
}

const KEYS: [(HotkeyAction, VIRTUAL_KEY, &str); 2] = [
    (HotkeyAction::Record, VK_PRIOR, "Page Up"),
    (HotkeyAction::Stop, VK_NEXT, "Page Down"),
];

const LOOK_EVERY_MS: u32 = 30;
/// Both ways notice the same press within this time.
const SAME_PRESS: Duration = Duration::from_millis(400);

/// Makes one press of the two ways it can be noticed.
#[derive(Default)]
struct Presses {
    down: [bool; 2],
    last: [Option<Instant>; 2],
}

impl Presses {
    /// Whether a noticed press is a new one.
    fn is_new(&mut self, id: usize, now: Instant) -> bool {
        let new = self.last[id].is_none_or(|last| now.duration_since(last) >= SAME_PRESS);
        if new {
            self.last[id] = Some(now);
        }
        new
    }

    /// The key as just seen; whether it went down since the last look.
    fn went_down(&mut self, id: usize, down: bool) -> bool {
        let before = std::mem::replace(&mut self.down[id], down);
        down && !before
    }
}

fn is_down(key: VIRTUAL_KEY) -> bool {
    let state = unsafe { GetAsyncKeyState(i32::from(key.0)) };
    state < 0
}

fn modifier_held() -> bool {
    [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
        .into_iter()
        .any(is_down)
}

/// The window in front covers its whole display, as a game does. Elsewhere
/// Ctrl+Page Up and the like belong to the app, such as a browser's tabs.
fn full_screen_in_front() -> bool {
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() {
        return false;
    }
    let mut rect = RECT::default();
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    let known = unsafe { GetWindowRect(window, &mut rect) }.is_ok()
        && unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool();
    let display = info.rcMonitor;
    known
        && rect.left <= display.left
        && rect.top <= display.top
        && rect.right >= display.right
        && rect.bottom >= display.bottom
}

type Request = ([bool; 2], Sender<Result<(), String>>);

struct Worker {
    thread_id: u32,
    requests: Sender<Request>,
}

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);

/// Register exactly the given keys. `on_press` is kept from the first call.
pub fn set(
    record: bool,
    stop: bool,
    on_press: impl Fn(HotkeyAction) + Send + 'static,
) -> Result<(), String> {
    let mut guard = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        if !record && !stop {
            return Ok(());
        }
        *guard = Some(start(on_press)?);
    }
    let worker = guard.as_ref().expect("started above");
    let (reply, result) = mpsc::channel();
    let gone = |_| "The hotkey thread stopped".to_string();
    worker
        .requests
        .send(([record, stop], reply))
        .map_err(|_| gone(()))?;
    unsafe { PostThreadMessageW(worker.thread_id, WM_APP, WPARAM(0), LPARAM(0)) }
        .map_err(|e| e.to_string())?;
    result.recv().map_err(|_| gone(()))?
}

/// Hotkeys belong to the thread that registers them, which needs a message loop.
fn start(on_press: impl Fn(HotkeyAction) + Send + 'static) -> Result<Worker, String> {
    let (requests, receiver) = mpsc::channel::<Request>();
    let (ready_tx, ready_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("aeroshoot-hotkeys".into())
        .spawn(move || {
            let mut message = MSG::default();
            // Creates the message queue before anyone posts to it.
            let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
            let _ = ready_tx.send(unsafe { GetCurrentThreadId() });
            let mut registered = [false; 2];
            let mut presses = Presses::default();
            let mut timer = 0;
            while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
                match message.message {
                    WM_HOTKEY => {
                        let id = message.wParam.0;
                        if let Some((action, _, _)) = KEYS.get(id) {
                            if presses.is_new(id, Instant::now()) {
                                on_press(*action);
                            }
                        }
                    }
                    WM_TIMER => {
                        for (id, (action, key, _)) in KEYS.iter().enumerate() {
                            if presses.went_down(id, is_down(*key))
                                && registered[id]
                                && (!modifier_held() || full_screen_in_front())
                                && presses.is_new(id, Instant::now())
                            {
                                on_press(*action);
                            }
                        }
                    }
                    WM_APP => {
                        while let Ok((wanted, reply)) = receiver.try_recv() {
                            let _ = reply.send(apply(&mut registered, wanted));
                        }
                        let look = registered.contains(&true);
                        if look && timer == 0 {
                            timer = unsafe { SetTimer(None, 0, LOOK_EVERY_MS, None) };
                        } else if !look && timer != 0 {
                            let _ = unsafe { KillTimer(None, timer) };
                            timer = 0;
                        }
                    }
                    _ => {}
                }
            }
        })
        .map_err(|e| format!("Could not start the hotkey thread: {e}"))?;
    let thread_id = ready_rx.recv().map_err(|e| e.to_string())?;
    Ok(Worker {
        thread_id,
        requests,
    })
}

fn apply(registered: &mut [bool; 2], wanted: [bool; 2]) -> Result<(), String> {
    let mut taken = Vec::new();
    for (id, (_, key, name)) in KEYS.iter().enumerate() {
        if wanted[id] && !registered[id] {
            let result = unsafe { RegisterHotKey(None, id as i32, MOD_NOREPEAT, u32::from(key.0)) };
            registered[id] = result.is_ok();
            if result.is_err() {
                taken.push(*name);
            }
        } else if !wanted[id] && registered[id] {
            let _ = unsafe { UnregisterHotKey(None, id as i32) };
            registered[id] = false;
        }
    }
    if taken.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} is used by another app as a hotkey",
            taken.join(" and ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    };

    fn tap(key: VIRTUAL_KEY) {
        let event = |flags: KEYBD_EVENT_FLAGS| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: key,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let events = [event(KEYBD_EVENT_FLAGS(0)), event(KEYEVENTF_KEYUP)];
        unsafe { SendInput(&events, std::mem::size_of::<INPUT>() as i32) };
    }

    #[test]
    fn one_press_noticed_twice_counts_once() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut presses = Presses::default();
        assert!(presses.went_down(0, true) && presses.is_new(0, start));
        assert!(!presses.is_new(0, after(30)), "the hotkey for that press");
        assert!(!presses.went_down(0, true), "still held");
        assert!(presses.is_new(1, after(40)), "the other key is separate");
        assert!(!presses.went_down(0, false));
        assert!(presses.went_down(0, true) && presses.is_new(0, after(900)));
    }

    #[test]
    #[ignore = "presses Page Up and Page Down on the real desktop"]
    fn real_presses_arrive_only_while_registered() {
        let (tx, presses) = mpsc::channel();
        let wait = Duration::from_secs(2);
        set(true, true, move |action| {
            let _ = tx.send(action);
        })
        .unwrap();
        tap(VK_PRIOR);
        assert_eq!(presses.recv_timeout(wait), Ok(HotkeyAction::Record));
        tap(VK_NEXT);
        assert_eq!(presses.recv_timeout(wait), Ok(HotkeyAction::Stop));

        // Another owner is reported by name, then the key can be taken again.
        set(false, false, |_| {}).unwrap();
        let id = 100;
        unsafe { RegisterHotKey(None, id, MOD_NOREPEAT, u32::from(VK_PRIOR.0)) }.unwrap();
        assert!(set(true, false, |_| {}).unwrap_err().contains("Page Up"));
        unsafe { UnregisterHotKey(None, id) }.unwrap();
        set(true, false, |_| {}).unwrap();
        set(false, false, |_| {}).unwrap();
    }
}
