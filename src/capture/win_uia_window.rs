#![forbid(unsafe_code)]

//! Safe Windows UI Automation helpers for window metadata and window-state operations.
//!
//! All `UIAutomation` COM calls execute on a bounded short-lived worker thread so COM apartment
//! initialization never collides (`RPC_E_CHANGED_MODE`) with WinRT/WGC on the caller thread, and
//! unresponsive target windows can never stall capture indefinitely.

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

/// Default outer timeout for batched Win32 class-name lookups via UIA.
pub(crate) const DEFAULT_CLASS_NAME_QUERY_TIMEOUT: Duration = Duration::from_millis(200);
/// Upper bound in milliseconds spent restoring a minimized window and waiting for it to un-minimize.
pub(crate) const DEFAULT_RESTORE_MAX_WAIT_MS: u64 = 1000;
/// Polling interval while waiting for a restored window to report non-minimized geometry.
pub(crate) const RESTORE_POLL_INTERVAL: Duration = Duration::from_millis(30);

/// Structured reason explaining why explicit `--restore` failed to un-minimize a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RestoreWindowError {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    InvalidHandle,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    WorkerSaturated,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    TimedOut,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    UnsupportedPattern(String),
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Failed(String),
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    UnsupportedPlatform,
}

impl fmt::Display for RestoreWindowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RestoreWindowError::InvalidHandle => {
                f.write_str("window handle is invalid (0) and cannot be restored")
            }
            RestoreWindowError::WorkerSaturated => {
                f.write_str("Windows UIA COM helper worker limit reached")
            }
            RestoreWindowError::TimedOut => {
                f.write_str("timed out while issuing Windows UIA restore request")
            }
            RestoreWindowError::UnsupportedPattern(msg) => {
                write!(f, "target window does not support UIWindowPattern: {msg}")
            }
            RestoreWindowError::Failed(msg) => write!(f, "{msg}"),
            RestoreWindowError::UnsupportedPlatform => {
                f.write_str("--restore is currently supported on Windows only")
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use log::debug;
    use uiautomation::core::{UIAutomation, UICacheRequest};
    use uiautomation::patterns::UIWindowPattern;
    use uiautomation::types::{ElementMode, Handle, TreeScope, UIProperty, WindowVisualState};

    use super::RestoreWindowError;

    /// Maximum concurrent in-flight class-name COM helper worker threads.
    const MAX_INFLIGHT_WINDOW_COM_WORKERS: usize = 2;
    /// Dedicated cap for explicit `--restore` COM worker threads so hung metadata lookups
    /// cannot starve restore requests.
    const MAX_INFLIGHT_RESTORE_COM_WORKERS: usize = 2;

    static INFLIGHT_WINDOW_COM_WORKERS: AtomicUsize = AtomicUsize::new(0);
    static INFLIGHT_RESTORE_COM_WORKERS: AtomicUsize = AtomicUsize::new(0);

    pub(super) struct InflightWorkerGuard {
        counter: &'static AtomicUsize,
    }

    impl InflightWorkerGuard {
        pub(super) fn try_acquire(counter: &'static AtomicUsize, max: usize) -> Option<Self> {
            let mut current = counter.load(Ordering::Acquire);
            loop {
                if current >= max {
                    return None;
                }
                match counter.compare_exchange_weak(
                    current,
                    current + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return Some(Self { counter }),
                    Err(observed) => current = observed,
                }
            }
        }
    }

    impl Drop for InflightWorkerGuard {
        fn drop(&mut self) {
            self.counter.fetch_sub(1, Ordering::Release);
        }
    }

    pub(super) fn dedupe_valid_hwnds(hwnds: &[u32]) -> Vec<u32> {
        let mut seen = HashSet::with_capacity(hwnds.len());
        let mut out = Vec::with_capacity(hwnds.len());
        for &hwnd in hwnds {
            if hwnd != 0 && seen.insert(hwnd) {
                out.push(hwnd);
            }
        }
        out
    }

    fn build_classname_cache_request(
        automation: &UIAutomation,
    ) -> uiautomation::Result<UICacheRequest> {
        let req = automation.create_cache_request()?;
        req.add_property(UIProperty::ClassName)?;
        req.set_tree_scope(TreeScope::Element)?;
        req.set_element_mode(ElementMode::Full)?;
        Ok(req)
    }

    fn query_batch_on_com_thread(
        hwnds: &[u32],
        budget: Duration,
        shared_results: &Arc<Mutex<HashMap<u32, String>>>,
    ) {
        let start = Instant::now();

        let automation = match UIAutomation::new().or_else(|_| UIAutomation::new_direct()) {
            Ok(a) => a,
            Err(e) => {
                debug!("UIAutomation init failed during class-name batch query: {e}");
                return;
            }
        };

        let cache_request = build_classname_cache_request(&automation).ok();

        for &hwnd in hwnds {
            if start.elapsed() >= budget {
                let collected = shared_results
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .len();
                debug!(
                    "Window class-name batch query reached inner budget ({:?}) after {}/{} windows",
                    budget,
                    collected,
                    hwnds.len()
                );
                break;
            }

            let handle = Handle::from(hwnd as isize);
            let raw_class = if let Some(ref req) = cache_request {
                automation
                    .element_from_handle_build_cache(handle, req)
                    .and_then(|el| el.get_cached_classname())
                    .or_else(|_| {
                        automation
                            .element_from_handle(handle)
                            .and_then(|el| el.get_classname())
                    })
            } else {
                automation
                    .element_from_handle(handle)
                    .and_then(|el| el.get_classname())
            };

            if let Ok(name) = raw_class {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    let mut guard = shared_results.lock().unwrap_or_else(|p| p.into_inner());
                    guard.insert(hwnd, trimmed.to_string());
                }
            }
        }
    }

    pub(super) fn batch_query_window_class_names(
        hwnds: &[u32],
        timeout: Duration,
    ) -> HashMap<u32, String> {
        let unique = dedupe_valid_hwnds(hwnds);
        if unique.is_empty() || timeout.is_zero() {
            return HashMap::new();
        }

        let Some(guard) = InflightWorkerGuard::try_acquire(
            &INFLIGHT_WINDOW_COM_WORKERS,
            MAX_INFLIGHT_WINDOW_COM_WORKERS,
        ) else {
            debug!(
                "Skipping Windows class-name batch query: {} COM workers already in-flight",
                MAX_INFLIGHT_WINDOW_COM_WORKERS
            );
            return HashMap::new();
        };

        let inner_budget = timeout
            .saturating_sub(Duration::from_millis(20))
            .max(timeout / 2);
        let shared_results = Arc::new(Mutex::new(HashMap::with_capacity(unique.len())));
        let worker_results = Arc::clone(&shared_results);
        let (tx, rx) = mpsc::sync_channel(1);

        let spawn_res = thread::Builder::new()
            .name("rgc-win-classname".to_string())
            .spawn(move || {
                let _guard = guard;
                query_batch_on_com_thread(&unique, inner_budget, &worker_results);
                let _ = tx.send(());
            });

        if let Err(e) = spawn_res {
            debug!("Failed to spawn Windows class-name worker thread: {e}");
            return HashMap::new();
        }

        match rx.recv_timeout(timeout) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                debug!("Windows class-name batch query timed out after {timeout:?}; returning partial results");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }

        let guard = shared_results.lock().unwrap_or_else(|p| p.into_inner());
        guard.clone()
    }

    pub(super) fn restore_minimized_window(
        hwnd: u32,
        timeout: Duration,
    ) -> Result<(), RestoreWindowError> {
        if hwnd == 0 {
            return Err(RestoreWindowError::InvalidHandle);
        }
        if timeout.is_zero() {
            return Err(RestoreWindowError::TimedOut);
        }

        let Some(guard) = InflightWorkerGuard::try_acquire(
            &INFLIGHT_RESTORE_COM_WORKERS,
            MAX_INFLIGHT_RESTORE_COM_WORKERS,
        ) else {
            return Err(RestoreWindowError::WorkerSaturated);
        };

        let (tx, rx) = mpsc::sync_channel(1);
        let spawn_res = thread::Builder::new()
            .name("rgc-win-restore".to_string())
            .spawn(move || {
                let _guard = guard;
                let res = (|| -> Result<(), RestoreWindowError> {
                    let automation = UIAutomation::new()
                        .or_else(|_| UIAutomation::new_direct())
                        .map_err(|e| {
                            RestoreWindowError::Failed(format!("UIAutomation init failed: {e}"))
                        })?;
                    let element = automation
                        .element_from_handle(Handle::from(hwnd as isize))
                        .map_err(|e| {
                            RestoreWindowError::Failed(format!("element_from_handle failed: {e}"))
                        })?;
                    let pattern = element
                        .get_pattern::<UIWindowPattern>()
                        .map_err(|e| RestoreWindowError::UnsupportedPattern(e.to_string()))?;
                    pattern
                        .set_window_visual_state(WindowVisualState::Normal)
                        .map_err(|e| {
                            RestoreWindowError::Failed(format!(
                                "set_window_visual_state(Normal) failed: {e}"
                            ))
                        })?;
                    Ok(())
                })();
                let _ = tx.send(res);
            });

        if let Err(e) = spawn_res {
            return Err(RestoreWindowError::Failed(format!(
                "failed to spawn Windows restore worker thread: {e}"
            )));
        }

        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(RestoreWindowError::TimedOut),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(RestoreWindowError::Failed(
                "Windows restore worker thread terminated unexpectedly".to_string(),
            )),
        }
    }
}

