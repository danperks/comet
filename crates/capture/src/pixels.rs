//! A decoded (or captured) frame as a retained pixel buffer — the zero-copy
//! handle the viewer paints with `gpui::surface`, never a BGRA byte vec.

#[cfg(target_os = "macos")]
mod platform {
    use apple_cf::cv::CVPixelBuffer;

    /// One frame as a retained, IOSurface-backed `CVPixelBuffer`
    /// (NV12 full-range, the only format the gpui Metal surface path draws).
    ///
    /// Clone retains the underlying buffer; the type is `Send + Sync` because
    /// `CVPixelBufferRef` is a thread-safe CF object, so frames can decode on
    /// a background task and paint on the main thread with no copy between.
    #[derive(Clone, Debug)]
    pub struct PixelFrame {
        buffer: CVPixelBuffer,
    }

    impl PixelFrame {
        #[must_use]
        pub fn new(buffer: CVPixelBuffer) -> Self {
            Self { buffer }
        }

        #[must_use]
        pub fn width(&self) -> u32 {
            u32::try_from(self.buffer.width()).unwrap_or(0)
        }

        #[must_use]
        pub fn height(&self) -> u32 {
            u32::try_from(self.buffer.height()).unwrap_or(0)
        }

        #[must_use]
        pub fn buffer(&self) -> &CVPixelBuffer {
            &self.buffer
        }

        /// The raw `CVPixelBufferRef`, borrowed (not retained): valid while
        /// `self` lives. This is the bridge to other CoreVideo wrappers — the
        /// gpui renderer speaks the `core-video` crate's type, which wraps the
        /// same CF object under `wrap_under_get_rule`.
        #[must_use]
        pub fn as_cf_ref(&self) -> *mut std::ffi::c_void {
            self.buffer.as_ptr()
        }

        /// A tiny allocated frame for tests and previews of the type itself.
        ///
        /// # Panics
        ///
        /// Panics when CoreVideo cannot allocate a buffer (out of memory).
        #[must_use]
        pub fn blank(width: u32, height: u32) -> Self {
            const NV12_FULL: u32 = u32::from_be_bytes(*b"420f");
            let buffer = CVPixelBuffer::create(width as usize, height as usize, NV12_FULL)
                .expect("CoreVideo could not allocate a blank pixel buffer");
            Self { buffer }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    /// Stub on platforms without a CoreVideo pipeline. Never carries pixels —
    /// the decoder returns [`crate::CaptureError::Unsupported`] before one is
    /// ever produced; `blank` exists so shared tests compile everywhere.
    #[derive(Clone, Debug)]
    pub struct PixelFrame {
        width: u32,
        height: u32,
    }

    impl PixelFrame {
        #[must_use]
        pub fn width(&self) -> u32 {
            self.width
        }

        #[must_use]
        pub fn height(&self) -> u32 {
            self.height
        }

        #[must_use]
        pub fn blank(width: u32, height: u32) -> Self {
            Self { width, height }
        }
    }
}

pub use platform::PixelFrame;
