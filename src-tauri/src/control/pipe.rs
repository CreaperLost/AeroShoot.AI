//! The control connection on Windows: a named pipe only this Windows account can open, closed to
//! other computers, that this process must be first to create (so nothing can sit on its name).
use super::{Controller, Host, Request};
use std::ffi::c_void;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, PipeMode, ServerOptions};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// The longest request line.
const MAX_LINE: u64 = 64 * 1024;

/// This Windows account's SID as text.
fn account() -> Result<String, String> {
    let failed = |e: windows::core::Error| format!("Could not read this account: {e}");
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(failed)?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        // u64s keep TOKEN_USER, which comes first, aligned.
        let mut buffer = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let read = GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            (buffer.len() * 8) as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        read.map_err(failed)?;
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).map_err(failed)?;
        let name = text.to_string().map_err(|e| e.to_string());
        LocalFree(Some(HLOCAL(text.0.cast())));
        name
    }
}

/// One pipe per account. Debug builds only: `AEROSHOOT_CONTROL_DEV=<name>` gives a development
/// copy a pipe of its own, beside the installed recorder.
pub fn endpoint() -> Result<String, String> {
    #[allow(unused_mut)]
    let mut name = format!(r"\\.\pipe\aeroshoot-control-{}", account()?);
    #[cfg(debug_assertions)]
    if let Ok(dev) = std::env::var("AEROSHOOT_CONTROL_DEV") {
        let dev: String = dev
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(16)
            .collect();
        if !dev.is_empty() {
            name = format!("{name}-{dev}");
        }
    }
    Ok(name)
}

/// Lets only this account open the pipe, with nothing inherited (`P`).
struct OwnerOnly(PSECURITY_DESCRIPTOR);

// Only read, by the system, while pipes are created.
unsafe impl Send for OwnerOnly {}
unsafe impl Sync for OwnerOnly {}

impl OwnerOnly {
    fn new() -> Result<Self, String> {
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{})", account()?));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .map_err(|e| format!("Could not make the control pipe private: {e}"))?;
        Ok(Self(descriptor))
    }

    fn create(&self, name: &str, first: bool) -> std::io::Result<NamedPipeServer> {
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0 .0,
            bInheritHandle: false.into(),
        };
        let mut options = ServerOptions::new();
        options
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .pipe_mode(PipeMode::Byte);
        // The attributes are copied while the pipe is created.
        unsafe {
            options
                .create_with_security_attributes_raw(name, &mut attributes as *mut _ as *mut c_void)
        }
    }
}

impl Drop for OwnerOnly {
    fn drop(&mut self) {
        unsafe { LocalFree(Some(HLOCAL(self.0 .0))) };
    }
}

/// Serves `controller` on `name` from a thread of its own, for the life of the process. An error
/// means another recorder already listens there.
pub fn serve<H: Host>(name: String, controller: Arc<Controller<H>>) -> Result<(), String> {
    let (ready, listening) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("aeroshoot-control".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => return drop(ready.send(Err(e.to_string()))),
            };
            runtime.block_on(async move {
                let bound = OwnerOnly::new().and_then(|security| {
                    let next = security
                        .create(&name, true)
                        .map_err(|e| format!("Another AeroShoot listens already: {e}"))?;
                    Ok((security, next))
                });
                let (security, mut next) = match bound {
                    Ok(bound) => bound,
                    Err(e) => return drop(ready.send(Err(e))),
                };
                let _ = ready.send(Ok(()));
                loop {
                    if next.connect().await.is_err() {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        continue;
                    }
                    let fresh = loop {
                        match security.create(&name, false) {
                            Ok(fresh) => break fresh,
                            Err(e) => {
                                eprintln!("[AeroShoot] Control pipe: {e}");
                                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                            }
                        }
                    };
                    let client = std::mem::replace(&mut next, fresh);
                    tokio::spawn(converse(client, controller.clone()));
                }
            });
        })
        .map_err(|e| e.to_string())?;
    listening.recv().map_err(|e| e.to_string())?
}

async fn read_line(from: impl AsyncRead + Unpin) -> Option<String> {
    let mut line = String::new();
    BufReader::new(from.take(MAX_LINE))
        .read_line(&mut line)
        .await
        .ok()
        .filter(|&n| n > 0)?;
    Some(line)
}

/// One request and its answer; a `hold` then stays until the editor's end closes.
async fn converse<H: Host>(mut client: NamedPipeServer, controller: Arc<Controller<H>>) {
    let Some(line) = read_line(&mut client).await else {
        return;
    };
    let hold = matches!(serde_json::from_str(&line), Ok(Request::Hold));
    let worker = controller.clone();
    // Starting waits for the countdown, stopping for the files: never on this thread.
    let Ok(answer) = tokio::task::spawn_blocking(move || worker.answer(&line)).await else {
        return;
    };
    if hold {
        controller.hold();
    }
    let sent = client.write_all(format!("{answer}\n").as_bytes()).await;
    if hold {
        if sent.is_ok() {
            let mut rest = [0u8; 64];
            while matches!(client.read(&mut rest).await, Ok(n) if n > 0) {}
        }
        let _ = tokio::task::spawn_blocking(move || controller.let_go()).await;
    } else {
        // Closing at once could drop an answer the editor has not read yet.
        let mut rest = [0u8; 1];
        let _ =
            tokio::time::timeout(std::time::Duration::from_secs(5), client.read(&mut rest)).await;
    }
}

/// Sends one request to the recorder that listens on `name`; `None` when there is none.
pub fn ask(name: &str, request: &str) -> Option<serde_json::Value> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        let mut pipe = ClientOptions::new().open(name).ok()?;
        pipe.write_all(format!("{request}\n").as_bytes())
            .await
            .ok()?;
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), read_line(&mut pipe));
        serde_json::from_str(&answer.await.ok()??).ok()
    })
}