/// Query Win32 window class names for a batch of HWNDs in a single isolated COM worker thread.
///
/// On non-Windows platforms, returns an empty map without performing any OS calls.
pub(crate) fn batch_query_window_class_names(
    hwnds: &[u32],
    timeout: Duration,
) -> HashMap<u32, String> {
    #[cfg(target_os = "windows")]
    {
        imp::batch_query_window_class_names(hwnds, timeout)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnds, timeout);
        HashMap::new()
    }
}

/// Restore a minimized top-level window to `Normal` visual state via safe Windows UIA `UIWindowPattern`.
///
/// On non-Windows platforms, returns [`RestoreWindowError::UnsupportedPlatform`].
pub(crate) fn restore_minimized_window(
    hwnd: u32,
    timeout: Duration,
) -> Result<(), RestoreWindowError> {
    #[cfg(target_os = "windows")]
    {
        imp::restore_minimized_window(hwnd, timeout)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, timeout);
        Err(RestoreWindowError::UnsupportedPlatform)
    }
}

/// Poll `check_ready` until it returns `true` or `budget` elapses.
pub(crate) fn wait_until_window_restored<F>(
    budget: Duration,
    poll_interval: Duration,
    mut check_ready: F,
) -> bool
where
    F: FnMut() -> bool,
{
    if check_ready() {
        return true;
    }
    if budget.is_zero() {
        return false;
    }

    let start = Instant::now();
    let step = poll_interval.max(Duration::from_millis(1));
    loop {
        let elapsed = start.elapsed();
        if elapsed >= budget {
            return false;
        }
        let sleep_for = step.min(budget.saturating_sub(elapsed));
        if !sleep_for.is_zero() {
            std::thread::sleep(sleep_for);
        }
        if check_ready() {
            return true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_batch_query_window_class_names_empty_fast_path() {
        let map = batch_query_window_class_names(&[], DEFAULT_CLASS_NAME_QUERY_TIMEOUT);
        assert!(map.is_empty());

        let zero_only = batch_query_window_class_names(&[0, 0], DEFAULT_CLASS_NAME_QUERY_TIMEOUT);
        assert!(zero_only.is_empty());
    }

    #[test]
    fn test_wait_until_window_restored_immediate_delayed_and_timeout() {
        let mut calls = 0usize;
        assert!(wait_until_window_restored(
            Duration::from_millis(100),
            Duration::from_millis(5),
            || {
                calls += 1;
                true
            }
        ));
        assert_eq!(calls, 1);

        let mut polls = 0usize;
        assert!(wait_until_window_restored(
            Duration::from_millis(200),
            Duration::from_millis(5),
            || {
                polls += 1;
                polls >= 3
            }
        ));
        assert_eq!(polls, 3);

        assert!(!wait_until_window_restored(
            Duration::from_millis(15),
            Duration::from_millis(5),
            || false
        ));
    }

    #[test]
    fn test_restore_minimized_window_invalid_handle_or_platform() {
        let err = restore_minimized_window(0, Duration::from_millis(50)).unwrap_err();
        #[cfg(target_os = "windows")]
        assert_eq!(err, RestoreWindowError::InvalidHandle);
        #[cfg(not(target_os = "windows"))]
        assert_eq!(err, RestoreWindowError::UnsupportedPlatform);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_dedupe_valid_hwnds_and_worker_guard() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        assert_eq!(
            imp::dedupe_valid_hwnds(&[0, 10, 20, 10, 0, 30]),
            vec![10, 20, 30]
        );

        static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);
        let g1 = imp::InflightWorkerGuard::try_acquire(&TEST_COUNTER, 2).expect("slot 1");
        let g2 = imp::InflightWorkerGuard::try_acquire(&TEST_COUNTER, 2).expect("slot 2");
        assert!(imp::InflightWorkerGuard::try_acquire(&TEST_COUNTER, 2).is_none());
        assert_eq!(TEST_COUNTER.load(Ordering::Acquire), 2);
        drop(g1);
        assert_eq!(TEST_COUNTER.load(Ordering::Acquire), 1);
        drop(g2);
        assert_eq!(TEST_COUNTER.load(Ordering::Acquire), 0);
    }
}
