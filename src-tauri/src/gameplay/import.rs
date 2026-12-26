//! Turns a gameplay video into the screen track of a finished recording:
//! steady 30 or 60 fps, on the recording's clock, in segments like the recorder's
//! own. The gameplay video itself is only read.
use super::align::{self, Alignment};
use crate::capture::{compute_source_geometry, CaptureSource, CaptureSourceType, FitMode};
use crate::project::{
    build_capture_qualification_report, save_capture_qualification_report, JournalRecord,
    PauseInterval, ProjectBundle, TrackDescriptor, TrackType,
};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// As long as the recorder's own segments.
const SEGMENT_SECONDS: u64 = 55;
/// Offsets tried when only the sound tells how the two belong together.
const SEARCH_US: i64 = 180_000_000;
/// FFmpeg reports progress twice a second; this long without any is a hang.
const STALLED: Duration = Duration::from_secs(120);
/// Missing gameplay shorter than this is not worth a warning.
const NOTICEABLE_US: i64 = 3_000_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Aligning,
    Converting,
}

pub struct Request<'a> {
    pub project: &'a Path,
    pub video: &'a Path,
    pub size: (u32, u32),
    /// The frame rate NVIDIA was set to; the video's own if not known.
    pub recorded_fps: Option<f32>,
    /// About when the video started on the recording's clock, if known.
    pub started_us: Option<i64>,
}

/// The programs that read and write video.
#[derive(Clone, Debug)]
pub struct Tools {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

impl Tools {
    /// AeroEdits installs FFmpeg; otherwise one on the PATH is used.
    pub fn find() -> Result<Self, String> {
        let exe = std::env::consts::EXE_SUFFIX;
        let (ffmpeg, ffprobe) = (format!("ffmpeg{exe}"), format!("ffprobe{exe}"));
        let editor = dirs::data_local_dir().map(|dir| dir.join("aeroedits"));
        let path = std::env::var_os("PATH").unwrap_or_default();
        editor
            .into_iter()
            .chain(std::env::split_paths(&path).filter(|dir| dir.is_absolute()))
            .map(|dir| Self {
                ffmpeg: dir.join(&ffmpeg),
                ffprobe: dir.join(&ffprobe),
            })
            .find(|tools| tools.ffmpeg.is_file() && tools.ffprobe.is_file())
            .ok_or_else(|| {
                "FFmpeg was not found, which adding the gameplay needs. Install AeroEdits, which includes it.".into()
            })
    }
}

fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // The game may still be running.
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    command
}

fn last_line(log: &[u8]) -> String {
    let log = String::from_utf8_lossy(log);
    let line = log.lines().rev().find(|line| !line.trim().is_empty());
    line.unwrap_or("no reason given")
        .trim()
        .chars()
        .take(300)
        .collect()
}

#[derive(Debug, PartialEq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub duration_us: i64,
    pub has_sound: bool,
    /// Pictures per second, on average.
    pub fps: f32,
}

/// 30 for a video recorded at 30, else 60, so nothing recorded is lost.
pub fn steady_fps(recorded: f32) -> u64 {
    if recorded > 1.0 && recorded < 33.0 {
        30
    } else {
        60
    }
}

pub fn probe(tools: &Tools, video: &Path) -> Result<VideoInfo, String> {
    let output = command(&tools.ffprobe)
        .args(["-v", "error", "-show_entries"])
        .arg("format=duration:stream=codec_type,width,height,avg_frame_rate")
        .args(["-of", "json"])
        .arg(video)
        .output()
        .map_err(|e| format!("Could not run ffprobe: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "The gameplay video cannot be read: {}",
            last_line(&output.stderr)
        ));
    }
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    let streams = json["streams"].as_array().cloned().unwrap_or_default();
    let kind = |kind: &str| streams.iter().find(|s| s["codec_type"] == kind);
    let picture = kind("video").ok_or("The gameplay file has no video in it")?;
    let size = |name: &str| {
        let value = picture[name].as_u64().and_then(|v| u32::try_from(v).ok());
        value
            .filter(|&v| v > 0)
            .ok_or("The gameplay video has no picture size")
    };
    let seconds: f64 = json["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse().ok())
        .filter(|d: &f64| d.is_finite() && *d > 0.0)
        .ok_or("The gameplay video has no length: it may not have been finished")?;
    let fps = picture["avg_frame_rate"]
        .as_str()
        .and_then(|rate| rate.split_once('/'))
        .and_then(|(n, d)| Some(n.parse::<f32>().ok()? / d.parse::<f32>().ok()?))
        .filter(|fps| fps.is_finite())
        .unwrap_or(0.0);
    Ok(VideoInfo {
        width: size("width")?,
        height: size("height")?,
        duration_us: (seconds * 1e6) as i64,
        has_sound: kind("audio").is_some(),
        fps,
    })
}

