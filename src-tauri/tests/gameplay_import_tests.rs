//! Adds a made-up NVIDIA video to a made-up recording. Needs FFmpeg (AeroEdits
//! includes it); without it the test only says so.
use aeroshoot_lib::gameplay::import::{import, Request, Tools};
use aeroshoot_lib::project::{
    JournalRecord, PauseInterval, ProjectBundle, RecoveryEngine, TrackDescriptor, TrackType,
};
use std::path::{Path, PathBuf};
use std::process::Command;

const SECONDS: u64 = 130;
const PAUSE: (u64, u64) = (70_000_000, 80_000_000);
/// The gameplay file starts this long after the recording.
const LATE_US: u64 = 1_300_000;
/// White flashes at these times of the recording: one in each part.
const FLASHES_US: [u64; 2] = [21_300_000, 101_300_000];

fn ffmpeg(args: &[&str]) {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wav(samples: &[i16]) -> Vec<u8> {
    let size = samples.len() as u32 * 2;
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 2, 0]);
    out.extend(48_000u32.to_le_bytes());
    out.extend(192_000u32.to_le_bytes());
    out.extend([4, 0, 16, 0]);
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    out.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    out
}

/// Stereo noise in bursts, as a game sounds.
fn game_sound() -> Vec<i16> {
    let mut seed = 42u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    };
    let mut out = Vec::new();
    let total = SECONDS as usize * 48_000;
    while out.len() < total * 2 {
        let level = next().abs() * 12_000.0;
        let len = 2_400 + (next().abs() * 24_000.0) as usize;
        let mut held = 0.0;
        for _ in 0..len {
            // Soft noise: the comparison runs at 8 kHz.
            held = held * 0.9 + next() * 0.1;
            let sample = (held * level * 4.0) as i16;
            out.extend([sample, sample]);
        }
    }
    out.truncate(total * 2);
    out
}

fn recording(folder: &Path, sound: &[i16]) -> PathBuf {
    let mut project = ProjectBundle::create_new(folder, "test", "Gameplay").unwrap();
    let mut writer = project.create_segment_writer("system", TrackType::SystemAudio, "pcm");
    let at = |us: u64| (us * 48 / 1_000) as usize * 2;
    let end = SECONDS * 1_000_000;
    for (from, to) in [(0, 55_000_000), (55_000_000, PAUSE.0), (PAUSE.1, end)] {
        writer.begin_segment(from).unwrap();
        writer.write_data(&wav(&sound[at(from)..at(to)])).unwrap();
        writer.commit_segment(to, true, project.journal()).unwrap();
    }
    let manifest = project.manifest_mut();
    manifest.duration_us = end;
    manifest.active_duration_us = end - (PAUSE.1 - PAUSE.0);
    manifest.pause_intervals = vec![PauseInterval {
        start_us: PAUSE.0,
        end_us: PAUSE.1,
    }];
    manifest.tracks.push(TrackDescriptor {
        id: "system".into(),
        track_type: TrackType::SystemAudio,
        codec: "pcm".into(),
        relative_path: "media/system/000001.wav".into(),
        width: None,
        height: None,
        fps: None,
        sample_rate: Some(48_000),
        channels: Some(2),
        gaps_total: 0,
        media_timescale: None,
    });
    let manifest = project.manifest().clone();
    project.update_manifest(manifest).unwrap();
    project.root_path().to_path_buf()
}

fn gameplay(folder: &Path, sound: &[i16]) -> PathBuf {
    let audio = folder.join("game.wav");
    let from = (LATE_US * 48 / 1_000) as usize * 2;
    std::fs::write(&audio, wav(&sound[from..])).unwrap();
    let video = folder.join("Game 1.mp4");
    let flash = |us: u64| {
        let at = (us - LATE_US) as f64 / 1e6;
        format!(
            "drawbox=color=white:t=fill:enable='between(t,{at},{})'",
            at + 0.5
        )
    };
    // 40 fps with every seventh picture missing: uneven, as NVIDIA's files are.
    let filter = format!(
        "{},{},select='mod(n,7)'",
        flash(FLASHES_US[0]),
        flash(FLASHES_US[1])
    );
    let length = (SECONDS + 2).to_string();
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=black:s=1280x800:r=40",
        "-i",
        audio.to_str().unwrap(),
        "-vf",
        &filter,
        "-fps_mode",
        "vfr",
        "-t",
        &length,
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        video.to_str().unwrap(),
    ]);
    video
}

/// Average brightness of each picture.
fn brightness(video: &Path) -> Vec<u8> {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-i", video.to_str().unwrap(), "-vf"])
        .args([
            "crop=iw/2:ih/2,scale=1:1:flags=area,format=gray",
            "-fps_mode",
            "passthrough",
        ])
        .args(["-f", "rawvideo", "-"])
        .output()
        .unwrap();
    output.stdout
}

#[test]
fn gameplay_becomes_the_screen_track_in_time_with_the_sound() {
    becomes_the_screen_track(None, 60);
}

#[test]
fn gameplay_recorded_at_30_fps_stays_at_30() {
    becomes_the_screen_track(Some(30.0), 30);
}

