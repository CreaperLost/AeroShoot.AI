//! Gameplay recorded by the NVIDIA app instead of AeroShoot. Windows' own
//! screen capture can miss the frames a game generates (DLSS, FSR); NVIDIA's
//! recorder is said to get them. AeroShoot records the camera, microphone and
//! game sound, starts and stops NVIDIA beside them, and afterwards adds the
//! gameplay to the project as its screen track.
pub mod align;
pub mod import;
#[cfg(target_os = "windows")]
pub mod nvidia;
#[cfg(not(target_os = "windows"))]
mod nvidia {
    //! The NVIDIA app exists only on Windows.
    use std::{collections::HashSet, path::Path, path::PathBuf};
    #[derive(Clone, Debug)]
    pub struct Recorder {
        pub folder: PathBuf,
        pub fps: Option<f32>,
    }
    impl Recorder {
        pub fn find() -> Result<Self, String> {
            Err("Recording with NVIDIA works only on Windows".into())
        }
        pub fn shortcut_name(&self) -> String {
            String::new()
        }
        pub fn press(&self) -> Result<(), String> {
            Self::find().map(|_| ())
        }
        pub fn videos(&self) -> HashSet<PathBuf> {
            HashSet::new()
        }
        pub fn is_recording(&self) -> bool {
            false
        }
    }
    pub fn in_use(_: &Path) -> bool {
        false
    }
}

use import::{Request, Step, Tools};
use nvidia::{in_use, Recorder};
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Starting NVIDIA. It normally takes half a second, but its first start can
/// stall for ten; it gives up on itself after five, and then shows a video for
/// a moment and deletes it. So a video counts once it has stayed.
#[derive(Clone, Copy)]
struct StartTiming {
    /// For the camera and sound to start first: they slow NVIDIA down.
    settle: Duration,
    /// Longer than a stalled start, which another press could end.
    appear: Duration,
    stay: Duration,
    poll: Duration,
    tries: u32,
}
const START: StartTiming = StartTiming {
    settle: Duration::from_millis(1_500),
    appear: Duration::from_secs(14),
    stay: Duration::from_secs(3),
    poll: Duration::from_millis(100),
    tries: 4,
};
/// Still writing this long after the shortcut: the press did not arrive.
const STOP_RETRY: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(90);
/// The lowest rate worth recording at.
const LOWEST_FPS: f32 = 29.0;

/// What the window shows before recording.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecorderCheck {
    pub shortcut: String,
    pub folder: String,
    /// The frame rate the gameplay gets in the project, set by NVIDIA's.
    pub fps: u64,
    /// Recording works, but not as well as it could.
    pub warning: Option<String>,
}