/// A file's first sound, as the aligner wants it.
fn read_sound(tools: &Tools, file: &Path) -> Result<Vec<f32>, String> {
    let output = command(&tools.ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(file)
        // Sound that starts late or has holes keeps its place.
        .args([
            "-map",
            "0:a:0",
            "-af",
            "aresample=async=1:first_pts=0",
            "-ac",
            "1",
            "-ar",
        ])
        .arg(align::RATE.to_string())
        .args(["-f", "f32le", "-"])
        .output()
        .map_err(|e| format!("Could not run ffmpeg: {e}"))?;
    if !output.status.success() {
        return Err(last_line(&output.stderr));
    }
    let samples = output.stdout.chunks_exact(4);
    Ok(samples
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect())
}

/// The recording's system audio on its own clock, with silence in the pauses.
fn read_recording_sound(
    tools: &Tools,
    root: &Path,
    records: &[JournalRecord],
) -> Result<Vec<f32>, String> {
    let mut sound = Vec::new();
    for record in records {
        let JournalRecord::SegmentCommitted {
            track_id,
            relative_path,
            start_us,
            ..
        } = record
        else {
            continue;
        };
        if track_id != "system" {
            continue;
        }
        let part = read_sound(tools, &root.join(relative_path))?;
        let at = (*start_us as usize) * align::RATE / 1_000_000;
        if sound.len() < at + part.len() {
            sound.resize(at + part.len(), 0.0);
        }
        sound[at..at + part.len()].copy_from_slice(&part);
    }
    Ok(sound)
}

/// The parts of the recording that were not paused.
fn recorded_parts(duration_us: u64, pauses: &[PauseInterval]) -> Vec<(u64, u64)> {
    let mut parts = Vec::new();
    let mut from = 0;
    for pause in pauses {
        if pause.start_us > from {
            parts.push((from, pause.start_us.min(duration_us)));
        }
        from = from.max(pause.end_us);
    }
    if from < duration_us {
        parts.push((from, duration_us));
    }
    parts
}

/// One part of the recording, cut from the gameplay video.
#[derive(Debug, PartialEq)]
struct Cut {
    start_us: u64,
    /// Where it starts in the gameplay video.
    seek_us: u64,
    /// The video starts this much later: its first picture is held.
    lead_us: u64,
    frames: u64,
}

fn cut(part: (u64, u64), offset_us: i64, video_us: i64, fps: u64) -> Option<Cut> {
    let at = part.0 as i64 - offset_us;
    // Not a single picture of this part was filmed.
    if at >= video_us - 100_000 || part.1 as i64 <= offset_us {
        return None;
    }
    let frames = ((part.1 - part.0) * fps).div_ceil(1_000_000);
    Some(Cut {
        start_us: part.0,
        seek_us: at.max(0) as u64,
        lead_us: (-at).max(0) as u64,
        frames: frames.max(1),
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Encoder {
    Nvidia,
    Software,
}

fn seconds(us: u64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

fn encode_command(
    tools: &Tools,
    video: &Path,
    cut: &Cut,
    (width, height): (u32, u32),
    fps: u64,
    encoder: Encoder,
    output: &Path,
) -> Command {
    let filter = format!(
        "fps={fps}:start_time=0,\
         scale={width}:{height}:force_original_aspect_ratio=decrease:flags=bicubic,\
         pad={width}:{height}:-1:-1,setsar=1,format=yuv420p,\
         tpad=start_mode=clone:start_duration={}:stop_mode=clone:stop=-1",
        seconds(cut.lead_us)
    );
    let mut command = command(&tools.ffmpeg);
    command
        .args([
            "-v",
            "error",
            "-y",
            "-progress",
            "pipe:1",
            "-ss",
            &seconds(cut.seek_us),
            "-i",
        ])
        .arg(video)
        .args(["-map", "0:v:0", "-an", "-sn", "-dn", "-vf", &filter])
        .args(["-frames:v", &cut.frames.to_string()]);
    match encoder {
        Encoder::Nvidia => command.args([
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p5",
            "-rc",
            "vbr",
            "-cq",
            "19",
            "-b:v",
            "0",
            "-maxrate",
            "80M",
            "-bufsize",
            "160M",
            "-forced-idr",
            "1",
        ]),
        Encoder::Software => command.args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "18"]),
    };
    // Cuts fall on exact frames, each starting with a whole picture.
    let segment_frames = SEGMENT_SECONDS * fps;
    let splits: Vec<String> = (1..=cut.frames / segment_frames)
        .map(|n| (n * segment_frames).to_string())
        .collect();
    command
        .args([
            "-bf",
            "0",
            "-g",
            &(fps * 2).to_string(),
            "-force_key_frames",
        ])
        .arg(format!("expr:gte(t,n_forced*{SEGMENT_SECONDS})"))
        .args([
            "-f",
            "segment",
            "-segment_format",
            "mp4",
            "-reset_timestamps",
            "1",
        ])
        .arg("-segment_frames")
        .arg(if splits.is_empty() {
            cut.frames.to_string()
        } else {
            splits.join(",")
        })
        .arg(output);
    command
}

/// Ends the program when it is dropped or stops reporting progress.
struct Running {
    child: Arc<Mutex<Child>>,
    done: Arc<AtomicBool>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn run_encoder(mut command: Command, mut on_frame: impl FnMut(u64)) -> Result<(), String> {
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not run ffmpeg: {e}"))?;
    let progress = child.stdout.take().expect("stdout is piped");
    let mut errors = child.stderr.take().expect("stderr is piped");
    let log = std::thread::spawn(move || {
        let mut log = Vec::new();
        let _ = errors.read_to_end(&mut log);
        log
    });
    let running = Running {
        child: Arc::new(Mutex::new(child)),
        done: Arc::new(AtomicBool::new(false)),
    };
    let last_progress = Arc::new(Mutex::new(Instant::now()));
    let stalled = Arc::new(AtomicBool::new(false));
    {
        let (child, done) = (running.child.clone(), running.done.clone());
        let (last, stalled) = (last_progress.clone(), stalled.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                if last
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .elapsed()
                    > STALLED
                {
                    stalled.store(true, Ordering::SeqCst);
                    let _ = child.lock().unwrap_or_else(PoisonError::into_inner).kill();
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }
    let mut frames = 0;
    for line in BufReader::new(progress).lines().map_while(Result::ok) {
        if let Some(frame) = line
            .strip_prefix("frame=")
            .and_then(|f| f.trim().parse().ok())
        {
            if frame > frames {
                frames = frame;
                *last_progress.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
                on_frame(frame);
            }
        }
    }
    let status = running
        .child
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .wait()
        .map_err(|e| e.to_string())?;
    running.done.store(true, Ordering::SeqCst);
    let log = log.join().unwrap_or_default();
    if stalled.load(Ordering::SeqCst) {
        return Err("Converting the gameplay stopped making progress".into());
    }
    if !status.success() {
        return Err(format!(
            "Converting the gameplay failed: {}",
            last_line(&log)
        ));
    }
    Ok(())
}

/// Files of an unfinished import, removed again however it ends.
struct WorkFolder(PathBuf);

impl WorkFolder {
    fn create(project: &Path) -> Result<Self, String> {
        let path = project.join("cache").join("gameplay-import");
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        Ok(Self(path))
    }
}

impl Drop for WorkFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The project once the recorder has let go of it.
fn open_project(path: &Path) -> Result<ProjectBundle, String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match ProjectBundle::open_existing(path) {
            Ok(project) => return Ok(project),
            Err(error) if Instant::now() > deadline => return Err(error.to_string()),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Add the gameplay video as the project's screen. Returns what the user
/// should know about the result. A failure leaves the project as it was.
pub fn import(
    tools: &Tools,
    request: &Request,
    mut on_step: impl FnMut(Step, f64),
) -> Result<Vec<String>, String> {
    on_step(Step::Aligning, 0.0);
    // Held to the end, so the editor cannot open a half-finished project.
    let mut project = open_project(request.project)?;
    let root = project.root_path().to_path_buf();
    let records = project.journal().read_all().map_err(|e| e.to_string())?;
    let has_screen = records.iter().any(|record| {
        matches!(record, JournalRecord::SegmentCommitted { track_id, .. } if track_id == "screen")
    });
    if has_screen || project.manifest().tracks.iter().any(|t| t.id == "screen") {
        return Err("This recording already has a screen video".into());
    }
    let mut warnings = Vec::new();
    let video = probe(tools, request.video)?;

    let search = -SEARCH_US..SEARCH_US;
    let found: Option<Alignment> = if video.has_sound {
        let recorded = read_recording_sound(tools, &root, &records)?;
        let game = read_sound(tools, request.video)?;
        align::align(&game, &recorded, search)
    } else {
        None
    };
    let offset_us = match (found, request.started_us) {
        (Some(found), _) => {
            if found.spread_us > 25_000 {
                warnings.push(format!(
                    "The gameplay drifts from the sound by up to {} ms.",
                    found.spread_us / 1_000
                ));
            }
            found.offset_us
        }
        (None, Some(started)) => {
            warnings.push(
                "The game sound could not be matched, so the gameplay was placed by the clock. Check that it is in time with the sound.".into(),
            );
            started
        }
        (None, None) => {
            return Err("The game sound in this video does not match the recording".into())
        }
    };

    let duration_us = project.manifest().duration_us;
    let parts = recorded_parts(duration_us, &project.manifest().pause_intervals);
    let fps = steady_fps(request.recorded_fps.unwrap_or(video.fps));
    let cuts: Vec<Cut> = parts
        .iter()
        .filter_map(|&part| cut(part, offset_us, video.duration_us, fps))
        .collect();
    if cuts.is_empty() {
        return Err("The gameplay video does not cover any of this recording".into());
    }
    let missing_start = offset_us.max(0);
    let missing_end = (duration_us as i64 - offset_us - video.duration_us).max(0);
    if missing_start > NOTICEABLE_US || missing_end > NOTICEABLE_US {
        warnings.push(format!(
            "NVIDIA did not record everything: {} s are missing at the start and {} s at the end. The picture stands still there.",
            missing_start / 1_000_000,
            missing_end / 1_000_000
        ));
    }

    let work = WorkFolder::create(&root)?;
    let total: u64 = cuts.iter().map(|c| c.frames).sum();
    let mut encoder = Encoder::Nvidia;
    let mut before = 0;
    let mut segments: Vec<(u64, PathBuf)> = Vec::new();
    for (index, cut) in cuts.iter().enumerate() {
        let output = work.0.join(format!("{index:03}-%05d.mp4"));
        let mut encode = |encoder| {
            let command = encode_command(
                tools,
                request.video,
                cut,
                request.size,
                fps,
                encoder,
                &output,
            );
            run_encoder(command, |frame| {
                on_step(Step::Converting, (before + frame) as f64 / total as f64)
            })
        };
        let mut result = encode(encoder);
        if result.is_err() && encoder == Encoder::Nvidia {
            encoder = Encoder::Software;
            result = encode(encoder);
        }
        result?;
        before += cut.frames;
        for n in 0..cut.frames.div_ceil(SEGMENT_SECONDS * fps) {
            let file = work.0.join(format!("{index:03}-{n:05}.mp4"));
            if !file.is_file() {
                return Err("Converting the gameplay left a part out".into());
            }
            segments.push((cut.start_us + n * SEGMENT_SECONDS * 1_000_000, file));
        }
    }

    // Everything is converted: from here on it only takes moments.
    let folder = root.join("media").join("screen");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let mut writer = project.create_segment_writer("screen", TrackType::Screen, "h264");
    for (index, (start_us, file)) in segments.iter().enumerate() {
        let temp = folder.join(format!("{:06}.mp4.tmp", index + 1));
        std::fs::rename(file, &temp).map_err(|e| e.to_string())?;
        writer
            .commit_native_segment(
                &temp,
                index as u32,
                *start_us as i64,
                crate::project::segment_writer::DETECT_TIMESCALE,
                0,
                duration_us.max(*start_us),
                project.journal(),
            )
            .map_err(|e| format!("Could not save the gameplay in the project: {e}"))?;
    }

    let source = CaptureSource {
        id: "nvidia".into(),
        name: "NVIDIA gameplay".into(),
        source_type: CaptureSourceType::Display,
        width: video.width,
        height: video.height,
    };
    let (width, height) = request.size;
    let geometry = compute_source_geometry(&source, width, height, FitMode::Fit);
    let mut manifest = project.manifest().clone();
    manifest.source_geometry = Some(geometry);
    manifest.cursor_mode = Some(crate::telemetry::native::CURSOR_MODE_BAKED.into());
    manifest.tracks.insert(
        0,
        TrackDescriptor {
            id: "screen".into(),
            track_type: TrackType::Screen,
            codec: "h264".into(),
            relative_path: "media/screen/000001.mp4".into(),
            width: Some(width),
            height: Some(height),
            fps: Some(fps as u32),
            sample_rate: None,
            channels: None,
            gaps_total: 0,
            media_timescale: None,
        },
    );
    project
        .update_manifest(manifest)
        .map_err(|e| e.to_string())?;
    let records = project.journal().read_all().map_err(|e| e.to_string())?;
    let report = build_capture_qualification_report(project.manifest(), &records, None);
    save_capture_qualification_report(&root, &report).map_err(|e| e.to_string())?;
    on_step(Step::Converting, 1.0);
    Ok(warnings)
}
