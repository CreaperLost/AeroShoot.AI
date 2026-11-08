use crate::project::journal::{JournalRecord, ProjectJournal};
use crate::project::lock::{LockError, ProjectLock};
use crate::project::manifest::{PauseInterval, ProjectManifest, TrackDescriptor, TrackType};
use crate::project::media_validator::MediaValidator;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum RecoveryError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Lock error: {0}")]
    Lock(#[from] LockError),
    #[error("Project directory does not exist: {0}")]
    MissingProjectDir(PathBuf),
    #[error("Manifest JSON parse error: {0}")]
    ManifestParse(#[from] serde_json::Error),
    #[error("Manifest error: {0}")]
    Manifest(#[from] super::manifest::ManifestError),
    #[error("Journal error: {0}")]
    Journal(#[from] super::journal::JournalError),
    #[error("Invalid path in project: {0}")]
    InvalidPath(String),
}

#[derive(Debug, Clone)]
pub struct TrackRecoveryReport {
    pub track_id: String,
    pub valid_segments: usize,
    pub unindexed_recovered_segments: usize,
    pub missing_segments: usize,
    pub total_recoverable_bytes: u64,
    pub max_timestamp_us: u64,
}

#[derive(Debug, Clone)]
pub struct ProjectRecoveryReport {
    pub session_id: String,
    pub total_journal_entries: usize,
    pub track_reports: HashMap<String, TrackRecoveryReport>,
    pub recoverable_duration_us: u64,
    pub active_duration_us: u64,
    pub pause_intervals: Vec<PauseInterval>,
    pub recovered_manifest: ProjectManifest,
}

pub struct RecoveryEngine;

impl RecoveryEngine {
    /// Scans an `.aero` project bundle directory, parses journal.jsonl,
    /// repairs any truncated journal tail from crash termination,
    /// verifies each referenced media segment on disk with media structure validation,
    /// discovers unindexed committed files while strictly enforcing path containment,
    /// recovers actual sample/packet timing and persists a usable segment index,
    /// reconstructs pause intervals, and produces a reconciled manifest.
    pub fn scan_and_recover<P: AsRef<Path>>(
        project_dir: P,
    ) -> Result<ProjectRecoveryReport, RecoveryError> {
        let dir = project_dir.as_ref();
        if !dir.exists() {
            return Err(RecoveryError::MissingProjectDir(dir.to_path_buf()));
        }

        let canonical_dir = dir.canonicalize().map_err(RecoveryError::Io)?;

        // Acquire exclusive project lock before scanning or rewriting snapshots
        let _lock = ProjectLock::acquire(&canonical_dir)?;

        // Read and strictly validate baseline manifest if present
        let manifest_path = canonical_dir.join("manifest.json");
        let manifest: ProjectManifest = if manifest_path.exists() {
            let data = fs::read_to_string(&manifest_path)?;
            let m: ProjectManifest = serde_json::from_str(&data)?;
            m.validate()?;
            m
        } else {
            ProjectManifest::new(
                "recovered-session".into(),
                canonical_dir
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into(),
            )
        };

        // Repair truncated tail in journal before reading records
        let journal_path = canonical_dir.join("journal.jsonl");
        if journal_path.exists() {
            let _ = ProjectJournal::repair_truncated_tail(&journal_path);
        }

        // Read journal records; propagate errors rather than silently swallowing corruption
        let journal_records = if journal_path.exists() {
            ProjectJournal::read_records_from_path(&journal_path)?
        } else {
            Vec::new()
        };

        let mut track_reports: HashMap<String, TrackRecoveryReport> = HashMap::new();
        let mut indexed_relative_paths = HashSet::new();
        let mut global_max_us: u64 = 0;
        let mut pause_intervals = Vec::new();

        // 1. Process journal records. Segments salvaged by an earlier recovery
        // pass are indexed too: treating them as orphans would append duplicate
        // records and recompute (possibly different) placement on every run.
        for record in &journal_records {
            match record {
                JournalRecord::SegmentCommitted {
                    track_id,
                    relative_path,
                    end_us,
                    size_bytes,
                    ..
                }
                | JournalRecord::UnindexedSegmentRecovered {
                    track_id,
                    relative_path,
                    end_us,
                    size_bytes,
                    ..
                } => {
                    if indexed_relative_paths.contains(relative_path) {
                        continue;
                    }
                    // Security check: ensure path stays within project root
                    ProjectManifest::validate_path_in_root(&canonical_dir, relative_path)
                        .map_err(|e| RecoveryError::InvalidPath(e.to_string()))?;

                    indexed_relative_paths.insert(relative_path.clone());

                    let report = track_reports
                        .entry(track_id.clone())
                        .or_insert_with(|| empty_track_report(track_id));

                    let segment_file = canonical_dir.join(relative_path);
                    if segment_file.exists() && segment_file.is_file() {
                        let actual_len = segment_file.metadata().map(|m| m.len()).unwrap_or(0);
                        let track_type = determine_track_type(track_id, relative_path);

                        // Validate binary container structure (reject zero-filled dummies & corrupt boxes)
                        if actual_len >= *size_bytes
                            && actual_len > 0
                            && MediaValidator::validate(&segment_file, track_type).is_ok()
                        {
                            report.valid_segments += 1;
                            report.total_recoverable_bytes += actual_len;
                            if *end_us > report.max_timestamp_us {
                                report.max_timestamp_us = *end_us;
                            }
                            if *end_us > global_max_us {
                                global_max_us = *end_us;
                            }
                        } else {
                            report.missing_segments += 1;
                        }
                    } else {
                        report.missing_segments += 1;
                    }
                }
                JournalRecord::PauseEnded {
                    start_us, end_us, ..
                } => {
                    pause_intervals.push(PauseInterval {
                        start_us: *start_us,
                        end_us: *end_us,
                    });
                }
                _ => {}
            }
        }

        // 2. Scan filesystem for unindexed committed segment files (crash between rename and journal append)
        // Strictly verify containment: reject symlinks and external escapes before opening.
        // Candidates are collected first and processed per track in segment
        // index order: zero-based containers are placed at the track's running
        // end, so directory enumeration order must not decide playback order.
        let media_dir = canonical_dir.join("media");
        let mut recovered_unindexed_records = Vec::new();

        for (track_name, candidates) in collect_orphan_candidates(&canonical_dir, &media_dir) {
            for candidate in candidates {
                let seg_path = candidate.path;
                if !candidate.is_temp {
                    let rel_path = format!("media/{}/{}", track_name, candidate.file_name);

                    // Path security validation
                    if ProjectManifest::validate_path_in_root(&canonical_dir, &rel_path).is_err()
                    {
                        continue;
                    }

                    // If not in journal, we discovered an unindexed committed file!
                    if indexed_relative_paths.contains(&rel_path) {
                        continue;
                    }
                    let track_type = determine_track_type(&track_name, &rel_path);
                    let Ok(info) = MediaValidator::validate(&seg_path, track_type) else {
                        continue;
                    };
                    let report = track_reports
                        .entry(track_name.clone())
                        .or_insert_with(|| empty_track_report(&track_name));
                    recovered_unindexed_records.push(place_recovered_segment(
                        report,
                        &mut global_max_us,
                        &track_name,
                        track_type,
                        rel_path,
                        &info,
                    ));
                    continue;
                }

                // `*.mp4.tmp` or `*.wav.tmp` — half-written segment
                // from a crashed capture session. The MediaValidator is
                // strong enough to reject demux failures, container
                // corruption, zero-filled dummies, and non-keyframe
                // starts, so any file that passes is salvageable.
                // `committed_name` is e.g. "000003.mp4".
                let new_rel_path = format!("media/{}/{}", track_name, candidate.committed_name);

                if ProjectManifest::validate_path_in_root(&canonical_dir, &new_rel_path).is_err() {
                    continue;
                }

                let track_type = determine_track_type(&track_name, &new_rel_path);
                let info = match MediaValidator::validate(&seg_path, track_type) {
                    Ok(info) => info,
                    Err(err) => {
                        // Not salvageable; delete the temp file to
                        // prevent it from re-poisoning the next
                        // recovery attempt. Containers that fail
                        // validation cannot be remuxed on the fly
                        // and must not be journaled.
                        eprintln!("recovery: rejecting temp segment {:?}: {}", seg_path, err);
                        let _ = fs::remove_file(&seg_path);
                        continue;
                    }
                };

                // Atomically rename into a committed name.
                let dest_path = canonical_dir.join(&new_rel_path);
                if dest_path.exists() {
                    // A committed file with the same name already
                    // exists. Don't overwrite; the journal is the
                    // source of truth. The temp is dropped.
                    eprintln!(
                        "recovery: committed file already exists at {:?}, dropping temp {:?}",
                        dest_path, seg_path
                    );
                    let _ = fs::remove_file(&seg_path);
                    continue;
                }
                if let Err(e) = fs::rename(&seg_path, &dest_path) {
                    eprintln!(
                        "recovery: failed to rename temp segment {:?} -> {:?}: {}",
                        seg_path, dest_path, e
                    );
                    continue;
                }
                // fsync the parent directory so the rename survives a crash.
                if let Some(parent) = dest_path.parent() {
                    if let Ok(dir) = fs::File::open(parent) {
                        let _ = dir.sync_all();
                    }
                }

                let report = track_reports
                    .entry(track_name.clone())
                    .or_insert_with(|| empty_track_report(&track_name));
                recovered_unindexed_records.push(place_recovered_segment(
                    report,
                    &mut global_max_us,
                    &track_name,
                    track_type,
                    new_rel_path,
                    &info,
                ));
            }
        }

        // Rebuild and persist segment index into journal. Failures propagate:
        // reporting success for records that never reached disk would claim
        // media that the next open cannot find. Orphan files stay in place, so
        // a later recovery can retry, and records appended before a failure are
        // recognized as indexed on that retry.
        if !recovered_unindexed_records.is_empty() {
            let journal = ProjectJournal::open_or_create(&canonical_dir)?;
            for record in &recovered_unindexed_records {
                journal.append(JournalRecord::UnindexedSegmentRecovered {
                    seq: 0,
                    track_id: record.track_id.clone(),
                    relative_path: record.relative_path.clone(),
                    start_us: record.start_us,
                    end_us: record.end_us,
                    size_bytes: record.size_bytes,
                    media_timescale: record.media_timescale,
                    media_start_value: record.media_start_value,
                    host_anchor_us: record.host_anchor_us,
                })?;
            }
        }

        // Calculate net active duration minus pauses
        let total_paused_us: u64 = pause_intervals
            .iter()
            .map(|p| p.end_us.saturating_sub(p.start_us))
            .sum();
        let active_duration_us = global_max_us.saturating_sub(total_paused_us);

        let mut recovered_manifest = manifest;
        recovered_manifest.duration_us = global_max_us;
        recovered_manifest.active_duration_us = active_duration_us;
        recovered_manifest.pause_intervals = pause_intervals.clone();

        // Ensure recovered tracks are registered in manifest
        for RecoveredSegment {
            track_id,
            track_type,
            relative_path: rel_path,
            media_timescale,
            ..
        } in &recovered_unindexed_records
        {
            if !recovered_manifest.tracks.iter().any(|t| &t.id == track_id) {
                recovered_manifest.tracks.push(TrackDescriptor {
                    id: track_id.clone(),
                    track_type: *track_type,
                    codec: match track_type {
                        TrackType::Screen | TrackType::Webcam => "h264".into(),
                        TrackType::SystemAudio | TrackType::MicAudio => "pcm".into(),
                    },
                    relative_path: rel_path.clone(),
                    width: if *track_type == TrackType::Screen {
                        Some(1920)
                    } else {
                        None
                    },
                    height: if *track_type == TrackType::Screen {
                        Some(1080)
                    } else {
                        None
                    },
                    fps: if *track_type == TrackType::Screen {
                        Some(30)
                    } else {
                        None
                    },
                    sample_rate: if *track_type == TrackType::MicAudio
                        || *track_type == TrackType::SystemAudio
                    {
                        Some(48000)
                    } else {
                        None
                    },
                    channels: if *track_type == TrackType::MicAudio {
                        Some(1)
                    } else if *track_type == TrackType::SystemAudio {
                        Some(2)
                    } else {
                        None
                    },
                    gaps_total: 0,
                    media_timescale: if *media_timescale > 0 {
                        Some(*media_timescale)
                    } else {
                        None
                    },
                });
            }
        }

        // Atomically save recovered manifest with backup
        recovered_manifest.save_with_backup(&manifest_path)?;

        let total_journal_entries = journal_records.len() + recovered_unindexed_records.len();

        Ok(ProjectRecoveryReport {
            session_id: recovered_manifest.session_id.clone(),
            total_journal_entries,
            track_reports,
            recoverable_duration_us: global_max_us,
            active_duration_us,
            pause_intervals,
            recovered_manifest,
        })
    }
}

fn empty_track_report(track_id: &str) -> TrackRecoveryReport {
    TrackRecoveryReport {
        track_id: track_id.to_string(),
        valid_segments: 0,
        unindexed_recovered_segments: 0,
        missing_segments: 0,
        total_recoverable_bytes: 0,
        max_timestamp_us: 0,
    }
}

/// A segment recovered from disk, ready to be journaled.
struct RecoveredSegment {
    track_id: String,
    track_type: TrackType,
    relative_path: String,
    start_us: u64,
    end_us: u64,
    size_bytes: u64,
    media_timescale: u32,
    media_start_value: i64,
    host_anchor_us: i64,
}

/// Place a recovered segment on its track: at its own media start when the
/// container carries one, otherwise right after the track's current end.
fn place_recovered_segment(
    report: &mut TrackRecoveryReport,
    global_max_us: &mut u64,
    track_id: &str,
    track_type: TrackType,
    relative_path: String,
    info: &crate::project::media_validator::MediaValidationInfo,
) -> RecoveredSegment {
    report.unindexed_recovered_segments += 1;
    report.total_recoverable_bytes += info.size_bytes;

    // Recover packet/sample timing instead of inventing 2 seconds
    let start_us = if info.start_us > 0 {
        info.start_us
    } else {
        report.max_timestamp_us
    };
    let end_us = start_us.saturating_add(info.duration_us);
    report.max_timestamp_us = report.max_timestamp_us.max(end_us);
    *global_max_us = (*global_max_us).max(end_us);

    RecoveredSegment {
        track_id: track_id.to_string(),
        track_type,
        relative_path,
        start_us,
        end_us,
        size_bytes: info.size_bytes,
        media_timescale: info.media_timescale,
        media_start_value: info.media_start_value,
        host_anchor_us: info.host_anchor_us,
    }
}

/// An `.mp4`/`.wav` (committed) or `.mp4.tmp`/`.wav.tmp` (half-written) file
/// found under `media/<track>/`.
struct OrphanCandidate {
    path: PathBuf,
    file_name: String,
    /// The committed file name: `file_name` itself, or without `.tmp`.
    committed_name: String,
    is_temp: bool,
    /// Parsed segment number (`000003.mp4` → 3); unparseable names sort last.
    index: u64,
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

fn contained_in(path: &Path, root: &Path) -> bool {
    path.canonicalize()
        .map(|canonical| canonical.starts_with(root))
        .unwrap_or(false)
}

/// Segment files under `media/`, grouped by track (sorted by name) and, within
/// a track, sorted by segment index with committed files before temp files.
/// Symlinked or escaping directories and files are skipped.
fn collect_orphan_candidates(
    canonical_dir: &Path,
    media_dir: &Path,
) -> Vec<(String, Vec<OrphanCandidate>)> {
    let mut tracks = Vec::new();
    if !media_dir.is_dir() || is_symlink(media_dir) {
        return tracks;
    }
    let Ok(entries) = fs::read_dir(media_dir) else {
        return tracks;
    };
    for track_entry in entries.flatten() {
        let track_path = track_entry.path();
        if is_symlink(&track_path)
            || !contained_in(&track_path, canonical_dir)
            || !track_path.is_dir()
        {
            continue;
        }
        let track_name = track_entry.file_name().to_string_lossy().to_string();
        let Ok(segment_entries) = fs::read_dir(&track_path) else {
            continue;
        };
        let mut candidates = Vec::new();
        for seg in segment_entries.flatten() {
            let seg_path = seg.path();
            if is_symlink(&seg_path) || !contained_in(&seg_path, canonical_dir) {
                continue;
            }
            let file_name = seg.file_name().to_string_lossy().to_string();
            let lower = file_name.to_lowercase();
            let (is_temp, committed_name) = match lower.strip_suffix(".tmp") {
                Some(base) if base.ends_with(".mp4") || base.ends_with(".wav") => {
                    (true, file_name[..base.len()].to_string())
                }
                Some(_) => continue,
                None if lower.ends_with(".mp4") || lower.ends_with(".wav") => {
                    (false, file_name.clone())
                }
                None => continue,
            };
            let index = committed_name
                .split('.')
                .next()
                .and_then(|stem| stem.parse::<u64>().ok())
                .unwrap_or(u64::MAX);
            candidates.push(OrphanCandidate {
                path: seg_path,
                file_name,
                committed_name,
                is_temp,
                index,
            });
        }
        candidates.sort_by(|a, b| {
            (a.index, a.is_temp, &a.file_name).cmp(&(b.index, b.is_temp, &b.file_name))
        });
        tracks.push((track_name, candidates));
    }
    tracks.sort_by(|a, b| a.0.cmp(&b.0));
    tracks
}

fn determine_track_type(track_id: &str, relative_path: &str) -> TrackType {
    if track_id.contains("webcam") || relative_path.contains("webcam") {
        TrackType::Webcam
    } else if track_id.contains("screen") || relative_path.contains("screen") {
        TrackType::Screen
    } else if track_id.contains("system") || relative_path.contains("system") {
        TrackType::SystemAudio
    } else {
        TrackType::MicAudio
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_valid_fmp4_header(path: &Path) {
        let data = crate::fixtures::generate_valid_fmp4_segment(0, 2_000_000, true);
        fs::write(path, data).unwrap();
    }

    #[test]
    fn test_recovery_validates_media_and_discovers_unindexed() {
        let dir = tempdir().unwrap();
        let project_dir = dir.path();

        let screen_dir = project_dir.join("media").join("screen");
        fs::create_dir_all(&screen_dir).unwrap();

        // Segment 1: indexed and valid
        let seg1 = screen_dir.join("000001.mp4");
        write_valid_fmp4_header(&seg1);

        // Segment 2: unindexed on disk (crash before journal append)
        let seg2 = screen_dir.join("000002.mp4");
        write_valid_fmp4_header(&seg2);

        // Segment 3: zero-filled dummy (must be rejected)
        let seg3 = screen_dir.join("000003.mp4");
        fs::write(&seg3, vec![0u8; 1024]).unwrap();

        let journal = ProjectJournal::open_or_create(project_dir).unwrap();
        journal
            .append(JournalRecord::SegmentCommitted {
                seq: 0,
                track_id: "screen".into(),
                relative_path: "media/screen/000001.mp4".into(),
                start_us: 0,
                end_us: 2_000_000,
                size_bytes: fs::metadata(&seg1).unwrap().len(),
                is_keyframe_start: true,
                media_timescale: 90_000,
                media_start_value: 0,
                host_anchor_us: 0,
            })
            .unwrap();

        journal
            .append(JournalRecord::SegmentCommitted {
                seq: 1,
                track_id: "screen".into(),
                relative_path: "media/screen/000003.mp4".into(),
                start_us: 2_000_000,
                end_us: 4_000_000,
                size_bytes: 1024,
                is_keyframe_start: true,
                media_timescale: 90_000,
                media_start_value: 0,
                host_anchor_us: 0,
            })
            .unwrap();

        let report = RecoveryEngine::scan_and_recover(project_dir).unwrap();
        let screen_rep = &report.track_reports["screen"];

        assert_eq!(screen_rep.valid_segments, 1, "seg1 is valid");
        assert_eq!(screen_rep.missing_segments, 1, "seg3 zero dummy rejected");
        assert_eq!(
            screen_rep.unindexed_recovered_segments, 1,
            "seg2 discovered"
        );
    }

    fn recovered_records(project_dir: &Path) -> Vec<(String, u64, u64)> {
        ProjectJournal::read_records_from_path(project_dir.join("journal.jsonl"))
            .unwrap()
            .into_iter()
            .filter_map(|record| match record {
                JournalRecord::UnindexedSegmentRecovered {
                    relative_path,
                    start_us,
                    end_us,
                    ..
                } => Some((relative_path, start_us, end_us)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn test_recovery_is_idempotent() {
        let dir = tempdir().unwrap();
        let project_dir = dir.path();
        let mic_dir = project_dir.join("media").join("mic");
        fs::create_dir_all(&mic_dir).unwrap();
        fs::write(
            mic_dir.join("000001.wav"),
            crate::fixtures::generate_valid_wav_segment(1_000_000, 48_000, 1),
        )
        .unwrap();

        let first = RecoveryEngine::scan_and_recover(project_dir).unwrap();
        let after_first = recovered_records(project_dir);
        assert_eq!(after_first.len(), 1);

        let second = RecoveryEngine::scan_and_recover(project_dir).unwrap();
        assert_eq!(
            recovered_records(project_dir),
            after_first,
            "a second pass must not append or re-time recovered segments"
        );
        assert_eq!(second.total_journal_entries, first.total_journal_entries);
        assert_eq!(second.recoverable_duration_us, 1_000_000);
        let mic = &second.track_reports["mic"];
        assert_eq!(mic.valid_segments, 1);
        assert_eq!(mic.unindexed_recovered_segments, 0);
    }

    #[test]
    fn test_recovery_places_orphans_in_segment_order() {
        let dir = tempdir().unwrap();
        let project_dir = dir.path();
        let mic_dir = project_dir.join("media").join("mic");
        fs::create_dir_all(&mic_dir).unwrap();
        // Created in reverse order; each WAV starts at local time zero.
        fs::write(
            mic_dir.join("000010.wav"),
            crate::fixtures::generate_valid_wav_segment(2_000_000, 48_000, 1),
        )
        .unwrap();
        fs::write(
            mic_dir.join("000002.wav"),
            crate::fixtures::generate_valid_wav_segment(1_000_000, 48_000, 1),
        )
        .unwrap();

        RecoveryEngine::scan_and_recover(project_dir).unwrap();
        assert_eq!(
            recovered_records(project_dir),
            vec![
                ("media/mic/000002.wav".to_string(), 0, 1_000_000),
                ("media/mic/000010.wav".to_string(), 1_000_000, 3_000_000),
            ]
        );
    }

    #[test]
    fn test_recovery_fails_when_journal_cannot_be_written() {
        let dir = tempdir().unwrap();
        let project_dir = dir.path();
        let mic_dir = project_dir.join("media").join("mic");
        fs::create_dir_all(&mic_dir).unwrap();
        let orphan = mic_dir.join("000001.wav");
        fs::write(
            &orphan,
            crate::fixtures::generate_valid_wav_segment(1_000_000, 48_000, 1),
        )
        .unwrap();
        let journal_path = project_dir.join("journal.jsonl");
        fs::write(&journal_path, b"").unwrap();
        let mut permissions = fs::metadata(&journal_path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&journal_path, permissions.clone()).unwrap();

        let result = RecoveryEngine::scan_and_recover(project_dir);

        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&journal_path, permissions).unwrap();
        assert!(result.is_err(), "an unpersisted index must not report success");
        assert!(orphan.exists(), "the orphan stays for a later retry");
        assert!(
            !project_dir.join("manifest.json").exists(),
            "the manifest is not reconciled before the index is durable"
        );
    }

    #[test]
    fn test_recovery_rejects_path_traversal() {
        let dir = tempdir().unwrap();
        let journal = ProjectJournal::open_or_create(dir.path()).unwrap();
        journal
            .append(JournalRecord::SegmentCommitted {
                seq: 0,
                track_id: "screen".into(),
                relative_path: "../../../etc/passwd".into(),
                start_us: 0,
                end_us: 1000,
                size_bytes: 10,
                is_keyframe_start: true,
                media_timescale: 0,
                media_start_value: 0,
                host_anchor_us: 0,
            })
            .unwrap();

        let res = RecoveryEngine::scan_and_recover(dir.path());
        assert!(matches!(res, Err(RecoveryError::InvalidPath(_))));
    }

    #[test]
    fn test_recovery_salvages_valid_temp_segment() {
        let dir = tempdir().unwrap();
        let project_dir = dir.path();

        let screen_dir = project_dir.join("media").join("screen");
        fs::create_dir_all(&screen_dir).unwrap();

        // Half-written segment from a crashed session
        let temp_seg = screen_dir.join("000007.mp4.tmp");
        write_valid_fmp4_header(&temp_seg);
        assert!(temp_seg.exists());

        let report = RecoveryEngine::scan_and_recover(project_dir).unwrap();
        let screen_rep = &report
            .track_reports
            .get("screen")
            .expect("screen track should appear in recovery report");

        // The valid temp file must be salvaged as one unindexed segment.
        assert_eq!(
            screen_rep.unindexed_recovered_segments, 1,
            "valid temp segment must be salvaged"
        );

        // The temp file must be renamed away to a committed name.
        assert!(!temp_seg.exists(), "temp file should be renamed");
        let committed = screen_dir.join("000007.mp4");
        assert!(committed.exists(), "renamed committed file must exist");

        // A journal record for the recovered segment must be appended.
        let journal = ProjectJournal::open_or_create(project_dir).unwrap();
        let records = journal.read_all().unwrap();
        assert!(
            records.iter().any(|r| matches!(
                r,
                JournalRecord::UnindexedSegmentRecovered { relative_path, .. }
                    if relative_path == "media/screen/000007.mp4"
            )),
            "journal should contain the salvaged segment record"
        );
    }

    #[test]
    fn test_recovery_rejects_invalid_temp_segment() {
        let dir = tempdir().unwrap();
        let project_dir = dir.path();

        let screen_dir = project_dir.join("media").join("screen");
        fs::create_dir_all(&screen_dir).unwrap();

        // Corrupt temp segment (zero-filled) — must be deleted, not journaled.
        let bad_temp = screen_dir.join("000009.mp4.tmp");
        fs::write(&bad_temp, vec![0u8; 1024]).unwrap();

        // Pre-existing committed file with the same name should not be overwritten.
        let good_committed = screen_dir.join("000010.mp4");
        write_valid_fmp4_header(&good_committed);
        let dup_temp = screen_dir.join("000010.mp4.tmp");
        write_valid_fmp4_header(&dup_temp);

        let report = RecoveryEngine::scan_and_recover(project_dir).unwrap();

        // The bad temp must be deleted, not journaled.
        assert!(!bad_temp.exists(), "invalid temp must be deleted");

        // The duplicate temp must be deleted because a committed file with the
        // same name already exists.
        assert!(!dup_temp.exists(), "duplicate temp must be deleted");

        // The committed file must survive untouched.
        assert!(good_committed.exists());

        // The good committed file is not in the journal, so it is
        // discovered as one unindexed recovery. The bad temp and the
        // duplicate temp do not contribute to this counter.
        let screen_rep = report
            .track_reports
            .get("screen")
            .expect("screen track should be present");
        assert_eq!(
            screen_rep.unindexed_recovered_segments, 1,
            "only the pre-existing good committed file is recovered"
        );
        // No temp file should have been promoted to a journal record.
        let journal = ProjectJournal::open_or_create(project_dir).unwrap();
        let records = journal.read_all().unwrap();
        for record in &records {
            if let JournalRecord::UnindexedSegmentRecovered { relative_path, .. } = record {
                assert_ne!(
                    relative_path, "media/screen/000009.mp4",
                    "bad temp must not be journaled"
                );
            }
        }
    }
}
