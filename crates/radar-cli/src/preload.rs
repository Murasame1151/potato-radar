//! Process-local background warm-up for the J04 + D19 joint model library.
use std::sync::OnceLock;
use std::time::Instant;
use tokio::task::JoinHandle;

#[derive(Clone, Copy, Debug)]
pub(crate) struct PreloadState {
    pub(crate) ready: bool,
    pub(crate) lib_id: &'static str,
    pub(crate) elapsed_ms: f64,
    pub(crate) disabled: bool,
}

static STATE: OnceLock<PreloadState> = OnceLock::new();
#[cfg(test)]
static LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn enabled() -> bool {
    std::env::var_os("RADAR_JOINT").as_deref() != Some(std::ffi::OsStr::new("0"))
}

pub(crate) fn start() -> JoinHandle<bool> {
    tokio::task::spawn_blocking(|| {
        let state = *STATE.get_or_init(|| {
            #[cfg(test)]
            LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if !enabled() {
                return PreloadState {
                    ready: false,
                    lib_id: radar_joint::LIB_ID,
                    elapsed_ms: 0.0,
                    disabled: true,
                };
            }
            let t0 = Instant::now();
            let ready = radar_joint::warm_up();
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            PreloadState {
                ready,
                lib_id: radar_joint::LIB_ID,
                elapsed_ms,
                disabled: false,
            }
        });
        state.ready
    })
}

pub(crate) fn ready() -> bool {
    STATE.get().is_some_and(|s| s.ready && !s.disabled)
}

pub(crate) fn stats() -> Option<PreloadState> {
    STATE.get().copied()
}

pub(crate) fn edition(st: Option<PreloadState>) -> &'static str {
    match st {
        Some(s) if s.disabled => "disabled",
        Some(s) if s.ready && radar_joint::LINKED_EXTERNAL => "portable",
        Some(s) if s.ready => "external",
        _ if !radar_joint::LINKED_EXTERNAL => "opensource-legacy",
        _ => "fallback",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn preload_is_single_flight_and_non_blocking() {
        let jobs: Vec<_> = (0..8).map(|_| start()).collect();
        tokio::task::yield_now().await;
        for job in jobs {
            let ok = job.await.unwrap();
            let expect_ready = enabled() && radar_joint::LINKED_EXTERNAL && radar_joint::LIB_ID == "f4d0db7783d763bc";
            assert_eq!(ok, expect_ready);
            if !radar_joint::LINKED_EXTERNAL {
                assert!(!ok);
            }
        }
        assert_eq!(LOADS.load(std::sync::atomic::Ordering::Relaxed), 1);
        let st = stats().unwrap();
        assert_eq!(st.lib_id, radar_joint::LIB_ID);
    }
}
