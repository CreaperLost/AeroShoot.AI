# Code review findings

Review date: 2026-10-17. Scope: current working tree, including uncommitted changes. Findings were saved incrementally. Application source was not modified. Priorities: P1 = high, P2 = medium. Seven findings: four P1 and three P2.

## 1. [P1] A stalled camera can prevent recording from stopping indefinitely

- Locations: `src-tauri/src/capture/windows/record/camera.rs:163-177, 262-291`; `src-tauri/src/capture/windows/record/mod.rs:46-49, 107-115`.
- The camera worker calls synchronous `ReadSample` and only checks stop/finalize commands between reads. `stop_tracks` then performs an unconditional thread join. If a camera or virtual camera stalls without returning a frame or error, Stop never completes. The pause reply has a timeout, but subsequently stopping still waits on the same blocked worker.
- Recommendation: use asynchronous source-reader callbacks or an independently accessible shutdown/cancellation mechanism that interrupts the pending read. Bound shutdown and propagate a terminal error without leaving workers writing into a released project.
- Validation: traced the command loop and join path. Hardware stall reproduction remains necessary; test with a virtual camera that stops supplying frames while retaining its stream.

## 2. [P1] Re-running recovery duplicates recovered segments in the journal

- Locations: `src-tauri/src/project/recovery.rs:110-174, 282-285, 433-463`.
- The initial journal scan handles only `SegmentCommitted` and `PauseEnded`; it ignores existing `UnindexedSegmentRecovered` records. Consequently, files recovered on a previous run are treated as unindexed again and another recovery record is appended for each one. Existing recovered timestamps are also discarded and recomputed. Repeated recovery therefore grows the index with duplicate paths and can change placement of recovered media.
- Recommendation: handle both segment record variants when building the indexed-path set, validating files, and restoring track end times. Deduplicate by stable segment identity.
- Validation: traced two consecutive recovery passes. Add a regression that recovers an orphan segment twice and asserts unchanged journal record count and timing.

## 3. [P1] Recovery reports success even when persisting the recovered index fails

- Location: `src-tauri/src/project/recovery.rs:434-462`.
- Both opening the journal and appending recovery records discard errors. On a write failure, the code still saves the recovered manifest and returns success, including the intended records in `total_journal_entries`. The reported recovery can therefore claim indexed media that was never durably indexed, especially during disk exhaustion or a journal permission failure.
- Recommendation: propagate journal open/append errors and only report committed records; save the reconciled manifest after successful index persistence. Preserve orphan files so recovery can be retried.
- Validation: direct error-path inspection; test with a readable but unwritable journal or an injected append failure.

## 4. [P2] Orphan segments are placed in filesystem enumeration order

- Locations: `src-tauri/src/project/recovery.rs:214-216, 307-314, 402-409`.
- Recovery iterates `read_dir` without sorting and assigns zero-based container segments to the current track end. WAV segments and independently encoded MP4s can have local timestamps starting at zero. With multiple orphan files, an arbitrary enumeration order can place segment 3 before segment 2, permanently writing the wrong playback order to the journal.
- Recommendation: collect candidates per track and sort by parsed segment index before reconstructing timing; use trustworthy session timing metadata when available. Do not rely on directory order.
- Validation: algorithm inspection. Test with multiple zero-start orphan files supplied in reverse index order and assert ascending placement.

## 5. [P1] WAV validation accepts truncated payloads and can panic on malformed formats

- Location: `src-tauri/src/project/media_validator.rs:725-760`.
- `validate_wav` trusts each declared chunk length without verifying that the chunk fits in the file. A 44-byte WAV header declaring a nonempty data payload is accepted as recoverable audio even though no audio bytes exist. It also accepts any nonzero bits-per-sample: one channel with one bit per sample passes the guard but computes zero bytes per sample and divides by zero. Recovery or segment validation can therefore misreport missing media or panic instead of returning a validation error.
- Recommendation: check RIFF/chunk bounds, require an actual supported format chunk, validate block alignment and complete payload frames, and account for odd-sized chunk padding. Reuse the stricter PCM parser where appropriate.
- Validation: direct arithmetic and bounds inspection. Regression inputs: header-only WAV declaring 96,000 data bytes; WAV with channels=1 and bits-per-sample=1; a valid WAV with an odd-sized ancillary chunk.

## 6. [P2] Windows publication validates every segment twice and serializes tracks during disk work

- Locations: `src-tauri/src/capture/windows/record/track.rs:126-138`; `src-tauri/src/capture/segments.rs:162-185`; `src-tauri/src/project/segment_writer.rs:232-248`.
- `TrackContext::publish` parses the media to get its timescale, then `commit_native_segment` parses the same file again. The second validation and file synchronization execute while holding the shared writers-map mutex, so independent screen, webcam, and audio publisher threads serialize their validation and disk work. This increases publication and pause/stop latency, particularly when several tracks rotate together on slow storage.
- Recommendation: keep one authoritative validation at the commit boundary and return/reuse its metadata. Store independently locked per-track writers so the global map lock only protects lookup; retain journal ordering and all required durability barriers.
- Validation: call-path inspection; no speedup claimed without profiling. Measure multi-track rotation and pause latency before/after on slow storage.

## 7. [P2] Dragging microphone gain queues full preview shutdowns and restarts

- Locations: `front-end/src/components/canvas/CapturePreview.tsx:6-10, 16-24`; `front-end/src/components/recording-hud/MicGainSlider.tsx:116-117`; `src-tauri/src/capture/windows/preview.rs:29-38, 47-80`.
- Gain is an effect dependency. Each slider update runs cleanup (`configure(false)`) and queues a fresh full configuration behind all earlier requests. On Windows this stops and reopens screen, camera, microphone, and loopback capture. Rapid dragging therefore queues obsolete device restarts, creating preview interruptions and delayed response to the final value.
- Recommendation: update gain independently on the live meter, without rebuilding capture devices. Coalesce pending configuration updates so only the latest desired device configuration is applied, and reserve full shutdown for actual lifecycle/device changes.
- Validation: traced slider-to-effect-to-native-start behavior. Add a test that sends a burst of gain changes and verifies no device teardown and that the final gain wins.


## Verification

- `cargo test --offline --lib`: 120 passed, 18 failed, 5 ignored. Many failures report Windows `Access is denied (os error 5)` in filesystem publication/manifest operations, with related downstream assertion failures. This run does not establish whether those failures are application defects or sandbox-specific restrictions; they are not counted as separate findings.
- `npm test -- --reporter=dot`: all 36 tests passed across 8 files.
- `npm run build`: TypeScript checking and Vite production build passed.

## Review limits

This is a targeted static review of recording lifecycle, Windows capture/publication, project persistence/recovery and validation, and frontend recording/preview controls. Findings describe concrete code paths; the suggested regression scenarios have not been implemented or executed in this review. Existing passing tests do not cover those scenarios. No native recording, camera-stall reproduction, performance benchmark, or macOS runtime verification was performed. The Rust filesystem failures require a follow-up run in an unrestricted normal development environment before attributing them to application behavior. This report is not a claim of exhaustive coverage.

