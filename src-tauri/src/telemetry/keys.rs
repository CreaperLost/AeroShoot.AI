//! Keyboard telemetry, `telemetry/keys.jsonl` version 1, as specified in
//! `docs/keyboard-telemetry.md` (the contract with the editor, which reads it).
//!
//! Both recorders feed key transitions into one `KeyTelemetry`: Windows from
//! its low-level hook, macOS from the Swift event tap as `NativeKeyInput`
//! lines. Privacy: typed text is never stored. Typing is counted; only
//! shortcuts name a key, and the platform is asked for a key's label only
//! when the key is written as a shortcut.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::Path;

pub const KEYS_VERSION: u32 = 1;
/// A typing run ends when no typing key goes down for this long.
pub const RUN_IDLE_US: u64 = 500_000;
/// Win/Cmd pressed and released alone within this time is a shortcut.
pub const META_TAP_MAX_US: u64 = 1_000_000;
/// A key-down for a key already down is auto-repeat, unless the previous
/// down is older than this: its key-up was then lost (for example to the
/// secure desktop), and this is a new press. Longer than the longest
/// auto-repeat delay Windows allows (1 s).
const REPEAT_WINDOW_US: u64 = 1_500_000;
const MAX_LABEL_CHARS: usize = 8;

pub const GAP_RECORDING_PAUSED: &str = "recording_paused";
pub const GAP_HOOK_UNAVAILABLE: &str = "hook_unavailable";
pub const GAP_QUEUE_OVERFLOW: &str = "queue_overflow";
pub const GAP_SECURE_INPUT: &str = "secure_input";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Macos,
}

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Macos => "macos",
        }
    }
}

/// Modifier keys held, left and right apart. The bits are part of the
/// macOS bridge contract (`held` in `NativeKeyInput::Key`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Held(pub u8);

impl Held {
    pub const NONE: Held = Held(0);
    pub const CTRL_LEFT: Held = Held(1);
    pub const CTRL_RIGHT: Held = Held(2);
    pub const ALT_LEFT: Held = Held(4);
    pub const ALT_RIGHT: Held = Held(8);
    pub const SHIFT_LEFT: Held = Held(16);
    pub const SHIFT_RIGHT: Held = Held(32);
    pub const META_LEFT: Held = Held(64);
    pub const META_RIGHT: Held = Held(128);
    pub const CTRL: Held = Held(1 | 2);
    pub const ALT: Held = Held(4 | 8);
    pub const SHIFT: Held = Held(16 | 32);
    pub const META: Held = Held(64 | 128);

    pub fn any(self, keys: Held) -> bool {
        self.0 & keys.0 != 0
    }

    pub fn with(self, keys: Held) -> Held {
        Held(self.0 | keys.0)
    }

    pub fn without(self, keys: Held) -> Held {
        Held(self.0 & !keys.0)
    }

