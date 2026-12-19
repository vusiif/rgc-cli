#![forbid(unsafe_code)]

//! Safe Windows UI Automation helpers for window metadata and window-state operations.
//!
//! All `UIAutomation` COM calls execute on a bounded short-lived worker thread so COM apartment
//! initialization never collides (`RPC_E_CHANGED_MODE`) with WinRT/WGC on the caller thread, and
//! unresponsive target windows can never stall capture indefinitely.

use std::collections::HashMap;
use std::time::Duration;

/// Default outer timeout for batched Win32 class-name lookups via UIA.
pub(crate) const DEFAULT_CLASS_NAME_QUERY_TIMEOUT: Duration = Duration::from_millis(200);

#[cfg(target_os = "windows")]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use log::debug;
    use uiautomation::core::{UIAutomation, UICacheRequest};
    use uiautomation::types::{ElementMode, Handle, TreeScope, UIProperty};

    /// Maximum concurrent in-flight window COM helper worker threads (including detached timed-out threads).
    const MAX_INFLIGHT_WINDOW_COM_WORKERS: usize = 2;

    static INFLIGHT_WINDOW_COM_WORKERS: AtomicUsize = AtomicUsize::new(0);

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

    fn query_batch_on_com_thread(hwnds: &[u32], budget: Duration) -> HashMap<u32, String> {
        let mut results = HashMap::with_capacity(hwnds.len());
        let start = Instant::now();

        let automation = match UIAutomation::new() {
            Ok(a) => a,
            Err(e) => {
                debug!("UIAutomation::new() failed during class-name batch query: {e}");
                return results;
            }
        };

        let cache_request = build_classname_cache_request(&automation).ok();

        for &hwnd in hwnds {
            if start.elapsed() >= budget {
                debug!(
                    "Window class-name batch query reached inner budget ({:?}) after {}/{} windows",
                    budget,
                    results.len(),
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
                    results.insert(hwnd, trimmed.to_string());
                }
            }
        }

        results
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
        let (tx, rx) = mpsc::sync_channel(1);

        let spawn_res = thread::Builder::new()
            .name("rgc-win-classname".to_string())
            .spawn(move || {
                let _guard = guard;
                let map = query_batch_on_com_thread(&unique, inner_budget);
                let _ = tx.send(map);
            });

        if let Err(e) = spawn_res {
            debug!("Failed to spawn Windows class-name worker thread: {e}");
            return HashMap::new();
        }

        match rx.recv_timeout(timeout) {
            Ok(map) => map,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                debug!("Windows class-name batch query timed out after {timeout:?}");
                HashMap::new()
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => HashMap::new(),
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
