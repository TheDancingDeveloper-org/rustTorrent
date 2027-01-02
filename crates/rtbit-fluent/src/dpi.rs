//! Windows high-DPI process awareness.
//!
//! Microsoft recommends Per-Monitor V2 DPI awareness for Win32 desktop apps:
//! <https://learn.microsoft.com/en-us/windows/win32/hidpi/high-dpi-desktop-application-development-on-windows>
//!
//! `gpui_platform_windows` enables the `windows-manifest` feature declaring
//! `PerMonitorV2` (with `true/pm` fallback) and handles `WM_DPICHANGED`,
//! `GetDpiForWindow`, and `GetDpiForMonitor`. Calling
//! `SetProcessDpiAwarenessContext` before any window is created acts as a
//! runtime guarantee when the manifest is absent (for example, if a downstream
//! build omits the dependency manifest resource). When the manifest has already
//! set process awareness, Windows returns `ERROR_ACCESS_DENIED`, which is
//! expected and harmless.

/// Result of attempting to apply a DPI awareness context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiAwarenessOutcome {
    /// Per-Monitor V2 was applied at runtime.
    PerMonitorV2,
    /// Per-Monitor V1 was applied as a fallback (pre-1703 Windows 10).
    PerMonitor,
    /// Process DPI awareness was already locked (typically by the app manifest).
    AlreadySet,
    /// Not applicable on this platform.
    Unsupported,
    /// The OS rejected the call with an unexpected error code.
    Failed(u32),
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attempt {
    Applied,
    AlreadySet,
    InvalidContext,
    Failed(u32),
}

#[cfg(any(windows, test))]
const WIN32_ERROR_ACCESS_DENIED: u32 = 5;
#[cfg(any(windows, test))]
const WIN32_ERROR_INVALID_PARAMETER: u32 = 87;

#[cfg(any(windows, test))]
fn classify_attempt(succeeded: bool, last_error: u32) -> Attempt {
    if succeeded {
        return Attempt::Applied;
    }
    match last_error {
        WIN32_ERROR_ACCESS_DENIED => Attempt::AlreadySet,
        WIN32_ERROR_INVALID_PARAMETER => Attempt::InvalidContext,
        code => Attempt::Failed(code),
    }
}

/// Enable Per-Monitor V2 DPI awareness for the current process before any
/// windows are created.
///
/// Safe to call multiple times and safe on non-Windows platforms (no-op).
pub fn enable_per_monitor_v2() -> DpiAwarenessOutcome {
    #[cfg(windows)]
    {
        enable_windows()
    }
    #[cfg(not(windows))]
    {
        DpiAwarenessOutcome::Unsupported
    }
}

#[cfg(windows)]
fn enable_windows() -> DpiAwarenessOutcome {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    let try_set = |ctx: DPI_AWARENESS_CONTEXT| -> Attempt {
        // SAFETY: `SetProcessDpiAwarenessContext` takes an opaque sentinel
        // handle value defined by Windows and performs no pointer dereference.
        let ok = unsafe { SetProcessDpiAwarenessContext(ctx) } != 0;
        if ok {
            return Attempt::Applied;
        }
        // SAFETY: `GetLastError` reads the calling thread's error slot.
        let err = unsafe { GetLastError() };
        classify_attempt(false, err)
    };

    match try_set(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
        Attempt::Applied => DpiAwarenessOutcome::PerMonitorV2,
        Attempt::AlreadySet => DpiAwarenessOutcome::AlreadySet,
        Attempt::InvalidContext => match try_set(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE) {
            Attempt::Applied => DpiAwarenessOutcome::PerMonitor,
            Attempt::AlreadySet => DpiAwarenessOutcome::AlreadySet,
            Attempt::InvalidContext => DpiAwarenessOutcome::Failed(WIN32_ERROR_INVALID_PARAMETER),
            Attempt::Failed(code) => DpiAwarenessOutcome::Failed(code),
        },
        Attempt::Failed(code) => DpiAwarenessOutcome::Failed(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_win32_outcomes() {
        assert_eq!(classify_attempt(true, 0), Attempt::Applied);
        assert_eq!(
            classify_attempt(false, WIN32_ERROR_ACCESS_DENIED),
            Attempt::AlreadySet
        );
        assert_eq!(
            classify_attempt(false, WIN32_ERROR_INVALID_PARAMETER),
            Attempt::InvalidContext
        );
        assert_eq!(classify_attempt(false, 42), Attempt::Failed(42));
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_returns_unsupported() {
        assert_eq!(enable_per_monitor_v2(), DpiAwarenessOutcome::Unsupported);
    }
}