    /// Names in the contract's order: `ctrl`, `alt`, `shift`, `meta`.
    fn names(self) -> Vec<String> {
        [
            (Self::CTRL, "ctrl"),
            (Self::ALT, "alt"),
            (Self::SHIFT, "shift"),
            (Self::META, "meta"),
        ]
        .into_iter()
        .filter(|(keys, _)| self.any(*keys))
        .map(|(_, name)| name.to_string())
        .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyClass {
    /// Ctrl, Alt, Shift or Win/Cmd.
    Modifier(Held),
    /// F1–F24: always a shortcut.
    Function,
    /// Characters and editing keys: typing unless Ctrl, Alt or Win/Cmd is held.
    Typing,
    /// Esc, PrtSc, Pause, Menu: a shortcut with Ctrl, Alt or Win/Cmd, else nothing.
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Label {
    /// Fixed English name.
    Named(&'static str),
    /// The character in the active layout; this US character when the layout
    /// gives none.
    Char(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub struct KeySpec {
    /// W3C `KeyboardEvent.code`.
    pub code: &'static str,
    pub class: KeyClass,
    pub label: Label,
}

macro_rules! keys {
    ($($code:literal => $class:expr, $label:expr;)*) => {
        &[$(KeySpec { code: $code, class: $class, label: $label }),*]
    };
}

use KeyClass::{Command, Function, Modifier, Typing};
use Label::{Char, Named};

/// Every key the recorder writes or counts. Keys not listed (Caps Lock, Num
/// Lock, media and IME keys, …) are ignored.
static KEYS: &[KeySpec] = keys! {
    "ControlLeft" => Modifier(Held::CTRL_LEFT), Named("");
    "ControlRight" => Modifier(Held::CTRL_RIGHT), Named("");
    "AltLeft" => Modifier(Held::ALT_LEFT), Named("");
    "AltRight" => Modifier(Held::ALT_RIGHT), Named("");
    "ShiftLeft" => Modifier(Held::SHIFT_LEFT), Named("");
    "ShiftRight" => Modifier(Held::SHIFT_RIGHT), Named("");
    "MetaLeft" => Modifier(Held::META_LEFT), Named("");
    "MetaRight" => Modifier(Held::META_RIGHT), Named("");
    "KeyA" => Typing, Char("A"); "KeyB" => Typing, Char("B"); "KeyC" => Typing, Char("C");
    "KeyD" => Typing, Char("D"); "KeyE" => Typing, Char("E"); "KeyF" => Typing, Char("F");
    "KeyG" => Typing, Char("G"); "KeyH" => Typing, Char("H"); "KeyI" => Typing, Char("I");
    "KeyJ" => Typing, Char("J"); "KeyK" => Typing, Char("K"); "KeyL" => Typing, Char("L");
    "KeyM" => Typing, Char("M"); "KeyN" => Typing, Char("N"); "KeyO" => Typing, Char("O");
    "KeyP" => Typing, Char("P"); "KeyQ" => Typing, Char("Q"); "KeyR" => Typing, Char("R");
    "KeyS" => Typing, Char("S"); "KeyT" => Typing, Char("T"); "KeyU" => Typing, Char("U");
    "KeyV" => Typing, Char("V"); "KeyW" => Typing, Char("W"); "KeyX" => Typing, Char("X");
    "KeyY" => Typing, Char("Y"); "KeyZ" => Typing, Char("Z");
    "Digit0" => Typing, Char("0"); "Digit1" => Typing, Char("1"); "Digit2" => Typing, Char("2");
    "Digit3" => Typing, Char("3"); "Digit4" => Typing, Char("4"); "Digit5" => Typing, Char("5");
    "Digit6" => Typing, Char("6"); "Digit7" => Typing, Char("7"); "Digit8" => Typing, Char("8");
    "Digit9" => Typing, Char("9");
    "Minus" => Typing, Char("-"); "Equal" => Typing, Char("=");
    "BracketLeft" => Typing, Char("["); "BracketRight" => Typing, Char("]");
    "Backslash" => Typing, Char("\\"); "Semicolon" => Typing, Char(";");
    "Quote" => Typing, Char("'"); "Backquote" => Typing, Char("`");
    "Comma" => Typing, Char(","); "Period" => Typing, Char("."); "Slash" => Typing, Char("/");
    "IntlBackslash" => Typing, Char("\\"); "IntlRo" => Typing, Char("\\"); "IntlYen" => Typing, Char("¥");
    "Numpad0" => Typing, Named("0"); "Numpad1" => Typing, Named("1"); "Numpad2" => Typing, Named("2");
    "Numpad3" => Typing, Named("3"); "Numpad4" => Typing, Named("4"); "Numpad5" => Typing, Named("5");
    "Numpad6" => Typing, Named("6"); "Numpad7" => Typing, Named("7"); "Numpad8" => Typing, Named("8");
    "Numpad9" => Typing, Named("9");
    "NumpadDecimal" => Typing, Named("."); "NumpadAdd" => Typing, Named("+");
    "NumpadSubtract" => Typing, Named("-"); "NumpadMultiply" => Typing, Named("*");
    "NumpadDivide" => Typing, Named("/"); "NumpadComma" => Typing, Named(",");
    "NumpadEqual" => Typing, Named("=");
    "Space" => Typing, Named("Space"); "Enter" => Typing, Named("Enter");
    "NumpadEnter" => Typing, Named("Enter"); "Tab" => Typing, Named("Tab");
    "Backspace" => Typing, Named("Backspace"); "Delete" => Typing, Named("Delete");
    "Insert" => Typing, Named("Insert");
    "ArrowUp" => Typing, Named("Up"); "ArrowDown" => Typing, Named("Down");
    "ArrowLeft" => Typing, Named("Left"); "ArrowRight" => Typing, Named("Right");
    "Home" => Typing, Named("Home"); "End" => Typing, Named("End");
    "PageUp" => Typing, Named("PgUp"); "PageDown" => Typing, Named("PgDn");
    "Escape" => Command, Named("Esc"); "PrintScreen" => Command, Named("PrtSc");
    "Pause" => Command, Named("Pause"); "ContextMenu" => Command, Named("Menu");
    "F1" => Function, Named("F1"); "F2" => Function, Named("F2"); "F3" => Function, Named("F3");
    "F4" => Function, Named("F4"); "F5" => Function, Named("F5"); "F6" => Function, Named("F6");
    "F7" => Function, Named("F7"); "F8" => Function, Named("F8"); "F9" => Function, Named("F9");
    "F10" => Function, Named("F10"); "F11" => Function, Named("F11"); "F12" => Function, Named("F12");
    "F13" => Function, Named("F13"); "F14" => Function, Named("F14"); "F15" => Function, Named("F15");
    "F16" => Function, Named("F16"); "F17" => Function, Named("F17"); "F18" => Function, Named("F18");
    "F19" => Function, Named("F19"); "F20" => Function, Named("F20"); "F21" => Function, Named("F21");
    "F22" => Function, Named("F22"); "F23" => Function, Named("F23"); "F24" => Function, Named("F24");
};

/// The recorded key with this W3C code, if it is one.
pub fn key_spec(code: &str) -> Option<&'static KeySpec> {
    KEYS.iter().find(|key| key.code == code)
}

/// A text caret position, normalized exactly like a mouse event under the
/// mouse stream's geometry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Caret {
    pub geometry_id: String,
    pub norm_x: f64,
    pub norm_y: f64,
}

impl Caret {
    /// The caret at screen point (`x`, `y`) in a source with these bounds
    /// (same units), or `None` outside the source.
    pub fn in_source(
        geometry_id: &str,
        bounds: (f64, f64, f64, f64),
        x: f64,
        y: f64,
    ) -> Option<Self> {
        let (left, top, width, height) = bounds;
        let norm_x = (x - left) / width;
        let norm_y = (y - top) / height;
        let inside = (0.0..1.0).contains(&norm_x) && (0.0..1.0).contains(&norm_y);
        // Four decimals is well under a pixel on an 8K source.
        let round = |value: f64| (value * 10_000.0).round() / 10_000.0;
        inside.then(|| Self {
            geometry_id: geometry_id.to_string(),
            norm_x: round(norm_x),
            norm_y: round(norm_y),
        })
    }

    fn is_valid(&self) -> bool {
        !self.geometry_id.is_empty()
            && self.geometry_id.len() <= 128
            && (0.0..1.0).contains(&self.norm_x)
            && (0.0..1.0).contains(&self.norm_y)
    }
}

/// What a recorder knows about the key's surroundings, asked only when needed.
pub trait KeyContext {
    /// The key's character in the active layout with modifiers cleared. Asked
    /// only for a key written as a shortcut.
    fn label(&mut self) -> Option<String>;
    /// The text caret, when the OS reports one inside the recorded source.
    fn caret(&mut self) -> Option<Caret>;
    /// Whether the window receiving the key is in the recorded source.
    fn focus_inside_source(&mut self) -> Option<bool>;
}

/// No label, caret or focus information.
pub struct NoContext;

impl KeyContext for NoContext {
    fn label(&mut self) -> Option<String> {
        None
    }
    fn caret(&mut self) -> Option<Caret> {
        None
    }
    fn focus_inside_source(&mut self) -> Option<bool> {
        None
    }
}

/// One physical key transition.
#[derive(Clone, Copy, Debug)]
pub struct KeyEvent {
    /// Recording-clock microseconds.
    pub t_us: u64,
    /// W3C code; `None` for keys with no code (ignored).
    pub code: Option<&'static str>,
    pub down: bool,
    /// Modifiers held at the event, not counting this key itself.
    pub held: Held,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KeyKind {
    Capture {
        platform: String,
        shortcuts: bool,
        typing: bool,
        caret: bool,
    },
    Shortcut {
        modifiers: Vec<String>,
        code: Option<String>,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focus_inside_source: Option<bool>,
    },
    Typing {
        start_us: u64,
        end_us: u64,
        keys: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caret_start: Option<Caret>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caret_end: Option<Caret>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focus_inside_source: Option<bool>,
    },
    Gap {
        reason: String,
        start_us: u64,
        end_us: u64,
        dropped_events: u64,
    },
}

/// One line of `keys.jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyRecord {
    pub version: u32,
    pub seq: u64,
    pub t_us: u64,
    #[serde(flatten)]
    pub kind: KeyKind,
}

struct Run {
    start_us: u64,
    end_us: u64,
    keys: u32,
    caret_start: Option<Caret>,
    caret_end: Option<Caret>,
    focus: Option<bool>,
}

/// The contract's rules: which key-downs are shortcuts, which are typing,
/// and when runs and gaps end. Records come out of `drain` in write order.
pub struct KeyClassifier {
    platform: Platform,
    paused_since: Option<u64>,
    lost_since: Option<u64>,
    run: Option<Run>,
    /// Keys down, with their latest key-down time.
    pressed: HashMap<&'static str, u64>,
    /// Win/Cmd went down alone at this time and nothing followed yet.
    meta_tap: Option<u64>,
    /// The recorder's own hotkeys: (modifier names, code).
    own_hotkeys: Vec<(Vec<String>, &'static str)>,
    out: Vec<(u64, KeyKind)>,
}

impl KeyClassifier {
    pub fn new(platform: Platform) -> Self {
        Self {
            platform,
            paused_since: None,
            lost_since: None,
            run: None,
            pressed: HashMap::new(),
            meta_tap: None,
            own_hotkeys: Vec::new(),
            out: Vec::new(),
        }
    }

    /// Never write this shortcut: one of the recorder's own hotkeys.
    /// `modifiers` uses the contract's names (`ctrl`, `alt`, `shift`, `meta`).
    pub fn ignore_hotkey(&mut self, modifiers: &[&str], code: &'static str) {
        let held = modifiers.iter().fold(Held::NONE, |held, name| {
            held.with(match *name {
                "ctrl" => Held::CTRL,
                "alt" => Held::ALT,
                "shift" => Held::SHIFT,
                "meta" => Held::META,
                _ => Held::NONE,
            })
        });
        self.own_hotkeys.push((held.names(), code));
    }

    pub fn drain(&mut self) -> Vec<(u64, KeyKind)> {
        std::mem::take(&mut self.out)
    }

    fn recording(&self) -> bool {
        self.paused_since.is_none() && self.lost_since.is_none()
    }

    /// Modifiers that make a shortcut. Windows reports AltGr as LeftCtrl plus
    /// RightAlt; keys typed with it are typing, so both are dropped.
    fn effective(&self, held: Held) -> Held {
        let alt_gr = self.platform == Platform::Windows
            && held.any(Held::CTRL_LEFT)
            && held.any(Held::ALT_RIGHT)
            && !held.any(Held::CTRL_RIGHT)
            && !held.any(Held::ALT_LEFT);
        if alt_gr {
            held.without(Held::CTRL.with(Held::ALT))
        } else {
            held
        }
    }

    pub fn key(&mut self, event: KeyEvent, context: &mut dyn KeyContext) {
        let Some(spec) = event.code.and_then(key_spec) else {
            // Ignored keys still break a lone Win/Cmd tap.
            if event.down {
                self.meta_tap = None;
            }
            return;
        };
        if !event.down {
            self.pressed.remove(spec.code);
            let meta = matches!(spec.class, Modifier(held) if held.any(Held::META));
            if let (true, Some(down)) = (meta, self.meta_tap.take()) {
                if event.t_us.saturating_sub(down) <= META_TAP_MAX_US && self.recording() {
                    let focus = context.focus_inside_source();
                    self.out.push((
                        event.t_us,
                        KeyKind::Shortcut {
                            modifiers: vec!["meta".into()],
                            code: None,
                            label: String::new(),
                            focus_inside_source: focus,
                        },
                    ));
                }
            }
            return;
        }
        if let Some(previous) = self.pressed.insert(spec.code, event.t_us) {
            if event.t_us.saturating_sub(previous) < REPEAT_WINDOW_US {
                return;
            }
        }
        if let Modifier(held) = spec.class {
            // Only Win/Cmd going down alone, while recording, can become a tap.
            let alone = held.any(Held::META) && event.held == Held::NONE;
            self.meta_tap = (alone && self.recording()).then_some(event.t_us);
            return;
        }
        self.meta_tap = None;
        if !self.recording() {
            return;
        }
        let held = self.effective(event.held);
        let with_command_modifier = held.any(Held::CTRL.with(Held::ALT).with(Held::META));
        if spec.class == Function || with_command_modifier {
            let modifiers = held.names();
            if self
                .own_hotkeys
                .iter()
                .any(|(names, code)| *names == modifiers && *code == spec.code)
            {
                return;
            }
            let label = match spec.label {
                Named(name) => name.to_string(),
                Char(fallback) => context
                    .label()
                    .and_then(|label| clean_label(&label))
                    .unwrap_or_else(|| fallback.to_string()),
            };
            let focus = context.focus_inside_source();
            self.out.push((
                event.t_us,
                KeyKind::Shortcut {
                    modifiers,
                    code: Some(spec.code.to_string()),
                    label,
                    focus_inside_source: focus,
                },
            ));
        } else if spec.class == Typing {
            self.type_key(event.t_us, context);
        }
    }

    fn type_key(&mut self, time: u64, context: &mut dyn KeyContext) {
        if self
            .run
            .as_ref()
            .is_some_and(|run| time.saturating_sub(run.end_us) >= RUN_IDLE_US)
        {
            self.end_run();
        }
        let caret = context.caret();
        match &mut self.run {
            Some(run) => {
                run.keys += 1;
                run.end_us = run.end_us.max(time);
                run.caret_end = caret;
            }
            None => {
                let focus = context.focus_inside_source();
                self.run = Some(Run {
                    start_us: time,
                    end_us: time,
                    keys: 1,
                    caret_start: caret.clone(),
                    caret_end: caret,
                    focus,
                });
            }
        }
    }

    fn end_run(&mut self) {
        if let Some(run) = self.run.take() {
            self.out.push((
                run.end_us,
                KeyKind::Typing {
                    start_us: run.start_us,
                    end_us: run.end_us,
                    keys: run.keys,
                    caret_start: run.caret_start,
                    caret_end: run.caret_end,
                    focus_inside_source: run.focus,
                },
            ));
        }
    }

    /// Ends a run that has been idle for `RUN_IDLE_US` by `now`.
    pub fn tick(&mut self, now: u64) {
        if self
            .run
            .as_ref()
            .is_some_and(|run| now.saturating_sub(run.end_us) >= RUN_IDLE_US)
        {
            self.end_run();
        }
    }

    pub fn set_paused(&mut self, paused: bool, now: u64) {
        match (paused, self.paused_since) {
            (true, None) => {
                self.end_run();
                self.meta_tap = None;
                self.paused_since = Some(now);
            }
            (false, Some(start)) => {
                self.paused_since = None;
                self.push_gap(GAP_RECORDING_PAUSED, start, now, 0);
            }
            _ => {}
        }
    }

    /// Keys may have been missed from `start` to `end`.
    pub fn gap(&mut self, reason: &str, start: u64, end: u64, dropped: u64) {
        self.end_run();
        if reason == GAP_QUEUE_OVERFLOW {
            // Lost key-ups would make the next press look like auto-repeat.
            self.pressed.clear();
            self.meta_tap = None;
        }
        self.push_gap(reason, start, end, dropped);
    }

    fn push_gap(&mut self, reason: &str, start: u64, end: u64, dropped: u64) {
        self.out.push((
            end,
            KeyKind::Gap {
                reason: reason.to_string(),
                start_us: start.min(end),
                end_us: end,
                dropped_events: dropped,
            },
        ));
    }

    /// The hook or event tap stopped delivering keys at `now`.
    pub fn hook_lost(&mut self, now: u64) {
        self.end_run();
        self.meta_tap = None;
        self.lost_since.get_or_insert(now);
    }

    /// Keys are delivered again from `now`.
    pub fn hook_restored(&mut self, now: u64) {
        if let Some(start) = self.lost_since.take() {
            self.pressed.clear();
            self.push_gap(GAP_HOOK_UNAVAILABLE, start, now, 0);
        }
    }

    /// Recording stopped at `now`: close the run and any open gap.
    pub fn finish(&mut self, now: u64) {
        self.end_run();
        if let Some(start) = self.paused_since.take() {
            self.push_gap(GAP_RECORDING_PAUSED, start, now, 0);
        }
        if let Some(start) = self.lost_since.take() {
            self.push_gap(GAP_HOOK_UNAVAILABLE, start, now, 0);
        }
    }
}

/// A shortcut label from the layout: one short printable string, letters in
/// upper case. Control characters and whitespace are not labels.
fn clean_label(label: &str) -> Option<String> {
    let label = label.to_uppercase();
    let printable = !label.is_empty()
        && label.chars().count() <= MAX_LABEL_CHARS
        && label.chars().all(|c| !c.is_control() && !c.is_whitespace());
    printable.then_some(label)
}

/// Writes `telemetry/keys.jsonl` and numbers its records.
pub struct KeysLogger {
    file: BufWriter<File>,
    next_seq: u64,
}

impl KeysLogger {
    /// Like the mouse stream: a fresh file in a fresh project, never appended
    /// to and never through a symlinked telemetry directory.
    pub fn create(root: &Path) -> Result<Self, String> {
        let dir = root.join("telemetry");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        if std::fs::symlink_metadata(&dir)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err("Telemetry directory is a symlink".into());
        }
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(dir.join("keys.jsonl"))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            file: BufWriter::new(file),
            next_seq: 0,
        })
    }

    pub fn write(&mut self, t_us: u64, kind: KeyKind) -> Result<(), String> {
        let record = KeyRecord {
            version: KEYS_VERSION,
            seq: self.next_seq,
            t_us,
            kind,
        };
        serde_json::to_writer(&mut self.file, &record).map_err(|e| e.to_string())?;
        self.file.write_all(b"\n").map_err(|e| e.to_string())?;
        self.next_seq += 1;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<(), String> {
        self.file.flush().map_err(|e| e.to_string())
    }

    pub fn finish(&mut self) -> Result<(), String> {
        self.file
            .flush()
            .and_then(|_| self.file.get_ref().sync_all())
            .map_err(|e| e.to_string())
    }
}

/// The classifier writing to `keys.jsonl`. Every call writes what it decided.
pub struct KeyTelemetry {
    classifier: KeyClassifier,
    logger: KeysLogger,
}

impl KeyTelemetry {
    /// Creates the file and writes the `capture` record. `caret` says whether
    /// caret positions can be reported (they need the mouse stream's geometry).
    pub fn create(root: &Path, platform: Platform, caret: bool) -> Result<Self, String> {
        let mut logger = KeysLogger::create(root)?;
        logger.write(
            0,
            KeyKind::Capture {
                platform: platform.name().into(),
                shortcuts: true,
                typing: true,
                caret,
            },
        )?;
        logger.flush()?;
        Ok(Self {
            classifier: KeyClassifier::new(platform),
            logger,
        })
    }

    fn write_out(&mut self) -> Result<(), String> {
        for (time, kind) in self.classifier.drain() {
            self.logger.write(time, kind)?;
        }
        Ok(())
    }

    pub fn key(&mut self, event: KeyEvent, context: &mut dyn KeyContext) -> Result<(), String> {
        self.classifier.key(event, context);
        self.write_out()
    }

    pub fn tick(&mut self, now: u64) -> Result<(), String> {
        self.classifier.tick(now);
        self.write_out()
    }

    pub fn set_paused(&mut self, paused: bool, now: u64) -> Result<(), String> {
        self.classifier.set_paused(paused, now);
        self.write_out()
    }

    pub fn gap(&mut self, reason: &str, start: u64, end: u64, dropped: u64) -> Result<(), String> {
        self.classifier.gap(reason, start, end, dropped);
        self.write_out()
    }

    pub fn hook_lost(&mut self, now: u64) -> Result<(), String> {
        self.classifier.hook_lost(now);
        self.write_out()
    }

    pub fn hook_restored(&mut self, now: u64) -> Result<(), String> {
        self.classifier.hook_restored(now);
        self.write_out()
    }

    pub fn flush(&mut self) -> Result<(), String> {
        self.logger.flush()
    }

    pub fn finish(&mut self, now: u64) -> Result<(), String> {
        self.classifier.finish(now);
        self.write_out()?;
        self.logger.finish()
    }

    /// Applies one line from the macOS event tap (`NativeKeyInput`).
    pub fn apply_native(&mut self, json: &str) -> Result<(), String> {
        if json.len() > 4_096 {
            return Err("Oversized keyboard record".into());
        }
        let input: NativeKeyInput = serde_json::from_str(json).map_err(|e| e.to_string())?;
        match input {
            NativeKeyInput::Key {
                t_us,
                code,
                down,
                held,
                label,
                caret,
                focus_inside_source,
            } => {
                let code = code.as_deref().and_then(key_spec).map(|spec| spec.code);
                let mut context = Resolved {
                    label,
                    caret: caret.filter(Caret::is_valid),
                    focus: focus_inside_source,
                };
                let event = KeyEvent {
                    t_us,
                    code,
                    down,
                    held: Held(held),
                };
                self.key(event, &mut context)
            }
            NativeKeyInput::Paused { t_us, paused } => self.set_paused(paused, t_us),
            NativeKeyInput::Gap {
                reason,
                start_us,
                end_us,
                dropped_events,
            } => {
                if ![GAP_QUEUE_OVERFLOW, GAP_SECURE_INPUT].contains(&reason.as_str())
                    || start_us > end_us
                {
                    return Err("Invalid keyboard gap".into());
                }
                self.gap(&reason, start_us, end_us, dropped_events)
            }
            NativeKeyInput::HookLost { t_us } => self.hook_lost(t_us),
            NativeKeyInput::HookRestored { t_us } => self.hook_restored(t_us),
            NativeKeyInput::Tick { t_us } => {
                self.tick(t_us)?;
                self.flush()
            }
            NativeKeyInput::Finish { t_us } => self.finish(t_us),
        }
    }
}

/// One line from the macOS event tap to `KeyTelemetry::apply_native`. The
/// tap resolves label, caret and focus itself, at the key's time; it sends a
/// label only while Ctrl, Option or Cmd is held.
#[derive(Debug, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum NativeKeyInput {
    Key {
        t_us: u64,
        code: Option<String>,
        down: bool,
        held: u8,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        caret: Option<Caret>,
        #[serde(default)]
        focus_inside_source: Option<bool>,
    },
    Paused {
        t_us: u64,
        paused: bool,
    },
    Gap {
        reason: String,
        start_us: u64,
        end_us: u64,
        #[serde(default)]
        dropped_events: u64,
    },
    HookLost {
        t_us: u64,
    },
    HookRestored {
        t_us: u64,
    },
    /// Periodic: ends idle runs and flushes the file.
    Tick {
        t_us: u64,
    },
    /// Recording stopped: closes the run and open gaps, and syncs the file.
    Finish {
        t_us: u64,
    },
}

/// Context the macOS tap resolved in advance.
struct Resolved {
    label: Option<String>,
    caret: Option<Caret>,
    focus: Option<bool>,
}

impl KeyContext for Resolved {
    fn label(&mut self) -> Option<String> {
        self.label.take()
    }
    fn caret(&mut self) -> Option<Caret> {
        self.caret.clone()
    }
    fn focus_inside_source(&mut self) -> Option<bool> {
        self.focus
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Records context requests, to prove labels are only asked for shortcuts.
    #[derive(Default)]
    struct Probe {
        label: Option<String>,
        caret_x: f64,
        label_requests: u32,
    }

    impl KeyContext for Probe {
        fn label(&mut self) -> Option<String> {
            self.label_requests += 1;
            self.label.clone()
        }
        fn caret(&mut self) -> Option<Caret> {
            self.caret_x += 0.01;
            Some(Caret {
                geometry_id: "mouse-g1".into(),
                norm_x: self.caret_x,
                norm_y: 0.5,
            })
        }
        fn focus_inside_source(&mut self) -> Option<bool> {
            Some(true)
        }
    }

    struct Keys {
        classifier: KeyClassifier,
        probe: Probe,
    }

    impl Keys {
        fn windows() -> Self {
            Self::on(Platform::Windows)
        }

        fn on(platform: Platform) -> Self {
            Self {
                classifier: KeyClassifier::new(platform),
                probe: Probe::default(),
            }
        }

        fn event(&mut self, t_ms: u64, code: &str, down: bool, held: Held) {
            let event = KeyEvent {
                t_us: t_ms * 1000,
                code: key_spec(code).map(|spec| spec.code),
                down,
                held,
            };
            self.classifier.key(event, &mut self.probe);
        }

        fn down(&mut self, t_ms: u64, code: &str, held: Held) {
            self.event(t_ms, code, true, held);
        }

        fn up(&mut self, t_ms: u64, code: &str, held: Held) {
            self.event(t_ms, code, false, held);
        }

        fn tap(&mut self, t_ms: u64, code: &str, held: Held) {
            self.down(t_ms, code, held);
            self.up(t_ms + 30, code, held);
        }

        fn records(&mut self) -> Vec<(u64, KeyKind)> {
            self.classifier.drain()
        }
    }

    fn shortcut(modifiers: &[&str], code: &str, label: &str) -> KeyKind {
        KeyKind::Shortcut {
            modifiers: modifiers.iter().map(|m| m.to_string()).collect(),
            code: Some(code.into()),
            label: label.into(),
            focus_inside_source: Some(true),
        }
    }

    fn typing_keys(records: &[(u64, KeyKind)]) -> Vec<u32> {
        records
            .iter()
            .filter_map(|(_, kind)| match kind {
                KeyKind::Typing { keys, .. } => Some(*keys),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn ctrl_alt_or_meta_with_a_key_is_a_shortcut() {
        let mut keys = Keys::windows();
        keys.probe.label = Some("p".into());
        let ctrl_shift = Held::CTRL_LEFT.with(Held::SHIFT_LEFT);
        keys.down(0, "ControlLeft", Held::NONE);
        keys.down(10, "ShiftLeft", Held::CTRL_LEFT);
        keys.tap(20, "KeyP", ctrl_shift);
        keys.tap(100, "Tab", Held::ALT_LEFT);
        keys.tap(200, "ArrowLeft", Held::META_RIGHT);
        keys.tap(300, "Escape", Held::CTRL_RIGHT);
        assert_eq!(
            keys.records(),
            vec![
                (20_000, shortcut(&["ctrl", "shift"], "KeyP", "P")),
                (100_000, shortcut(&["alt"], "Tab", "Tab")),
                (200_000, shortcut(&["meta"], "ArrowLeft", "Left")),
                (300_000, shortcut(&["ctrl"], "Escape", "Esc")),
            ]
        );
    }

    #[test]
    fn function_keys_are_shortcuts_alone_or_with_modifiers() {
        let mut keys = Keys::windows();
        keys.tap(0, "F5", Held::NONE);
        keys.tap(100, "F12", Held::SHIFT_LEFT);
        assert_eq!(
            keys.records(),
            vec![
                (0, shortcut(&[], "F5", "F5")),
                (100_000, shortcut(&["shift"], "F12", "F12")),
            ]
        );
        assert_eq!(keys.probe.label_requests, 0, "named keys need no layout");
    }

    #[test]
    fn typing_is_counted_and_never_labelled() {
        let mut keys = Keys::windows();
        keys.probe.label = Some("x".into());
        for (i, code) in ["KeyH", "KeyI", "Space", "Digit1", "Backspace", "Enter"]
            .iter()
            .enumerate()
        {
            keys.tap(i as u64 * 100, code, Held::NONE);
        }
        keys.tap(700, "Slash", Held::SHIFT_LEFT);
        keys.classifier.tick(10_000_000);
        let records = keys.records();
        assert_eq!(typing_keys(&records), vec![7]);
        assert_eq!(keys.probe.label_requests, 0);
        let text = serde_json::to_string(&records).unwrap();
        assert!(!text.contains("label") && !text.contains("KeyH"), "{text}");
    }

    #[test]
    fn alt_gr_is_typing_never_a_shortcut() {
        // Greek or German layout: AltGr arrives as LeftCtrl + RightAlt.
        let mut keys = Keys::windows();
        let alt_gr = Held::CTRL_LEFT.with(Held::ALT_RIGHT);
        keys.down(0, "ControlLeft", Held::NONE);
        keys.down(0, "AltRight", Held::CTRL_LEFT);
        keys.tap(10, "KeyE", alt_gr); // € on Greek and German layouts
        keys.tap(100, "KeyQ", alt_gr.with(Held::SHIFT_LEFT));
        keys.up(200, "AltRight", Held::CTRL_LEFT);
        keys.up(200, "ControlLeft", Held::NONE);
        keys.classifier.tick(1_000_000);
        let records = keys.records();
        assert_eq!(typing_keys(&records), vec![2]);
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(keys.probe.label_requests, 0);
    }

    #[test]
    fn alt_gr_with_win_is_still_a_shortcut_without_ctrl_alt() {
        let mut keys = Keys::windows();
        keys.tap(
            0,
            "KeyE",
            Held::CTRL_LEFT.with(Held::ALT_RIGHT).with(Held::META_LEFT),
        );
        assert_eq!(keys.records(), vec![(0, shortcut(&["meta"], "KeyE", "E"))]);
    }

    #[test]
    fn real_ctrl_alt_is_a_shortcut() {
        let mut keys = Keys::windows();
        keys.tap(0, "Delete", Held::CTRL_LEFT.with(Held::ALT_LEFT));
        keys.tap(100, "KeyT", Held::CTRL_RIGHT.with(Held::ALT_RIGHT));
        let records = keys.records();
        assert_eq!(records.len(), 2);
        assert!(
            matches!(&records[0].1, KeyKind::Shortcut { modifiers, .. } if modifiers == &["ctrl", "alt"])
        );
        // macOS has no AltGr: Control + right Option is a shortcut there.
        let mut mac = Keys::on(Platform::Macos);
        mac.tap(0, "KeyE", Held::CTRL_LEFT.with(Held::ALT_RIGHT));
        assert_eq!(mac.records().len(), 1);
    }

    #[test]
    fn layout_labels_are_upper_case_and_fall_back_to_the_key() {
        let mut keys = Keys::windows();
        keys.probe.label = Some("ψ".into()); // Greek layout, C key
        keys.tap(0, "KeyC", Held::CTRL_LEFT);
        keys.probe.label = None; // a key the layout has no character for
        keys.tap(100, "Slash", Held::CTRL_LEFT);
        keys.probe.label = Some("\r".into());
        keys.tap(200, "KeyM", Held::CTRL_LEFT);
        assert_eq!(
            keys.records(),
            vec![
                (0, shortcut(&["ctrl"], "KeyC", "Ψ")),
                (100_000, shortcut(&["ctrl"], "Slash", "/")),
                (200_000, shortcut(&["ctrl"], "KeyM", "M")),
            ]
        );
    }

    #[test]
    fn lone_win_tap_is_a_shortcut_at_release() {
        let mut keys = Keys::windows();
        keys.down(0, "MetaLeft", Held::NONE);
        keys.down(300, "MetaLeft", Held::NONE); // auto-repeat while held
        keys.up(400, "MetaLeft", Held::NONE);
        assert_eq!(
            keys.records(),
            vec![(
                400_000,
                KeyKind::Shortcut {
                    modifiers: vec!["meta".into()],
                    code: None,
                    label: String::new(),
                    focus_inside_source: Some(true),
                }
            )]
        );
    }

    #[test]
    fn win_tap_needs_no_other_key_and_one_second() {
        let mut keys = Keys::windows();
        // Win + E: the shortcut only, no lone tap at release.
        keys.down(0, "MetaLeft", Held::NONE);
        keys.tap(100, "KeyE", Held::META_LEFT);
        keys.up(200, "MetaLeft", Held::NONE);
        assert_eq!(keys.records().len(), 1);
        // Held too long.
        keys.down(1_000, "MetaRight", Held::NONE);
        keys.up(2_100, "MetaRight", Held::NONE);
        // Another modifier joined.
        keys.down(3_000, "MetaLeft", Held::NONE);
        keys.down(3_100, "ShiftLeft", Held::META_LEFT);
        keys.up(3_150, "ShiftLeft", Held::META_LEFT);
        keys.up(3_200, "MetaLeft", Held::NONE);
        // Ctrl was already held.
        keys.down(4_000, "MetaLeft", Held::CTRL_LEFT);
        keys.up(4_100, "MetaLeft", Held::CTRL_LEFT);
        // Lone Ctrl, Alt and Shift taps are nothing.
        keys.tap(5_000, "ControlLeft", Held::NONE);
        keys.tap(5_100, "AltLeft", Held::NONE);
        keys.tap(5_200, "ShiftRight", Held::NONE);
        assert_eq!(keys.records(), vec![]);
    }

    #[test]
    fn auto_repeat_counts_once() {
        let mut keys = Keys::windows();
        keys.down(0, "KeyZ", Held::CTRL_LEFT);
        for t in (500..1500).step_by(33) {
            keys.down(t, "KeyZ", Held::CTRL_LEFT);
        }
        keys.up(1500, "KeyZ", Held::CTRL_LEFT);
        assert_eq!(keys.records().len(), 1, "one Ctrl+Z for a held Z");
        keys.down(2_000, "Backspace", Held::NONE);
        for t in (2_400..4_000).step_by(33) {
            keys.down(t, "Backspace", Held::NONE);
        }
        keys.up(4_000, "Backspace", Held::NONE);
        keys.classifier.tick(5_000_000);
        assert_eq!(typing_keys(&keys.records()), vec![1]);
    }

    #[test]
    fn a_lost_key_up_does_not_swallow_later_presses() {
        let mut keys = Keys::windows();
        keys.down(0, "KeyA", Held::NONE); // its key-up never arrives
        keys.down(3_000, "KeyA", Held::NONE);
        keys.classifier.tick(10_000_000);
        assert_eq!(typing_keys(&keys.records()), vec![1, 1]);
    }

    #[test]
    fn runs_split_after_500_ms_without_typing() {
        let mut keys = Keys::windows();
        keys.tap(0, "KeyA", Held::NONE);
        keys.tap(499, "KeyB", Held::NONE);
        keys.tap(998, "KeyC", Held::NONE); // 499 ms after B: same run
        keys.tap(1_498, "KeyD", Held::NONE); // 500 ms after C: new run
        keys.classifier.tick(1_997_000);
        assert_eq!(keys.records().len(), 1, "the first run ended at D");
        keys.classifier.tick(1_998_000);
        let records = keys.classifier.drain();
        assert_eq!(typing_keys(&records), vec![1]);
        // The first run: written when D arrived, timed at its last key.
        let mut keys = Keys::windows();
        keys.tap(0, "KeyA", Held::NONE);
        keys.tap(400, "KeyB", Held::NONE);
        keys.tap(1_000, "KeyC", Held::NONE);
        let records = keys.records();
        let (
            time,
            KeyKind::Typing {
                start_us,
                end_us,
                keys: count,
                caret_start,
                caret_end,
                focus_inside_source,
            },
        ) = &records[0]
        else {
            panic!("{records:?}")
        };
        assert_eq!(
            (*time, *start_us, *end_us, *count),
            (400_000, 0, 400_000, 2)
        );
        assert_eq!(caret_start.as_ref().unwrap().norm_x, 0.01);
        assert_eq!(caret_end.as_ref().unwrap().norm_x, 0.02);
        assert_eq!(*focus_inside_source, Some(true));
    }

    #[test]
    fn a_shortcut_inside_a_run_does_not_end_it() {
        let mut keys = Keys::windows();
        keys.tap(0, "KeyA", Held::NONE);
        keys.tap(100, "KeyS", Held::CTRL_LEFT);
        keys.tap(200, "KeyB", Held::NONE);
        keys.classifier.tick(1_000_000);
        let records = keys.records();
        assert_eq!(records.len(), 2);
        assert!(matches!(records[0].1, KeyKind::Shortcut { .. }));
        assert!(matches!(
            records[1],
            (
                200_000,
                KeyKind::Typing {
                    keys: 2,
                    start_us: 0,
                    ..
                }
            )
        ));
    }

    #[test]
    fn pause_ends_the_run_and_writes_a_gap_on_resume() {
        let mut keys = Keys::windows();
        keys.tap(0, "KeyA", Held::NONE);
        keys.classifier.set_paused(true, 100_000);
        keys.tap(200, "KeyB", Held::NONE);
        keys.tap(300, "KeyS", Held::CTRL_LEFT);
        keys.down(400, "MetaLeft", Held::NONE);
        keys.classifier.set_paused(false, 1_000_000);
        keys.up(1_100, "MetaLeft", Held::NONE);
        keys.tap(1_200, "KeyC", Held::NONE);
        keys.classifier.finish(2_000_000);
        assert_eq!(
            keys.records(),
            vec![
                (
                    0,
                    KeyKind::Typing {
                        start_us: 0,
                        end_us: 0,
                        keys: 1,
                        caret_start: keys_caret(0.01),
                        caret_end: keys_caret(0.01),
                        focus_inside_source: Some(true),
                    }
                ),
                (
                    1_000_000,
                    KeyKind::Gap {
                        reason: "recording_paused".into(),
                        start_us: 100_000,
                        end_us: 1_000_000,
                        dropped_events: 0,
                    }
                ),
                (
                    1_200_000,
                    KeyKind::Typing {
                        start_us: 1_200_000,
                        end_us: 1_200_000,
                        keys: 1,
                        caret_start: keys_caret(0.02),
                        caret_end: keys_caret(0.02),
                        focus_inside_source: Some(true),
                    }
                ),
            ]
        );
    }

    fn keys_caret(x: f64) -> Option<Caret> {
        Some(Caret {
            geometry_id: "mouse-g1".into(),
            norm_x: x,
            norm_y: 0.5,
        })
    }

    #[test]
    fn stop_while_paused_or_unhooked_closes_the_gaps() {
        let mut keys = Keys::windows();
        keys.classifier.hook_lost(0);
        keys.tap(100, "KeyA", Held::NONE);
        keys.classifier.set_paused(true, 500_000);
        keys.classifier.finish(900_000);
        let reasons: Vec<_> = keys
            .records()
            .into_iter()
            .map(|(time, kind)| match kind {
                KeyKind::Gap {
                    reason, start_us, ..
                } => (reason, start_us, time),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            reasons,
            vec![
                ("recording_paused".into(), 500_000, 900_000),
                ("hook_unavailable".into(), 0, 900_000),
            ]
        );
    }

    #[test]
    fn overflow_gap_ends_the_run_and_resets_key_state() {
        let mut keys = Keys::windows();
        keys.down(0, "KeyA", Held::NONE);
        keys.classifier.gap(GAP_QUEUE_OVERFLOW, 0, 100_000, 7);
        keys.down(200, "KeyA", Held::NONE); // up was lost: a new press
        keys.classifier.finish(300_000);
        let records = keys.records();
        assert_eq!(typing_keys(&records), vec![1, 1]);
        assert!(matches!(
            &records[1].1,
            KeyKind::Gap {
                dropped_events: 7,
                ..
            }
        ));
    }

    #[test]
    fn own_hotkeys_and_ignored_keys_write_nothing() {
        let mut keys = Keys::windows();
        keys.classifier.ignore_hotkey(&["ctrl", "shift"], "KeyR");
        keys.tap(0, "KeyR", Held::CTRL_RIGHT.with(Held::SHIFT_LEFT));
        keys.tap(100, "CapsLock", Held::CTRL_LEFT);
        keys.tap(200, "Escape", Held::NONE);
        keys.tap(300, "Escape", Held::SHIFT_LEFT);
        keys.tap(400, "MediaPlayPause", Held::NONE);
        keys.classifier.tick(10_000_000);
        assert_eq!(keys.records(), vec![]);
        keys.tap(11_000, "KeyR", Held::CTRL_LEFT);
        assert_eq!(keys.records().len(), 1, "Ctrl+R alone is not the hotkey");
    }

    #[test]
    fn caret_outside_the_source_is_omitted() {
        let bounds = (-1920.0, 0.0, 1920.0, 1080.0);
        let caret = Caret::in_source("mouse-g2", bounds, -960.0, 540.0).unwrap();
        assert_eq!((caret.norm_x, caret.norm_y), (0.5, 0.5));
        assert!(Caret::in_source("mouse-g2", bounds, 10.0, 540.0).is_none());
    }

    fn written(dir: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(dir.join("telemetry/keys.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn every_record_kind_has_the_contract_shape() {
        let dir = tempfile::tempdir().unwrap();
        let mut telemetry = KeyTelemetry::create(dir.path(), Platform::Windows, true).unwrap();
        let mut probe = Probe {
            label: Some("p".into()),
            ..Probe::default()
        };
        let mut key = |telemetry: &mut KeyTelemetry, t_us, code, held| {
            let code = key_spec(code).map(|spec| spec.code);
            for down in [true, false] {
                let event = KeyEvent {
                    t_us,
                    code,
                    down,
                    held,
                };
                telemetry.key(event, &mut probe).unwrap();
            }
        };
        key(
            &mut telemetry,
            8_412_000,
            "KeyP",
            Held::CTRL_LEFT.with(Held::SHIFT_RIGHT),
        );
        key(&mut telemetry, 12_010_000, "KeyA", Held::NONE);
        key(&mut telemetry, 12_400_000, "KeyB", Held::NONE);
        telemetry.tick(16_000_000).unwrap();
        telemetry.set_paused(true, 42_000_000).unwrap();
        telemetry.set_paused(false, 61_000_000).unwrap();
        telemetry
            .gap(GAP_QUEUE_OVERFLOW, 61_900_000, 62_000_000, 3)
            .unwrap();
        telemetry.finish(70_000_000).unwrap();
        let records = written(dir.path());
        assert_eq!(
            records[0],
            json!({"version":1,"seq":0,"t_us":0,"kind":"capture","platform":"windows","shortcuts":true,"typing":true,"caret":true})
        );
        assert_eq!(
            records[1],
            json!({"version":1,"seq":1,"t_us":8_412_000,"kind":"shortcut","modifiers":["ctrl","shift"],"code":"KeyP","label":"P","focus_inside_source":true})
        );
        assert_eq!(
            records[2],
            json!({"version":1,"seq":2,"t_us":12_400_000,"kind":"typing","start_us":12_010_000,"end_us":12_400_000,"keys":2,
                "caret_start":{"geometry_id":"mouse-g1","norm_x":0.01,"norm_y":0.5},
                "caret_end":{"geometry_id":"mouse-g1","norm_x":0.02,"norm_y":0.5},"focus_inside_source":true})
        );
        assert_eq!(
            records[3],
            json!({"version":1,"seq":3,"t_us":61_000_000,"kind":"gap","reason":"recording_paused","start_us":42_000_000,"end_us":61_000_000,"dropped_events":0})
        );
        assert_eq!(
            records[4],
            json!({"version":1,"seq":4,"t_us":62_000_000,"kind":"gap","reason":"queue_overflow","start_us":61_900_000,"end_us":62_000_000,"dropped_events":3})
        );
        assert_eq!(records.len(), 5);
        // Field order follows the contract's examples.
        let text = std::fs::read_to_string(dir.path().join("telemetry/keys.jsonl")).unwrap();
        assert!(text
            .starts_with(r#"{"version":1,"seq":0,"t_us":0,"kind":"capture","platform":"windows""#));
        // Optional fields are omitted, not null.
        let mut bare = KeyClassifier::new(Platform::Macos);
        bare.key(
            KeyEvent {
                t_us: 0,
                code: Some("KeyA"),
                down: true,
                held: Held::NONE,
            },
            &mut NoContext,
        );
        bare.finish(1);
        let (_, kind) = bare.drain().remove(0);
        let value = serde_json::to_value(kind).unwrap();
        assert_eq!(
            value,
            json!({"kind":"typing","start_us":0,"end_us":0,"keys":1})
        );
    }

    #[test]
    fn a_meta_tap_is_written_with_a_null_code() {
        let dir = tempfile::tempdir().unwrap();
        let mut telemetry = KeyTelemetry::create(dir.path(), Platform::Macos, false).unwrap();
        for down in [true, false] {
            let event = KeyEvent {
                t_us: 5_000,
                code: Some("MetaLeft"),
                down,
                held: Held::NONE,
            };
            telemetry.key(event, &mut NoContext).unwrap();
        }
        telemetry.finish(6_000).unwrap();
        let records = written(dir.path());
        assert_eq!(records[0]["platform"], "macos");
        assert_eq!(records[0]["caret"], false);
        assert_eq!(
            records[1],
            json!({"version":1,"seq":1,"t_us":5_000,"kind":"shortcut","modifiers":["meta"],"code":null,"label":""})
        );
    }

    #[test]
    fn hook_unavailable_gap_runs_to_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let mut telemetry = KeyTelemetry::create(dir.path(), Platform::Windows, false).unwrap();
        telemetry.hook_lost(0).unwrap();
        telemetry.finish(9_000_000).unwrap();
        assert_eq!(
            written(dir.path())[1],
            json!({"version":1,"seq":1,"t_us":9_000_000,"kind":"gap","reason":"hook_unavailable","start_us":0,"end_us":9_000_000,"dropped_events":0})
        );
    }

    #[test]
    fn native_input_from_the_macos_tap() {
        let dir = tempfile::tempdir().unwrap();
        let mut telemetry = KeyTelemetry::create(dir.path(), Platform::Macos, true).unwrap();
        let lines = [
            r#"{"record":"key","t_us":1000,"code":"MetaLeft","down":true,"held":0}"#,
            r#"{"record":"key","t_us":2000,"code":"KeyK","down":true,"held":64,"label":"k","focus_inside_source":false}"#,
            r#"{"record":"key","t_us":3000,"code":"KeyK","down":false,"held":64}"#,
            r#"{"record":"key","t_us":4000,"code":"MetaLeft","down":false,"held":0}"#,
            r#"{"record":"key","t_us":10000,"code":"KeyQ","down":true,"held":0,"label":"q","caret":{"geometry_id":"mouse-g1","norm_x":0.25,"norm_y":0.75}}"#,
            r#"{"record":"key","t_us":20000,"code":"Unidentified","down":true,"held":0}"#,
            r#"{"record":"tick","t_us":600000}"#,
            r#"{"record":"gap","reason":"secure_input","start_us":700000,"end_us":800000}"#,
            r#"{"record":"paused","t_us":900000,"paused":true}"#,
            r#"{"record":"paused","t_us":950000,"paused":false}"#,
            r#"{"record":"hook_lost","t_us":960000}"#,
            r#"{"record":"hook_restored","t_us":970000}"#,
            r#"{"record":"paused","t_us":990000,"paused":true}"#,
        ];
        for line in lines {
            telemetry.apply_native(line).unwrap();
        }
        assert!(telemetry
            .apply_native(r#"{"record":"gap","reason":"recording_paused","start_us":0,"end_us":1}"#)
            .is_err());
        assert!(telemetry
            .apply_native(r#"{"record":"key","t_us":1}"#)
            .is_err());
        assert!(telemetry
            .apply_native(r#"{"record":"typed_text","t_us":1}"#)
            .is_err());
        telemetry
            .apply_native(r#"{"record":"finish","t_us":1000000}"#)
            .unwrap();
        let records = written(dir.path());
        let kinds: Vec<_> = records
            .iter()
            .map(|r| r["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["capture", "shortcut", "typing", "gap", "gap", "gap", "gap"]
        );
        assert_eq!(records[1]["label"], "K");
        assert_eq!(records[1]["focus_inside_source"], false);
        assert_eq!(records[2]["keys"], 1);
        assert_eq!(records[2]["caret_start"]["norm_x"], 0.25);
        assert_eq!(records[3]["reason"], "secure_input");
        assert_eq!(records[4]["reason"], "recording_paused");
        assert_eq!(records[5]["reason"], "hook_unavailable");
        // Stopped while paused: the pause gap runs to the stop.
        assert_eq!(records[6]["reason"], "recording_paused");
        assert_eq!(records[6]["end_us"], 1_000_000);
        let text = std::fs::read_to_string(dir.path().join("telemetry/keys.jsonl")).unwrap();
        assert!(
            !text.contains("\"Q\"") && !text.contains("\"q\""),
            "typed key leaked: {text}"
        );
    }

    #[test]
    fn existing_keys_file_is_never_appended_to() {
        let dir = tempfile::tempdir().unwrap();
        KeyTelemetry::create(dir.path(), Platform::Windows, true).unwrap();
        assert!(KeyTelemetry::create(dir.path(), Platform::Windows, true).is_err());
    }
}
