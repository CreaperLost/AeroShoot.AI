# The editor drives the recorder (Windows)

The editor's Record page chooses what to record and starts, pauses and ends it. Recording stays in
AeroShoot's own process: an editor that hangs, closes or is ended by force never costs a recording.
Code: `src-tauri/src/control/`. This file is the contract with the editor (its `src/recorder/`).

## Starting it

`aeroshoot.exe --from-editor` opens no window and touches no camera or microphone until a recording
starts. It quits when no editor connects within 20 s, and 5 s after the last one left if nothing
records. Started a second time it ends at once. Opened by the user meanwhile, AeroShoot asks the one
running to show its window instead of starting twice. Versions before 0.2.0 don't know the flag and
open their window.

## The connection

A named pipe, `\\.\pipe\aeroshoot-control-<the account's SID>`, that only this Windows account can
open and no other computer can reach. A connection carries one JSON line each way:
`{"cmd":"status"}` answers `{"ok":{…}}` or `{"error":"why, in words"}`. `hold` alone stays open: it
tells the recorder that the editor is there.

| `cmd` | Does |
|---|---|
| `hello` | `protocol` (now 1) and `version` |
| `hold` | The same, then the connection stays until the editor closes it |
| `devices` | `sources`, `cameras`, `mics`, `permissions` |
| `status` | The session as the window reads it, with `window`, `armed`, `keys`, `problem` and `finished` (the last recording that ended) |
| `start` | Records, and answers after the countdown |
| `arm`, `disarm` | Page Up starts this recording from any app, without a countdown |
| `pause`, `resume`, `stop` | `stop` answers once the files are finished |
| `show` | Opens AeroShoot's own window, with its preview and settings |

`start` and `arm` take `options` (`StartRecordingOptions`, as the window sends them), `partOf` (the
video's name: the recording is called "<video> - Part N", the first free number) and `keys` (Page Up
pauses and resumes, Page Down ends).

## When the editor goes away

- Nothing records: `arm` is undone, and the process quits.
- It records with the keys on: it goes on without a window, and Page Down ends it.
- It records without the keys, or another app holds them: AeroShoot's window opens, showing the
  recording and its buttons.

An editor that comes back connects again and finds the recording in `status`.

## Trying it without recording anything

`cargo run --example fake_recorder -- test C:\some\folder` serves the same connection with made-up
recordings; start a debug build of the editor with `AEROEDITS_RECORDER_DEV=test`.
