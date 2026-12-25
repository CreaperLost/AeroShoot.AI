//! The recorder's control connection with nothing behind it: no screen, camera or microphone is
//! touched, recordings are tiny made-up files and the global keys are not registered. For
//! building the editor's Record page and its tests (Windows, debug builds):
//!
//!   cargo run --example fake_recorder -- <pipe name's ending> <folder for the recordings>
//!
//! and the editor with `AEROEDITS_RECORDER_DEV=<the same ending>`.
#[cfg(windows)]
fn main() {
    use aeroshoot_lib::commands::AppState;
    use aeroshoot_lib::control::{pipe, Controller, Host};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Pretend(AppState, AtomicBool);
    impl Host for Pretend {
        fn state(&self) -> &AppState {
            &self.0
        }
        fn has_window(&self) -> bool {
            self.1.load(Ordering::SeqCst)
        }
        fn show(&self) -> Result<(), String> {
            println!("the window would open");
            self.1.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn set_keys(&self, record: bool, stop: bool) -> Result<(), String> {
            println!("keys: Page Up {record}, Page Down {stop}");
            Ok(())
        }
        fn changed(&self) {
            println!("now {:?}", self.0.state_machine.current());
        }
        fn quit(&self) {
            println!("nobody needs this recorder: it quits");
            std::process::exit(0);
        }
    }

    let mut args = std::env::args().skip(1);
    let (Some(ending), Some(folder)) = (args.next(), args.next()) else {
        eprintln!("usage: fake_recorder <pipe name's ending> <folder>");
        std::process::exit(2);
    };
    std::env::set_var("AEROSHOOT_CONTROL_DEV", ending);
    std::fs::create_dir_all(&folder).expect("the folder");
    let state = AppState::new_test(folder.into());
    let controller = Controller::new(Pretend(state, AtomicBool::new(false)));
    let name = pipe::endpoint().expect("the pipe's name");
    pipe::serve(name.clone(), controller).expect("the pipe");
    println!("listening on {name}");
    loop {
        std::thread::park();
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows only");
}
