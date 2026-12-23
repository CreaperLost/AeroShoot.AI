//! Scheduling while recording: the recorder runs in the background behind a
//! full-screen app, which Windows 11 would otherwise treat as low priority.
use super::gpu;
use ::windows::core::w;
use ::windows::Win32::Foundation::HANDLE;
use ::windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, GetCurrentProcess,
    ProcessPowerThrottling, SetPriorityClass, SetProcessInformation, HIGH_PRIORITY_CLASS,
    NORMAL_PRIORITY_CLASS, PROCESS_CREATION_FLAGS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE,
};

/// Opts the process out of power throttling (efficiency cores, coarse timers)
/// and ahead of a busy game on the CPU and GPU, until dropped.
pub struct PerformanceGuard(());

impl PerformanceGuard {
    pub fn begin() -> Self {
        // Controlled and off: never throttle.
        set_power_throttling(
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        );
        // Covers the encoder's own worker threads too. Recording needs a few
        // percent of one core, so the game keeps practically all of the CPU.
        set_priority(HIGH_PRIORITY_CLASS);
        prioritize_gpu(true);
        Self(())
    }
}

impl Drop for PerformanceGuard {
    fn drop(&mut self) {
        // Nothing controlled: Windows decides again.
        set_power_throttling(0);
        set_priority(NORMAL_PRIORITY_CLASS);
        prioritize_gpu(false);
    }
}

fn prioritize_gpu(prioritized: bool) {
    if let Ok(gpu) = gpu::shared() {
        gpu.prioritize(prioritized);
    }
}

fn set_priority(class: PROCESS_CREATION_FLAGS) {
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), class) };
}

/// Best effort: older Windows versions reject flags they do not know.
fn set_power_throttling(control_mask: u32) {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control_mask,
        StateMask: 0,
    };
    let _ = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const _,
            std::mem::size_of_val(&state) as u32,
        )
    };
}

/// Registers the current thread as a capture thread with the multimedia
/// scheduler, so a game using every CPU core does not delay frame pacing.
pub struct CaptureThreadPriority(Option<HANDLE>);

impl CaptureThreadPriority {
    pub fn raise() -> Self {
        let mut task = 0;
        Self(unsafe { AvSetMmThreadCharacteristicsW(w!("Capture"), &mut task) }.ok())
    }
}

impl Drop for CaptureThreadPriority {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}
