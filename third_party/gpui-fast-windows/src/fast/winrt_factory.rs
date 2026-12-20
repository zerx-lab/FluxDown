// Modified by Longbridge for gpui-fast.
//! Keeps WinRT activation-factory DLLs loaded for as long as `windows-core`
//! caches pointers into them.
//!
//! `windows-core`'s `FactoryCache` stores agile activation factories (such as
//! `Windows.UI.ViewManagement.UISettings` in `Windows.UI.dll`) in process-global
//! statics via `core::mem::forget`. It only calls `CoIncrementMTAUsage` when
//! `RoGetActivationFactory` fails with `CO_E_NOTINITIALIZED`. Because
//! `WindowsPlatform::new` initializes an STA with `OleInitialize` first,
//! `RoGetActivationFactory` succeeds on the first try and `CoIncrementMTAUsage`
//! is never called. When the last `WindowsPlatform` in the process drops and
//! calls `OleUninitialize`, the process COM apartment count drops to zero,
//! `combase` unloads `Windows.UI.dll`, and the next `UISettings::new()` dereferences
//! a dangling vtable pointer in `FactoryCache` (`STATUS_ACCESS_VIOLATION`).
//!
//! Per `microsoft/windows-rs#1169`, `windows-rs` intentionally does not unload
//! `FactoryCache` entries and recommends keeping a process-lifetime MTA via
//! `CoIncrementMTAUsage`.

use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use windows::Win32::System::Com::CoIncrementMTAUsage;

/// Keeps the process-wide COM MTA alive so `OleUninitialize` on a STA thread
/// cannot drop the process apartment count to zero and unload WinRT factory DLLs
/// still referenced by `windows-core`'s process-global `FactoryCache` statics.
///
/// The returned MTA usage cookie is deliberately never decremented, matching
/// `windows-core::imp::factory_cache::load_factory`. If `CoIncrementMTAUsage`
/// fails, logs a warning and leaves `PINNED` unset so startup can continue and
/// a later platform creation can retry.
pub(crate) fn keep_factories_loaded() {
    static PINNED: AtomicBool = AtomicBool::new(false);
    static LOCK: Mutex<()> = Mutex::new(());

    if PINNED.load(Ordering::Acquire) {
        return;
    }
    let _guard = LOCK.lock();
    if PINNED.load(Ordering::Relaxed) {
        return;
    }
    match unsafe { CoIncrementMTAUsage() } {
        Ok(_) => PINNED.store(true, Ordering::Release),
        Err(error) => {
            log::warn!("unable to keep WinRT factories loaded: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use windows::UI::ViewManagement::UISettings;

    use crate::WindowsPlatform;

    const CHILD_ENV: &str = "GPUI_WINRT_FACTORY_CHILD";

    /// Spawns a fresh child process (where no sibling test threads hold COM open)
    /// and runs two sequential `WindowsPlatform` lifetimes that each activate
    /// `UISettings` and query `AutoHideScrollBars`, asserting neither returns an
    /// error. Without keeping the MTA alive across `OleUninitialize`, the first
    /// platform drop unloads `Windows.UI.dll` and the second activation faults
    /// with `STATUS_ACCESS_VIOLATION`.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn winrt_factories_survive_sequential_platform_lifetimes() {
        if std::env::var_os(CHILD_ENV).is_some() {
            for _ in 0..2 {
                let platform = WindowsPlatform::new(true).expect("WindowsPlatform::new(true)");
                let settings = UISettings::new().expect("UISettings::new");
                let _ = settings.AutoHideScrollBars().expect("AutoHideScrollBars");
                drop(platform);
            }
            return;
        }

        let exe = std::env::current_exe().expect("current test executable path");
        let output = Command::new(&exe)
            .args([
                "--exact",
                "fast::winrt_factory::tests::winrt_factories_survive_sequential_platform_lifetimes",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .output()
            .expect("failed to spawn isolated child test process");

        assert!(
            output.status.success(),
            "child process failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
