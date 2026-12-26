//! The NVIDIA app's recorder (formerly ShadowPlay). It has no interface for
//! other apps, so it is driven by its own record shortcut, which toggles. To
//! never press it the wrong way round, its video file is watched: it appears
//! when recording starts and is closed when it ends.
use std::collections::HashSet;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_ANY};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
};

const KEY: PCWSTR = w!(r"SOFTWARE\NVIDIA Corporation\Global\ShadowPlay\NVSPCAPS");
/// Alt+F9, what the app uses until it is changed.
const DEFAULT_SHORTCUT: [u16; 2] = [0x12, 0x78];

#[derive(Clone, Debug, PartialEq)]
pub struct Recorder {
    /// Virtual key codes, pressed together.
    pub shortcut: Vec<u16>,
    pub folder: PathBuf,
    pub fps: Option<f32>,
}

fn value(name: &str) -> Option<Vec<u8>> {
    let name = HSTRING::from(name);
    let mut size = 0u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            &name,
            RRF_RT_ANY,
            None,
            None,
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    let mut data = vec![0u8; size as usize];
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            &name,
            RRF_RT_ANY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    data.truncate(size as usize);
    Some(data)
}

fn number(name: &str) -> Option<u32> {
    Some(u32::from_le_bytes(value(name)?.get(..4)?.try_into().ok()?))
}

fn text(name: &str) -> Option<String> {
    let units: Vec<u16> = value(name)?
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16(&units).ok().filter(|s| !s.is_empty())
}

impl Recorder {
    /// The app's settings, or why it cannot record.
    pub fn find() -> Result<Self, String> {
        let folder = text("DefaultPathW")
            .ok_or("The NVIDIA app's recorder was not found. Install the NVIDIA app and turn on NVIDIA Overlay in its settings.")?;
        if number("IsShadowPlayEnabledUser") == Some(0) {
            return Err("NVIDIA Overlay is off. Turn it on in the NVIDIA app's settings.".into());
        }
        let count = number("ManualHKeyCount").unwrap_or(0).min(4);
        let keys: Vec<u16> = (0..count)
            .filter_map(|i| number(&format!("ManualHKey{i}")))
            .filter_map(|key| u16::try_from(key).ok())
            .collect();
        Ok(Self {
            shortcut: if keys.is_empty() {
                DEFAULT_SHORTCUT.to_vec()
            } else {
                keys
            },
            folder: folder.into(),
            fps: number("RecordingFPS")
                .map(f32::from_bits)
                .filter(|f| (1.0..=1000.0).contains(f)),
        })
    }

    pub fn shortcut_name(&self) -> String {
        let names: Vec<String> = self.shortcut.iter().map(|&key| key_name(key)).collect();
        names.join("+")
    }

    /// Start or stop recording, as if the user pressed the shortcut.
    pub fn press(&self) -> Result<(), String> {
        let send = |key: u16, flags: KEYBD_EVENT_FLAGS| {
            let event = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(key),
                        wScan: unsafe { MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC) } as u16,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            };
            let sent = unsafe { SendInput(&[event], std::mem::size_of::<INPUT>() as i32) } == 1;
            std::thread::sleep(Duration::from_millis(30));
            sent
        };
        let down = self
            .shortcut
            .iter()
            .all(|&key| send(key, KEYBD_EVENT_FLAGS(0)));
        // Always let go, also after a failure.
        for &key in self.shortcut.iter().rev() {
            send(key, KEYEVENTF_KEYUP);
        }
        if down {
            Ok(())
        } else {
            Err(format!(
                "Windows did not let AeroShoot press {}",
                self.shortcut_name()
            ))
        }
    }

    /// Every video in the recording folder, which has a folder per game.
    pub fn videos(&self) -> HashSet<PathBuf> {
        let mut found = HashSet::new();
        list_videos(&self.folder, 2, &mut found);
        found
    }

    /// A recording is already running.
    pub fn is_recording(&self) -> bool {
        self.videos()
            .iter()
            .any(|video| recently_written(video) && in_use(video))
    }
}

fn list_videos(folder: &Path, depth: u32, found: &mut HashSet<PathBuf>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() && depth > 0 {
            list_videos(&path, depth - 1, found);
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
        {
            found.insert(path);
        }
    }
}

fn recently_written(path: &Path) -> bool {
    // An open file's date may lag behind, so look at when it was made too.
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let recent = |time: std::io::Result<std::time::SystemTime>| {
        time.ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(12 * 3_600))
    };
    recent(meta.modified()) || recent(meta.created())
}

/// Some program has the file open.
pub fn in_use(path: &Path) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

fn key_name(key: u16) -> String {
    match key {
        0x10 => "Shift".into(),
        0x11 => "Ctrl".into(),
        0x12 => "Alt".into(),
        0x70..=0x87 => format!("F{}", key - 0x6f),
        0x30..=0x39 | 0x41..=0x5a => char::from(key as u8).to_string(),
        _ => format!("key {key}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_new_videos_and_knows_when_one_is_open() {
        let folder = tempfile::tempdir().unwrap();
        let recorder = Recorder {
            shortcut: DEFAULT_SHORTCUT.to_vec(),
            folder: folder.path().into(),
            fps: None,
        };
        assert_eq!(recorder.shortcut_name(), "Alt+F9");
        let game = folder.path().join("Some Game");
        std::fs::create_dir(&game).unwrap();
        std::fs::write(game.join("notes.txt"), "x").unwrap();
        assert!(recorder.videos().is_empty());
        let video = game.join("Some Game 1.mp4");
        let open = std::fs::File::create(&video).unwrap();
        assert_eq!(recorder.videos(), HashSet::from([video.clone()]));
        assert!(in_use(&video) && recorder.is_recording());
        drop(open);
        assert!(!in_use(&video) && !recorder.is_recording());
    }

    #[test]
    #[ignore = "reads this computer's NVIDIA app settings"]
    fn reads_the_real_settings() {
        let recorder = Recorder::find().unwrap();
        println!(
            "{recorder:?} {} recording: {}",
            recorder.shortcut_name(),
            recorder.is_recording()
        );
        assert!(recorder.shortcut.len() >= 2);
    }
}
