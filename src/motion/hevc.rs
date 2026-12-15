//! H.264 and HEVC analysis is independent of the recorded bytes. Frames stay within
//! libavcodec until the detector actually requests a downsampled picture.
use super::MAX_EDGE;
use openh264::formats::YUVSlices;
use std::{ffi::c_void, ptr::NonNull};

unsafe extern "C" {
    fn nvr_video_open(config: *const u8, size: usize, hevc: i32) -> *mut c_void;
    fn nvr_video_close(decoder: *mut c_void);
    fn nvr_video_push(
        decoder: *mut c_void,
        data: *const u8,
        size: usize,
        pts: i64,
        shown: *mut i64,
    ) -> i32;
    fn nvr_video_picture(
        decoder: *const c_void,
        dest: *mut u8,
        capacity: usize,
        edge: u32,
        width: *mut u32,
        height: *mut u32,
    ) -> i32;
}

pub(super) struct Decoder {
    handle: NonNull<c_void>,
    pixels: Vec<u8>,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: sole owner of a successful nvr_video_open, never cloned.
        unsafe { nvr_video_close(self.handle.as_ptr()) }
    }
}

impl Decoder {
    pub fn new(config: &[u8]) -> Option<Self> {
        let hevc = i32::from(crate::source::is_hevc(config));
        // SAFETY: open copies the configuration within this call.
        let ptr = unsafe { nvr_video_open(config.as_ptr(), config.len(), hevc) };
        Some(Self {
            handle: NonNull::new(ptr)?,
            pixels: Vec::new(),
        })
    }

    pub fn push(&mut self, data: &[u8], pts: i64) -> Result<Option<i64>, ()> {
        let mut shown = 0;
        // SAFETY: unique live context. The shim copies the access unit into
        // padded storage and writes at most one output timestamp.
        let result = unsafe {
            nvr_video_push(
                self.handle.as_ptr(),
                data.as_ptr(),
                data.len(),
                pts,
                &mut shown,
            )
        };
        match result {
            0 => Ok(None),
            1 => Ok(Some(shown)),
            _ => Err(()),
        }
    }

    pub fn picture(&mut self) -> Option<YUVSlices<'_>> {
        self.pixels.resize(MAX_EDGE * MAX_EDGE * 3 / 2, 0);
        let (mut width, mut height) = (0, 0);
        // SAFETY: the C side validates dimensions and capacity before writing.
        // No libav pointer escapes. The returned slices borrow our own buffer.
        let result = unsafe {
            nvr_video_picture(
                self.handle.as_ptr(),
                self.pixels.as_mut_ptr(),
                self.pixels.len(),
                MAX_EDGE as u32,
                &mut width,
                &mut height,
            )
        };
        let (w, h) = (width as usize, height as usize);
        if result != 0
            || !(2..=MAX_EDGE).contains(&w)
            || !(2..=MAX_EDGE).contains(&h)
            || w % 2 != 0
            || h % 2 != 0
        {
            return None;
        }
        let (y, rest) = self.pixels.split_at(w * h);
        let (u, v) = rest.split_at(w * h / 4);
        Some(YUVSlices::new(
            (y, u, &v[..u.len()]),
            (w, h),
            (w, w / 2, w / 2),
        ))
    }
}
