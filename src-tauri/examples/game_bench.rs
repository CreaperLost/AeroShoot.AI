//! Measures what recording costs a game. A child process runs a synthetic,
//! uncapped, GPU-bound borderless-fullscreen "game"; this process records it
//! through the real lifecycle commands, alternating idle and recording phases.
//!
//!   cargo run --release --no-default-features --example game_bench -- '<options JSON>'...
//!
//! Each argument is a named variant: `name={"fps":60,"captureMouse":false}`,
//! merged over 1080p60 display capture; `"sourceId":"game"` captures the game
//! window. The game is a steady dark grey behind other windows; minimize them
//! for a display capture that sees it. Single runs vary by several percent, so
//! compare averages. Tune with AEROSHOOT_BENCH_LOAD (shader iterations),
//! AEROSHOOT_BENCH_FRAMEGEN, AEROSHOOT_BENCH_FPS, AEROSHOOT_BENCH_JITTER,
//! AEROSHOOT_BENCH_STALL (see below), AEROSHOOT_BENCH_SECONDS, AEROSHOOT_BENCH_ROUNDS; AEROSHOOT_BENCH_KEEP keeps
//! the recordings.
#[cfg(not(windows))]
fn main() {
    eprintln!("game_bench is Windows only");
}

#[cfg(windows)]
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--game") {
        game::run();
    } else if std::env::args().nth(1).as_deref() == Some("--burn") {
        // Ends by itself in case the benchmark is killed.
        let began = std::time::Instant::now();
        while began.elapsed().as_secs() < 60 {
            std::hint::spin_loop();
        }
    } else {
        bench::run();
    }
}

