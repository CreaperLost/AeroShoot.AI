# Recorder backlog

Moved here from the AeroEdits roadmap on 24 Dec 2026. Both are in how the recorder writes long recordings, not in the editor.

## Fixed on Windows, 24 Dec 2026

Recordings made before this keep their old boundaries, so AeroEdits still has to tolerate them.

- **O03:** segments overlapped the next by up to a frame. Screen, mic and system audio now end exactly where the next segment starts; webcam to within a few µs, the resolution of its file. Each was checked on a real recording across a boundary.
- **O04:** system audio had a gap at every segment boundary: 10 ms of silence, or an overlap of about 160 ms on outputs that stamp sound ahead of time. The sound now runs through.

## Open

- **macOS:** its recorder has separate code and was not checked for either problem.
