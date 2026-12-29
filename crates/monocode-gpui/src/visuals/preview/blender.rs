//! Explicit, off-thread playback only. Static previews never launch Blender.
use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

mod detail;
pub(super) use detail::Detail;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", test))]
mod raster;

/// Straight RGBA, with one positive display duration per sampled frame.
#[derive(Debug)]
pub(super) struct Clip {
    pub(super) frames: Vec<image::RgbaImage>,
    pub(super) times: Vec<Duration>,
    pub(super) detail: Option<Detail>,
}

/// Pass a canonical, scope-resolved file on a background worker only. The
/// callback reports sampled frames monotonically and should return promptly.
pub(super) fn render(
    path: &Path,
    cancel: &AtomicBool,
    progress: impl Fn(usize, usize),
) -> Result<Clip, &'static str> {
    #[cfg(target_os = "macos")]
    {
        let job = Job {
            cancel,
            start: std::time::Instant::now(),
        };
        job.check()?;
        macos::sample(path, &job, progress)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, cancel, progress);
        Err("Blender animasyonu yalnızca macOS’ta kullanılabilir.")
    }
}

#[cfg(any(target_os = "macos", test))]
struct Job<'a> {
    cancel: &'a AtomicBool,
    start: std::time::Instant,
}

#[cfg(any(target_os = "macos", test))]
impl Job<'_> {
    fn check(&self) -> Result<(), &'static str> {
        if self.cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err("Blender önizlemesi iptal edildi.");
        }
        if self.start.elapsed() >= Duration::from_secs(45) {
            return Err("Blender önizlemesi 45 saniyede tamamlanamadı.");
        }
        Ok(())
    }
}
