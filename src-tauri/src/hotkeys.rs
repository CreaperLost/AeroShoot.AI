//! Global recording keys on Windows: Page Up starts, pauses and resumes; Page
//! Down stops. `RegisterHotKey` costs nothing between presses and works over
//! full-screen games, unlike a keyboard hook, which sees every key. While
//! registered, the key does not reach other apps, so Page Down is registered
//! only during a recording.
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT, VIRTUAL_KEY, VK_NEXT, VK_PRIOR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP, WM_HOTKEY,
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
            while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
                match message.message {
                    WM_HOTKEY => {
                        if let Some((action, _, _)) = KEYS.get(message.wParam.0) {
                            on_press(*action);
                        }
                    }
                    WM_APP => {
                        while let Ok((wanted, reply)) = receiver.try_recv() {
                            let _ = reply.send(apply(&mut registered, wanted));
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
    use std::time::Duration;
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