/// Whether gameplay can be recorded with NVIDIA on this computer.
pub fn check() -> Result<RecorderCheck, String> {
    let recorder = Recorder::find()?;
    Tools::find()?;
    Ok(RecorderCheck {
        shortcut: recorder.shortcut_name(),
        folder: recorder.folder.to_string_lossy().into_owned(),
        fps: import::steady_fps(recorder.fps.unwrap_or(60.0)),
        warning: recorder.fps.filter(|&fps| fps < LOWEST_FPS).map(|fps| {
            format!(
                "NVIDIA is set to {fps:.0} fps. Press Alt+Z in the game, open Settings, Video capture, and choose 30 or 60."
            )
        }),
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportState {
    #[default]
    Idle,
    /// NVIDIA is finishing its file.
    Waiting,
    Aligning,
    Converting,
    Done,
    Failed,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportStatus {
    pub state: ImportState,
    /// 0 to 1, while converting.
    pub progress: f64,
    pub project_path: Option<String>,
    /// NVIDIA's own file, which is never changed or deleted.
    pub video_path: Option<String>,
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

impl ImportStatus {
    fn is_busy(&self) -> bool {
        use ImportState::*;
        matches!(self.state, Waiting | Aligning | Converting)
    }
}

/// Checked before recording starts, so a problem stops nothing halfway.
pub struct Prepared {
    recorder: Recorder,
    size: (u32, u32),
}

struct Live {
    recorder: Recorder,
    size: (u32, u32),
    /// Videos that were there before.
    before: HashSet<PathBuf>,
    start: Arc<Mutex<StartState>>,
}

#[derive(Default)]
struct StartState {
    /// When the video was made, on the recording's clock.
    started_us: Option<i64>,
    last_press: Option<Instant>,
    /// The recording ended: do not start NVIDIA any more.
    stopping: bool,
}

/// Press the shortcut until NVIDIA keeps a video open. `Ok(None)` when the
/// recording ended first.
fn start_nvidia(
    recorder: &Recorder,
    before: &HashSet<PathBuf>,
    state: &Mutex<StartState>,
    timing: StartTiming,
    mut press: impl FnMut() -> Result<(), String>,
) -> Result<Option<PathBuf>, String> {
    std::thread::sleep(timing.settle);
    let mut given_up: HashSet<PathBuf> = HashSet::new();
    for _ in 0..timing.tries {
        {
            // Held while pressing, so stopping cannot come in between.
            let mut state = lock(state);
            if state.stopping {
                return Ok(None);
            }
            press()?;
            state.last_press = Some(Instant::now());
        }
        let pressed = Instant::now();
        let mut seen: Option<(PathBuf, Instant)> = None;
        loop {
            std::thread::sleep(timing.poll);
            if lock(state).stopping {
                return Ok(None);
            }
            if let Some((video, since)) = &seen {
                if !in_use(video) {
                    // Cancelled; NVIDIA is ready for another press.
                    given_up.insert(video.clone());
                    std::thread::sleep(timing.poll * 10);
                    break;
                }
                if since.elapsed() >= timing.stay {
                    return Ok(Some(video.clone()));
                }
            } else {
                let videos = recorder.videos();
                seen = videos
                    .into_iter()
                    .filter(|video| !before.contains(video) && !given_up.contains(video))
                    .find(|video| in_use(video))
                    .map(|video| (video, Instant::now()));
                if seen.is_none() && pressed.elapsed() >= timing.appear {
                    break;
                }
            }
        }
    }
    Err("NVIDIA did not start".into())
}

impl Live {
    fn new_videos(&self) -> Vec<PathBuf> {
        let now = self.recorder.videos();
        now.difference(&self.before).cloned().collect()
    }
}

/// A gameplay recording that was told to stop.
pub struct Finished {
    live: Live,
    /// The shortcut could not be pressed, or nothing was being recorded.
    problem: Option<String>,
}

#[derive(Default)]
pub struct Gameplay {
    live: Mutex<Option<Live>>,
    status: Arc<Mutex<ImportStatus>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Gameplay {
    pub fn status(&self) -> ImportStatus {
        lock(&self.status).clone()
    }

    pub fn is_importing(&self) -> bool {
        lock(&self.status).is_busy()
    }

    pub fn prepare(&self, size: (u32, u32)) -> Result<Prepared, String> {
        if self.is_importing() {
            return Err(
                "The last recording's gameplay is still being added. Wait until it is done.".into(),
            );
        }
        Tools::find()?;
        let recorder = Recorder::find()?;
        if recorder.is_recording() {
            // The shortcut would end it.
            return Err(format!(
                "NVIDIA is already recording. Stop it with {} first.",
                recorder.shortcut_name()
            ));
        }
        Ok(Prepared { recorder, size })
    }

    /// Start NVIDIA. `elapsed_us` is the recording's clock; `on_problem` hears
    /// if no video appears.
    pub fn begin(
        &self,
        prepared: Prepared,
        elapsed_us: impl Fn() -> u64 + Send + 'static,
        on_problem: impl FnOnce(String) + Send + 'static,
    ) {
        let Prepared { recorder, size } = prepared;
        *lock(&self.status) = ImportStatus::default();
        let live = Live {
            before: recorder.videos(),
            recorder,
            size,
            start: Arc::default(),
        };
        let (recorder, before) = (live.recorder.clone(), live.before.clone());
        let state = live.start.clone();
        *lock(&self.live) = Some(live);
        std::thread::spawn(move || {
            let shortcut = recorder.shortcut_name();
            match start_nvidia(&recorder, &before, &state, START, || recorder.press()) {
                Ok(Some(video)) => {
                    let age = std::fs::metadata(&video)
                        .and_then(|meta| meta.created())
                        .ok()
                        .and_then(|made| made.elapsed().ok())
                        .unwrap_or_default();
                    lock(&state).started_us = Some(elapsed_us() as i64 - age.as_micros() as i64);
                }
                Ok(None) => {}
                Err(error) => on_problem(format!(
                    "{error}: the game is NOT being recorded. Press {shortcut} in the game."
                )),
            }
        });
    }

    /// Stop NVIDIA, if it was started with the recording.
    pub fn finish(&self) -> Option<Finished> {
        let live = lock(&self.live).take()?;
        lock(&live.start).stopping = true;
        let videos = live.new_videos();
        let problem = if videos.iter().any(|video| in_use(video)) {
            live.recorder.press().err()
        } else if videos.is_empty() {
            // Pressing now could start a recording.
            Some(format!(
                "NVIDIA recorded no video. If it is still recording, stop it with {}, then choose its video here.",
                live.recorder.shortcut_name()
            ))
        } else {
            None
        };
        Some(Finished { live, problem })
    }

    /// Add what NVIDIA recorded to the finished project, in the background.
    pub fn import_finished(&self, finished: Finished, project: PathBuf) {
        self.spawn(project, move |status, project| {
            let Finished { live, problem } = finished;
            let video = match (wait_for_video(&live), problem) {
                (Ok(video), _) => video,
                (Err(_), Some(problem)) => return Err(problem),
                (Err(error), None) => return Err(error),
            };
            let started_us = lock(&live.start).started_us;
            run_import(status, project, &video, live.size, live.recorder.fps, started_us)
        });
    }

    /// Add a video the user chose.
    pub fn import_video(&self, project: PathBuf, video: PathBuf) -> Result<(), String> {
        if self.is_importing() {
            return Err("Gameplay is already being added".into());
        }
        self.spawn(project, move |status, project| {
            run_import(status, project, &video, (1920, 1080), None, None)
        });
        Ok(())
    }

    fn spawn(
        &self,
        project: PathBuf,
        work: impl FnOnce(&Mutex<ImportStatus>, &Path) -> Result<Vec<String>, String> + Send + 'static,
    ) {
        *lock(&self.status) = ImportStatus {
            state: ImportState::Waiting,
            project_path: Some(project.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let status = self.status.clone();
        std::thread::spawn(move || {
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&status, &project)))
                    .unwrap_or_else(|_| Err("Adding the gameplay failed unexpectedly".into()));
            let mut status = lock(&status);
            match result {
                Ok(warnings) => {
                    status.state = ImportState::Done;
                    status.warnings = warnings;
                }
                Err(error) => {
                    status.state = ImportState::Failed;
                    status.error = Some(error);
                }
            }
        });
    }
}

fn run_import(
    status: &Mutex<ImportStatus>,
    project: &Path,
    video: &Path,
    size: (u32, u32),
    recorded_fps: Option<f32>,
    started_us: Option<i64>,
) -> Result<Vec<String>, String> {
    lock(status).video_path = Some(video.to_string_lossy().into_owned());
    let request = Request {
        project,
        video,
        size,
        recorded_fps,
        started_us,
    };
    import::import(&Tools::find()?, &request, |step, progress| {
        let mut status = lock(status);
        status.state = match step {
            Step::Aligning => ImportState::Aligning,
            Step::Converting => ImportState::Converting,
        };
        status.progress = progress;
    })
}

/// NVIDIA's video once it is finished. A game that changes its window can
/// leave several: the largest is the one wanted.
fn wait_for_video(live: &Live) -> Result<PathBuf, String> {
    let size = |video: &PathBuf| std::fs::metadata(video).map_or(0, |meta| meta.len());
    let total = |videos: &[PathBuf]| videos.iter().map(size).sum::<u64>();
    let start = Instant::now();
    // Pressed so shortly before the end that its video is still to come.
    let starting = || {
        let last_press = lock(&live.start).last_press;
        last_press.is_some_and(|at| at.elapsed() < START.appear)
    };
    let mut pressed_again = false;
    let mut last = 0;
    loop {
        let videos = live.new_videos();
        if videos.is_empty() {
            if starting() {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            return Err("NVIDIA recorded no video".into());
        }
        let written = total(&videos);
        if !videos.iter().any(|video| in_use(video)) {
            return videos.into_iter().max_by_key(size).ok_or_else(String::new);
        }
        if start.elapsed() > STOP_TIMEOUT {
            return Err(format!(
                "NVIDIA is still recording. Stop it with {}, then choose its video here.",
                live.recorder.shortcut_name()
            ));
        }
        if start.elapsed() > STOP_RETRY && !pressed_again && written > last {
            // The file still grows, so this cannot start a new recording.
            pressed_again = true;
            live.recorder.press()?;
        }
        last = written;
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    const FAST: StartTiming = StartTiming {
        settle: Duration::ZERO,
        appear: Duration::from_millis(600),
        stay: Duration::from_millis(300),
        poll: Duration::from_millis(10),
        tries: 4,
    };

    fn recorder(folder: &Path) -> Recorder {
        Recorder {
            shortcut: vec![0x12, 0x78],
            folder: folder.into(),
            fps: None,
        }
    }

    #[test]
    fn presses_again_when_nvidia_cancels_or_ignores_it() {
        let folder = tempfile::tempdir().unwrap();
        let recorder = recorder(folder.path());
        let old = folder.path().join("old.mp4");
        std::fs::write(&old, "x").unwrap();
        let before = recorder.videos();
        let mut presses = 0;
        let mut open = None;
        let video = start_nvidia(&recorder, &before, &Mutex::default(), FAST, || {
            presses += 1;
            let path = folder.path().join(format!("{presses}.mp4"));
            match presses {
                // A stalled start: the video comes late and goes again.
                1 => {
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(200));
                        let file = std::fs::File::create(&path).unwrap();
                        std::thread::sleep(Duration::from_millis(100));
                        drop(file);
                        std::fs::remove_file(&path).unwrap();
                    });
                }
                2 => {}
                _ => open = Some(std::fs::File::create(&path).unwrap()),
            }
            Ok(())
        });
        assert_eq!(video, Ok(Some(folder.path().join("3.mp4"))));
        assert_eq!(presses, 3, "never pressed while it records");
        assert!(open.is_some());
    }

    #[test]
    fn gives_up_after_a_few_tries_and_never_starts_after_the_end() {
        let folder = tempfile::tempdir().unwrap();
        let recorder = recorder(folder.path());
        let mut presses = 0;
        let mut start = |state: StartState| {
            presses = 0;
            let state = Mutex::new(state);
            let result = start_nvidia(&recorder, &HashSet::new(), &state, FAST, || {
                presses += 1;
                Ok(())
            });
            (result, presses)
        };
        let (result, tries) = start(StartState::default());
        assert!(result.is_err() && tries == 4);
        let ended = StartState {
            stopping: true,
            ..Default::default()
        };
        assert_eq!(start(ended), (Ok(None), 0));
    }
}