fn becomes_the_screen_track(recorded_fps: Option<f32>, fps: u32) {
    let Ok(tools) = Tools::find() else {
        eprintln!("skipped: FFmpeg is not installed");
        return;
    };
    let folder = tempfile::tempdir().unwrap();
    let sound = game_sound();
    let project = recording(folder.path(), &sound);
    let video = gameplay(folder.path(), &sound);
    let original = std::fs::read(&video).unwrap();

    let request = Request {
        project: &project,
        video: &video,
        size: (1920, 1080),
        recorded_fps,
        started_us: None,
    };
    let mut progress = Vec::new();
    let warnings = import(&tools, &request, |_, done| progress.push(done)).unwrap();
    assert_eq!(warnings, Vec::<String>::new());
    assert!(progress.windows(2).all(|p| p[0] <= p[1]) && progress.last() == Some(&1.0));
    assert_eq!(
        std::fs::read(&video).unwrap(),
        original,
        "NVIDIA's file is untouched"
    );

    let bundle = ProjectBundle::open_existing(&project).unwrap();
    let pauses = &bundle.manifest().pause_intervals;
    assert_eq!(pauses.len(), 1, "the pause is kept");
    assert_eq!((pauses[0].start_us, pauses[0].end_us), PAUSE);
    let screen = &bundle.manifest().tracks[0];
    assert_eq!(
        (screen.id.as_str(), screen.width, screen.fps),
        ("screen", Some(1920), Some(fps))
    );
    let segments: Vec<(String, u64, u64)> = bundle
        .journal()
        .read_all()
        .unwrap()
        .into_iter()
        .filter_map(|record| match record {
            JournalRecord::SegmentCommitted {
                track_id,
                relative_path,
                start_us,
                end_us,
                ..
            } if track_id == "screen" => Some((relative_path, start_us, end_us)),
            _ => None,
        })
        .collect();
    let times: Vec<(u64, u64)> = segments.iter().map(|s| (s.1, s.2)).collect();
    let end = SECONDS * 1_000_000;
    // Nothing from the pause, no holes, no overlaps.
    assert_eq!(
        times,
        [(0, 55_000_000), (55_000_000, PAUSE.0), (PAUSE.1, end)]
    );

    let mut flashes = Vec::new();
    for (path, start, stop) in &segments {
        let pictures = brightness(&project.join(path));
        assert_eq!(
            pictures.len() as u64,
            (stop - start) * u64::from(fps) / 1_000_000,
            "steady {fps} fps"
        );
        if let Some(first) = pictures.iter().position(|&p| p > 128) {
            flashes.push(start + first as u64 * 1_000_000 / u64::from(fps));
        }
    }
    assert_eq!(flashes.len(), 2);
    for (found, wanted) in flashes.iter().zip(FLASHES_US) {
        // One picture of the 40 fps game, and one missing; at 30 fps also
        // up to half a picture of rounding.
        assert!(
            found.abs_diff(wanted) <= if fps == 30 { 68_000 } else { 51_000 },
            "{found} should be {wanted}"
        );
    }
    drop(bundle);
    assert!(!project.join("cache/gameplay-import").exists());
    let report = RecoveryEngine::scan_and_recover(&project).unwrap();
    println!("{report:?}");

    let again = import(&tools, &request, |_, _| {}).unwrap_err();
    assert!(again.contains("already has a screen"), "{again}");
    if let Ok(keep) = std::env::var("AEROSHOOT_KEEP_IMPORT") {
        let copied = Command::new("robocopy")
            .args([project.to_str().unwrap(), &keep, "/E"])
            .output();
        assert!(copied.unwrap().status.code().is_some_and(|code| code < 8));
    }
}

#[test]
fn a_video_of_something_else_leaves_the_project_as_it_was() {
    let Ok(tools) = Tools::find() else {
        return;
    };
    let folder = tempfile::tempdir().unwrap();
    let project = recording(folder.path(), &game_sound());
    let before = std::fs::read(project.join("manifest.json")).unwrap();
    let journal = std::fs::read(project.join("journal.jsonl")).unwrap();
    let video = folder.path().join("other.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=s=320x180:r=30",
        "-f",
        "lavfi",
        "-i",
        "sine=300",
        "-t",
        "20",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        video.to_str().unwrap(),
    ]);
    let request = Request {
        project: &project,
        video: &video,
        size: (1280, 720),
        recorded_fps: None,
        started_us: None,
    };
    let error = import(&tools, &request, |_, _| {}).unwrap_err();
    assert!(error.contains("does not match"), "{error}");
    std::fs::write(&video, "not a video").unwrap();
    assert!(import(&tools, &request, |_, _| {})
        .unwrap_err()
        .contains("cannot be read"));
    assert_eq!(
        std::fs::read(project.join("manifest.json")).unwrap(),
        before
    );
    assert_eq!(
        std::fs::read(project.join("journal.jsonl")).unwrap(),
        journal
    );
}

/// Try the import on real files: set `AEROSHOOT_IMPORT_PROJECT` (a copy: it is
/// changed) and `AEROSHOOT_IMPORT_VIDEO`.
#[test]
#[ignore = "needs a recording and its gameplay video"]
fn import_real_files() {
    let path = |name: &str| PathBuf::from(std::env::var(name).expect(name));
    let (project, video) = (
        path("AEROSHOOT_IMPORT_PROJECT"),
        path("AEROSHOOT_IMPORT_VIDEO"),
    );
    let request = Request {
        project: &project,
        video: &video,
        size: (1920, 1080),
        recorded_fps: None,
        started_us: None,
    };
    let started = std::time::Instant::now();
    let mut converting = None;
    let warnings = import(&Tools::find().unwrap(), &request, |step, _| {
        if step == aeroshoot_lib::gameplay::import::Step::Converting {
            converting.get_or_insert(started.elapsed());
        }
    });
    println!(
        "{warnings:?}: matched after {converting:?}, done after {:?}",
        started.elapsed()
    );
    warnings.unwrap();
}
