use super::*;
use std::sync::atomic::AtomicU32;

/// A shell without a window, keys or real capture: recordings are synthetic files.
struct Fake {
    state: AppState,
    window: AtomicBool,
    keys: Mutex<(bool, bool)>,
    quits: AtomicU32,
    _dir: tempfile::TempDir,
}

impl Fake {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            state: AppState::new_test(dir.path().to_path_buf()),
            window: AtomicBool::new(false),
            keys: Mutex::new((false, false)),
            quits: AtomicU32::new(0),
            _dir: dir,
        }
    }
}

impl Host for Fake {
    fn state(&self) -> &AppState {
        &self.state
    }
    fn has_window(&self) -> bool {
        self.window.load(Ordering::SeqCst)
    }
    fn show(&self) -> Result<(), String> {
        self.window.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn set_keys(&self, record: bool, stop: bool) -> Result<(), String> {
        *self.keys.lock() = (record, stop);
        Ok(())
    }
    fn changed(&self) {}
    fn quit(&self) {
        self.quits.fetch_add(1, Ordering::SeqCst);
    }
}

fn take(keys: bool) -> Value {
    json!({
        "options": { "sourceId": "screen-main", "fps": 60, "resolution": "1080p", "gameMode": true },
        "partOf": "GTA 6",
        "keys": keys,
    })
}

fn ask(controller: &Arc<Controller<Fake>>, cmd: &str, more: Value) -> Value {
    let mut request = more;
    request["cmd"] = json!(cmd);
    controller.answer(&request.to_string())
}

fn ok(answer: Value) -> Value {
    assert!(answer.get("error").is_none(), "{answer}");
    answer["ok"].clone()
}

#[test]
fn the_editor_records_pauses_and_ends_a_part_of_its_video() {
    let c = Controller::new(Fake::new());
    assert_eq!(ok(ask(&c, "hello", json!({})))["protocol"], PROTOCOL);
    let devices = ok(ask(&c, "devices", json!({})));
    assert!(!devices["sources"].as_array().unwrap().is_empty());

    assert_eq!(ok(ask(&c, "status", json!({})))["state"], "idle");
    let started = ok(ask(&c, "start", take(true)));
    assert_eq!(started["state"], "recording");
    assert!(started["projectPath"]
        .as_str()
        .unwrap()
        .contains("GTA 6 - Part 1"));
    assert_eq!(*c.host.keys.lock(), (true, true));
    assert!(ask(&c, "start", take(true))["error"]
        .as_str()
        .unwrap()
        .contains("already"));

    assert_eq!(ok(ask(&c, "pause", json!({})))["state"], "paused");
    assert_eq!(ok(ask(&c, "resume", json!({})))["state"], "recording");
    let ended = ok(ask(&c, "stop", json!({})));
    assert!(ended["finished"]["projectPath"]
        .as_str()
        .unwrap()
        .contains("Part 1"));
    assert_eq!(*c.host.keys.lock(), (false, false));

    let next = ok(ask(&c, "start", take(false)));
    assert!(next["projectPath"].as_str().unwrap().contains("Part 2"));
    ok(ask(&c, "stop", json!({})));
}

#[test]
fn page_up_starts_the_armed_recording_again_and_again() {
    let c = Controller::new(Fake::new());
    c.press(Key::Record);
    assert!(!c.active(), "nothing armed, nothing recorded");
    ok(ask(&c, "arm", take(true)));
    // Page Down keeps working in other apps until there is something to end.
    assert_eq!(*c.host.keys.lock(), (true, false));
    for part in ["Part 1", "Part 2"] {
        c.press(Key::Record);
        let status = ok(ask(&c, "status", json!({})));
        assert_eq!(status["state"], "recording");
        assert!(status["projectPath"].as_str().unwrap().contains(part));
        assert_eq!(*c.host.keys.lock(), (true, true));
        c.press(Key::Record);
        assert_eq!(ok(ask(&c, "status", json!({})))["state"], "paused");
        c.press(Key::Stop);
        assert!(!c.active());
        assert_eq!(*c.host.keys.lock(), (true, false), "ready for the next");
    }
    ok(ask(&c, "disarm", json!({})));
    assert_eq!(*c.host.keys.lock(), (false, false));
}

/// The rule the split is for: the editor's end never ends a recording.
#[test]
fn a_recording_outlives_the_editor_and_can_be_ended_without_it() {
    // With the keys: no window in front of the game, and Page Down ends it.
    let c = Controller::new(Fake::new());
    c.hold();
    ok(ask(&c, "arm", take(true)));
    c.press(Key::Record);
    c.let_go();
    assert!(c.active(), "still recording");
    assert!(!c.host.has_window());
    assert_eq!(*c.host.keys.lock(), (true, true));
    c.quit_if_idle();
    assert_eq!(c.host.quits.load(Ordering::SeqCst), 0);
    c.press(Key::Stop);
    assert!(!c.active());
    assert_eq!(*c.host.keys.lock(), (false, false));
    c.quit_if_idle();
    // More than once when the quit after the grace period falls in here too.
    assert!(c.host.quits.load(Ordering::SeqCst) >= 1);

    // Without them: its own window opens, with the button to end it.
    let c = Controller::new(Fake::new());
    c.hold();
    ok(ask(&c, "start", take(false)));
    c.let_go();
    assert!(c.active() && c.host.has_window());
    c.quit_if_idle();
    assert_eq!(c.host.quits.load(Ordering::SeqCst), 0);
    ok(ask(&c, "stop", json!({})));
}

#[test]
fn one_editor_leaving_changes_nothing_while_another_is_there() {
    let c = Controller::new(Fake::new());
    c.hold();
    c.hold();
    ok(ask(&c, "arm", take(true)));
    c.let_go();
    assert!(c.owns_keys());
    c.quit_if_idle();
    assert_eq!(c.host.quits.load(Ordering::SeqCst), 0);
    c.let_go();
    assert!(!c.owns_keys());
}

#[test]
fn the_window_keeps_its_own_keys() {
    let c = Controller::new(Fake::new());
    ok(ask(&c, "arm", take(true)));
    ok(ask(&c, "show", json!({})));
    assert!(!c.owns_keys());
    assert!(ask(&c, "arm", take(true))["error"].is_string());
}

#[test]
fn an_unknown_request_is_refused_in_words() {
    let c = Controller::new(Fake::new());
    assert!(c.answer("{\"cmd\":\"format\"}")["error"].is_string());
    assert!(c.answer("not json")["error"].is_string());
}

/// Over a real pipe: requests are answered, and the editor's end closing is noticed.
#[cfg(windows)]
#[test]
fn the_pipe_answers_and_notices_the_editor_leaving() {
    use std::io::{Read, Write};
    let c = Controller::new(Fake::new());
    let name = format!(r"\\.\pipe\aeroshoot-control-test-{}", uuid::Uuid::new_v4());
    pipe::serve(name.clone(), c.clone()).unwrap();
    assert!(
        pipe::serve(name.clone(), Controller::new(Fake::new())).is_err(),
        "a second recorder took the pipe"
    );
    let hello = pipe::ask(&name, r#"{"cmd":"hello"}"#).unwrap();
    assert_eq!(hello["ok"]["protocol"], PROTOCOL);

    let mut held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&name)
        .unwrap();
    held.write_all(b"{\"cmd\":\"hold\"}\n").unwrap();
    let mut byte = [0u8; 1];
    while held.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {}
    assert_eq!(c.holders.load(Ordering::SeqCst), 1);
    let mut start = take(false);
    start["cmd"] = json!("start");
    assert!(pipe::ask(&name, &start.to_string()).unwrap()["ok"].is_object());
    drop(held);
    let left = std::time::Instant::now();
    while !c.host.has_window() && left.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(c.active() && c.host.has_window());
    assert_eq!(c.holders.load(Ordering::SeqCst), 0);
}