#[cfg(windows)]
fn env(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[cfg(windows)]
mod bench {
    use super::env;
    use aeroshoot_lib::commands::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use windows::core::w;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

    fn cpu_seconds() -> f64 {
        let mut t = [FILETIME::default(); 4];
        let [a, b, k, u] = &mut t;
        unsafe { GetProcessTimes(GetCurrentProcess(), a, b, k, u).unwrap() };
        let seconds = |t: &FILETIME| {
            ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) as f64 / 1e7
        };
        seconds(k) + seconds(u)
    }

    /// AEROSHOOT_BENCH_STALL: freeze the screen recorder's thread this many
    /// milliseconds every second, as a game that fills the GPU does.
    fn stall_recorder(ms: u64) -> Option<std::sync::mpsc::Sender<()>> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::*;
        use windows::Win32::System::Threading::*;
        if ms == 0 {
            return None;
        }
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).unwrap();
            let mut entry = THREADENTRY32 {
                dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut screen = None;
            let mut more = Thread32First(snapshot, &mut entry).is_ok();
            while more && screen.is_none() {
                if entry.th32OwnerProcessID == std::process::id() {
                    let access = THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION;
                    if let Ok(thread) = OpenThread(access, false, entry.th32ThreadID) {
                        let name = GetThreadDescription(thread)
                            .ok()
                            .and_then(|name| name.to_string().ok());
                        if name.as_deref() == Some("aeroshoot-screen") {
                            screen = Some(thread);
                        } else {
                            let _ = CloseHandle(thread);
                        }
                    }
                }
                more = Thread32Next(snapshot, &mut entry).is_ok();
            }
            let screen = screen.expect("the screen recorder is running");
            while stopped.recv_timeout(Duration::from_secs(1))
                == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                SuspendThread(screen);
                std::thread::sleep(Duration::from_millis(ms));
                ResumeThread(screen);
            }
            let _ = CloseHandle(screen);
            let _ = CloseHandle(snapshot);
        });
        Some(stop)
    }

    /// (average fps, 1% low fps, worst frame ms)
    fn summary(frames_us: &[u32]) -> (f64, f64, f64) {
        let mut sorted = frames_us.to_vec();
        sorted.sort_unstable();
        let total: u64 = sorted.iter().map(|&f| u64::from(f)).sum();
        let slow = &sorted[sorted.len() - (sorted.len() / 100).max(1)..];
        let slow_avg = slow.iter().map(|&f| f64::from(f)).sum::<f64>() / slow.len() as f64;
        (
            sorted.len() as f64 * 1e6 / total as f64,
            1e6 / slow_avg,
            f64::from(*sorted.last().unwrap()) / 1e3,
        )
    }

    pub fn run() {
        let variants: Vec<(String, serde_json::Value)> = std::env::args()
            .skip(1)
            .map(|arg| {
                let (name, json) = arg.split_once('=').expect("name={json}");
                (
                    name.to_string(),
                    serde_json::from_str(json).expect("options JSON"),
                )
            })
            .collect();
        let camera = list_devices_impl().cameras.into_iter().next().map(|c| c.id);
        let seconds = Duration::from_secs(env("AEROSHOOT_BENCH_SECONDS", 10));
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--game")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let frames = Arc::new(Mutex::new(Vec::<u32>::new()));
        let sink = frames.clone();
        let output = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let batch: Vec<u32> = line.split(' ').filter_map(|v| v.parse().ok()).collect();
                sink.lock().unwrap().extend(batch);
            }
        });
        let measure = |length: Duration| {
            frames.lock().unwrap().clear();
            let (cpu, began) = (cpu_seconds(), Instant::now());
            std::thread::sleep(length);
            let cpu = (cpu_seconds() - cpu) / began.elapsed().as_secs_f64() * 100.0;
            (summary(&frames.lock().unwrap()), cpu)
        };
        std::thread::sleep(Duration::from_secs(4));
        // A game that also keeps the CPU busy: AEROSHOOT_BENCH_CPU threads.
        let mut burners: Vec<_> = (0..env("AEROSHOOT_BENCH_CPU", 0))
            .map(|_| {
                Command::new(std::env::current_exe().unwrap())
                    .arg("--burn")
                    .spawn()
                    .unwrap()
            })
            .collect();
        let dir = tempfile::tempdir().unwrap();
        println!(
            "{:<16} {:>8} {:>8} {:>7} {:>9} {:>9} {:>7} {:>6} {:>8}",
            "variant",
            "idle fps",
            "rec fps",
            "cost",
            "idle 1%",
            "rec 1%",
            "worst",
            "cpu*",
            "dropped"
        );
        for _ in 0..env("AEROSHOOT_BENCH_ROUNDS", 2) {
            for (name, overrides) in &variants {
                let (idle, _) = measure(seconds / 2);
                let state = AppState::new(dir.path().to_path_buf());
                let mut options = serde_json::json!({
                    "sourceId": "display:1", "captureScreen": true, "captureSystemAudio": false,
                    "fps": 60, "resolution": "1080p", "videoBitrateBps": 20_000_000,
                    "captureMouse": false, "captureKeyboard": false,
                });
                for (key, value) in overrides.as_object().unwrap() {
                    options[key] = value.clone();
                }
                if options["cameraId"] == "first" {
                    options["cameraId"] = serde_json::json!(camera);
                }
                if options["sourceId"] == "game" {
                    let hwnd = unsafe { FindWindowW(w!("AeroShootGameBench"), None) }.unwrap();
                    options["sourceId"] = format!("window:{}", hwnd.0 as usize).into();
                }
                let options: StartRecordingOptions = serde_json::from_value(options).unwrap();
                start_recording_impl(&state, options).unwrap();
                std::thread::sleep(Duration::from_secs(1));
                let before = get_session_status_impl(&state).dropped_frames;
                let stalls = stall_recorder(env("AEROSHOOT_BENCH_STALL", 0));
                let (recording, cpu) = measure(seconds);
                drop(stalls);
                let dropped = get_session_status_impl(&state).dropped_frames - before;
                stop_recording_impl(&state).unwrap();
                std::thread::sleep(Duration::from_secs(1));
                let (idle_after, _) = measure(seconds / 2);
                let idle_fps = (idle.0 + idle_after.0) / 2.0;
                println!(
                    "{name:<16} {idle_fps:>8.1} {:>8.1} {:>6.1}% {:>9.1} {:>9.1} {:>5.1}ms {cpu:>5.1}% {dropped:>8}",
                    recording.0,
                    (1.0 - recording.0 / idle_fps) * 100.0,
                    (idle.1 + idle_after.1) / 2.0,
                    recording.1,
                    recording.2,
                );
            }
        }
        println!("* recorder process, percent of one CPU core");
        if std::env::var_os("AEROSHOOT_BENCH_KEEP").is_some() {
            println!("recordings kept in {}", dir.keep().display());
        }
        for burner in &mut burners {
            let _ = burner.kill();
            let _ = burner.wait();
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(windows)]
mod game {
    use super::env;
    use std::io::Write;
    use std::time::Instant;
    use windows::core::{s, w, Interface};
    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::*;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const SHADER: &str = r#"
cbuffer C : register(b0) { float t; uint n; float2 size; uint id; uint3 pad; };
float4 vs(uint id : SV_VertexID) : SV_Position {
    return float4(id == 2 ? 3 : -1, id == 1 ? 3 : -1, 0, 1);
}
float4 ps(float4 p : SV_Position) : SV_Target {
    float2 z = p.xy / size * 3 - 1.5; float a = 0;
    [loop] for (uint i = 0; i < n; i++) {
        z = float2(sin(z.y * 1.7 + t) + z.x * 0.5, cos(z.x * 1.3 - t) + z.y * 0.5);
        a += dot(z, z) * 0.01;
    }
    // Same GPU work, but a steady dark grey: never flashes. The tiny term keeps
    // the compiler from removing the loop.
    // A slow, dim marker (240 px/s) shows how evenly time passes in a recording.
    float offset = p.x - fmod(t * 240, 1920);
    float marker = p.y > 500 && p.y < 560 && offset >= 0 && offset < 160 ? 0.15 : 0;
    // The frame number as 16 dim blocks, so a recording shows which frames it
    // holds.
    if (p.y >= 600 && p.y < 632 && p.x < 512)
        marker = (id >> uint(p.x / 32)) & 1 ? 0.3 : 0;
    return float4(0.08.xxx + saturate(a) * 0.004 + marker, 1);
}"#;

    unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    fn compile(entry: windows::core::PCSTR, target: windows::core::PCSTR) -> ID3DBlob {
        let mut blob = None;
        unsafe {
            D3DCompile(
                SHADER.as_ptr() as *const _,
                SHADER.len(),
                None,
                None,
                None,
                entry,
                target,
                0,
                0,
                &mut blob,
                None,
            )
            .unwrap()
        };
        blob.unwrap()
    }

    fn bytes(blob: &ID3DBlob) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
        }
    }

    pub fn run() {
        let load = env("AEROSHOOT_BENCH_LOAD", 600) as u32;
        let framegen = env("AEROSHOOT_BENCH_FRAMEGEN", 0) != 0;
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                lpszClassName: w!("AeroShootGameBench"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let (width, height) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("AeroShootGameBench"),
                w!("AeroShoot game benchmark"),
                WS_POPUP,
                0,
                0,
                width,
                height,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            // Behind every other window, without taking focus.
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_BOTTOM),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .unwrap();
            let (device, context) = (device.unwrap(), context.unwrap());
            let factory: IDXGIFactory2 = device
                .cast::<IDXGIDevice>()
                .unwrap()
                .GetAdapter()
                .unwrap()
                .GetParent()
                .unwrap();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width as u32,
                Height: height as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32,
                ..Default::default()
            };
            let chain = factory
                .CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)
                .unwrap();
            let (mut vs, mut ps) = (None, None);
            device
                .CreateVertexShader(bytes(&compile(s!("vs"), s!("vs_5_0"))), None, Some(&mut vs))
                .unwrap();
            device
                .CreatePixelShader(bytes(&compile(s!("ps"), s!("ps_5_0"))), None, Some(&mut ps))
                .unwrap();
            let mut constants = None;
            let buffer = D3D11_BUFFER_DESC {
                ByteWidth: 32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            device
                .CreateBuffer(&buffer, None, Some(&mut constants))
                .unwrap();
            let constants = constants.unwrap();
            let back: ID3D11Texture2D = chain.GetBuffer(0).unwrap();
            let mut target = None;
            device
                .CreateRenderTargetView(&back, None, Some(&mut target))
                .unwrap();
            let viewport = D3D11_VIEWPORT {
                Width: width as f32,
                Height: height as f32,
                MaxDepth: 1.0,
                ..Default::default()
            };
            let began = Instant::now();
            // AEROSHOOT_BENCH_FPS: frames shown per second, generated ones
            // included; uncapped without it.
            let interval = match env("AEROSHOOT_BENCH_FPS", 0) {
                0 => None,
                fps => Some(std::time::Duration::from_secs_f64(1.0 / fps as f64)),
            };
            let mut next_present = Instant::now();
            let mut deadline = next_present;
            let jitter = env("AEROSHOOT_BENCH_JITTER", 0);
            let mut noise = 1u32;
            let mut last = Instant::now();
            let mut batch = String::new();
            let mut count = 0;
            loop {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                let mut data = [0u8; 32];
                data[0..4].copy_from_slice(&began.elapsed().as_secs_f32().to_le_bytes());
                // AEROSHOOT_BENCH_FRAMEGEN: every other frame is a cheap
                // "generated" one, so frames arrive in uneven pairs.
                let generated = framegen && count % 2 == 1;
                let cost = if generated { load / 8 } else { load };
                data[4..8].copy_from_slice(&cost.to_le_bytes());
                data[8..12].copy_from_slice(&(width as f32).to_le_bytes());
                data[12..16].copy_from_slice(&(height as f32).to_le_bytes());
                data[16..20].copy_from_slice(&(count as u32).to_le_bytes());
                context.UpdateSubresource(&constants, 0, None, data.as_ptr() as *const _, 0, 0);
                context.RSSetViewports(Some(&[viewport]));
                context.OMSetRenderTargets(Some(&[target.clone()]), None);
                context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                context.VSSetShader(vs.as_ref(), None);
                context.PSSetShader(ps.as_ref(), None);
                context.PSSetConstantBuffers(0, Some(&[Some(constants.clone())]));
                context.Draw(3, 0);
                if let Some(interval) = interval {
                    // A capped game: every frame, real or generated, is shown
                    // on its own evenly spaced deadline.
                    context.Flush();
                    while Instant::now() < next_present {
                        std::hint::spin_loop();
                    }
                    deadline = (deadline + interval).max(Instant::now() - interval);
                    // AEROSHOOT_BENCH_JITTER: microseconds each frame can be
                    // late, like unevenly paced generated frames.
                    noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                    let late = u64::from(noise >> 8) % (jitter + 1);
                    next_present = deadline + std::time::Duration::from_micros(late);
                }
                let _ = chain.Present(0, DXGI_PRESENT_ALLOW_TEARING);
                batch.push_str(&format!("{} ", last.elapsed().as_micros()));
                last = Instant::now();
                count += 1;
                if count % 16 == 0 {
                    let mut out = std::io::stdout().lock();
                    // The benchmark process is gone: stop.
                    if writeln!(out, "{batch}").and_then(|_| out.flush()).is_err() {
                        return;
                    }
                    batch.clear();
                }
            }
        }
    }
}
