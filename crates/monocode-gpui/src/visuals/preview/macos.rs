//! The Swift bridge is synchronous only on the background executor. It
//! transfers +1 immutable PNG data, or fills caller-owned waveform bins.
use super::*;
use objc2::rc::Retained;
use objc2_foundation::NSData;
use std::{
    ffi::{CString, c_char},
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[link(name = "QuickLookThumbnailing", kind = "framework")]
unsafe extern "C" {
    fn mc_chat_thumbnail(path: *const c_char, page: i32, pages: *mut i32) -> *mut NSData;
    fn mc_chat_waveform(path: *const c_char, peaks: *mut f32, count: i32) -> f64;
}

pub(super) fn thumbnail(path: &Path, page: usize) -> Option<(Arc<RenderImage>, usize)> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut pages = 1;
    // SAFETY: path and output storage live through the call. The bridge
    // returns nil or a retained NSData and never borrows from it again.
    let data = unsafe {
        Retained::from_raw(mc_chat_thumbnail(
            path.as_ptr(),
            page.try_into().ok()?,
            &mut pages,
        ))
    }?;
    Some((load::decode(&data.to_vec())?, pages.max(1) as usize))
}

pub(super) fn audio(path: &Path) -> Option<(Vec<f32>, f64)> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut points = vec![0f32; 160];
    // SAFETY: the bridge writes at most count floats synchronously.
    let duration =
        unsafe { mc_chat_waveform(path.as_ptr(), points.as_mut_ptr(), points.len() as i32) };
    (duration.is_finite() && duration > 0.).then_some((points, duration))
}
