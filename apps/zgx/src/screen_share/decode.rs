//! A shared screen's video, decoded: the engine hands its viewer H.264 or
//! HEVC access units (Annex B, the parameter sets beside them), and each
//! becomes the decoder's own pixel buffer, which the interface draws as it
//! is (`ScriptHost::surface`), with no bytes copied.
//!
//! The old desktop decoded through crates/capture, whose VideoToolbox
//! bindings bring Swift bridges with them; this app links none, so the
//! handful of CoreMedia and VideoToolbox calls a decoder needs are declared
//! here. macOS only, as the old viewer was: elsewhere [`Decoder::decode`]
//! makes no picture and the surface says so.

/// The codec of a view's frames, by the engine's name for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    pub fn named(name: &str) -> Self {
        if name == "hevc" { Self::Hevc } else { Self::H264 }
    }

    /// The NAL unit type of one unit, by its first byte.
    fn unit_type(self, first: u8) -> u8 {
        match self {
            Self::H264 => first & 0x1F,
            Self::Hevc => (first >> 1) & 0x3F,
        }
    }

    /// Units that are not the picture: parameter sets (they go in the
    /// format, never the sample) and access unit delimiters.
    fn beside_the_picture(self, unit_type: u8) -> bool {
        match self {
            Self::H264 => matches!(unit_type, 7..=9),
            Self::Hevc => matches!(unit_type, 32..=35),
        }
    }

    /// The fewest parameter sets a stream decodes with.
    fn sets_needed(self) -> usize {
        match self {
            Self::H264 => 2, // SPS, PPS
            Self::Hevc => 3, // VPS, SPS, PPS
        }
    }
}

/// The NAL units of an Annex B stream: what lies between its start codes
/// (`00 00 01`, with any zeros before it).
pub fn units(annex_b: &[u8]) -> Vec<&[u8]> {
    let mut found = Vec::new();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i + 3 <= annex_b.len() {
        if annex_b[i] == 0 && annex_b[i + 1] == 0 && annex_b[i + 2] == 1 {
            if let Some(from) = start {
                // (The zeros before a start code belong to it.)
                let mut end = i;
                while end > from && annex_b[end - 1] == 0 {
                    end -= 1;
                }
                if end > from {
                    found.push(&annex_b[from..end]);
                }
            }
            start = Some(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    if let Some(from) = start
        && from < annex_b.len()
    {
        found.push(&annex_b[from..]);
    }
    found
}

/// An access unit as the decoder takes it: each picture unit behind its
/// length (4 bytes, big-endian). `None` when there is no picture in it.
pub fn length_prefixed(codec: Codec, annex_b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(annex_b.len() + 8);
    for unit in units(annex_b) {
        if codec.beside_the_picture(codec.unit_type(unit[0])) {
            continue;
        }
        out.extend_from_slice(&u32::try_from(unit.len()).ok()?.to_be_bytes());
        out.extend_from_slice(unit);
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(target_os = "macos")]
pub use mac::{Decoder, Picture};

#[cfg(not(target_os = "macos"))]
pub use elsewhere::{Decoder, Picture};

#[cfg(not(target_os = "macos"))]
mod elsewhere {
    use super::Codec;

    /// A decoded picture. Never made off macOS.
    #[derive(Debug)]
    pub struct Picture(());

    impl Picture {
        pub fn size(&self) -> (u32, u32) {
            (0, 0)
        }
    }

    #[derive(Default)]
    pub struct Decoder;

    impl Decoder {
        pub fn configure(&mut self, _codec: Codec, _sets: &[Vec<u8>]) -> Result<(), String> {
            Err("a shared screen is shown on macOS only".into())
        }

        pub fn decode(&mut self, _annex_b: &[u8]) -> Option<Picture> {
            None
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::ptr::{self, NonNull};

    use core_foundation::base::{CFRelease, CFRetain, CFTypeRef, TCFType};
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use objc2_core_foundation::CFRetained;
    use zgx::native_surface::{CVPixelBuffer, NativeSurface};

    use super::{Codec, length_prefixed};

    type OSStatus = i32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CMTime {
        value: i64,
        timescale: i32,
        flags: u32,
        epoch: i64,
    }

    type OutputCallback = extern "C" fn(
        output_refcon: *mut c_void,
        frame_refcon: *mut c_void,
        status: OSStatus,
        info_flags: u32,
        image_buffer: *mut c_void,
        presentation_time: CMTime,
        presentation_duration: CMTime,
    );

    #[repr(C)]
    struct OutputCallbackRecord {
        callback: OutputCallback,
        refcon: *mut c_void,
    }

    /// `kCMBlockBufferAssureMemoryNowFlag`: the block's memory exists when
    /// the call returns, to copy the sample into.
    const ASSURE_MEMORY_NOW: u32 = 1;
    /// NV12, full range (`420f`): what the interface's surfaces draw.
    const NV12_FULL: i32 = i32::from_be_bytes(*b"420f");

    #[link(name = "CoreMedia", kind = "framework")]
    unsafe extern "C" {
        fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
            allocator: *const c_void,
            count: usize,
            pointers: *const *const u8,
            sizes: *const usize,
            nal_unit_header_length: i32,
            out: *mut *mut c_void,
        ) -> OSStatus;
        fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
            allocator: *const c_void,
            count: usize,
            pointers: *const *const u8,
            sizes: *const usize,
            nal_unit_header_length: i32,
            extensions: *const c_void,
            out: *mut *mut c_void,
        ) -> OSStatus;
        fn CMBlockBufferCreateWithMemoryBlock(
            structure_allocator: *const c_void,
            memory_block: *mut c_void,
            block_length: usize,
            block_allocator: *const c_void,
            custom_block_source: *const c_void,
            offset_to_data: usize,
            data_length: usize,
            flags: u32,
            out: *mut *mut c_void,
        ) -> OSStatus;
        fn CMBlockBufferReplaceDataBytes(source: *const c_void, destination: *mut c_void, offset: usize, length: usize) -> OSStatus;
        fn CMSampleBufferCreateReady(
            allocator: *const c_void,
            data_buffer: *mut c_void,
            format: *mut c_void,
            samples: isize,
            timing_entries: isize,
            timing: *const c_void,
            size_entries: isize,
            sizes: *const usize,
            out: *mut *mut c_void,
        ) -> OSStatus;
    }

    #[link(name = "VideoToolbox", kind = "framework")]
    unsafe extern "C" {
        fn VTDecompressionSessionCreate(
            allocator: *const c_void,
            format: *mut c_void,
            decoder_specification: CFDictionaryRef,
            destination_attributes: CFDictionaryRef,
            output_callback: *const OutputCallbackRecord,
            out: *mut *mut c_void,
        ) -> OSStatus;
        fn VTDecompressionSessionDecodeFrame(
            session: *mut c_void,
            sample: *mut c_void,
            decode_flags: u32,
            frame_refcon: *mut c_void,
            info_flags_out: *mut u32,
        ) -> OSStatus;
        fn VTDecompressionSessionWaitForAsynchronousFrames(session: *mut c_void) -> OSStatus;
        fn VTDecompressionSessionInvalidate(session: *mut c_void);
    }

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        fn CVPixelBufferGetWidth(buffer: *mut c_void) -> usize;
        fn CVPixelBufferGetHeight(buffer: *mut c_void) -> usize;
    }

    /// A CoreFoundation object this owns one reference to.
    struct Owned(*mut c_void);

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: a non-null object this holds a reference to, let go once.
            unsafe { CFRelease(self.0 as CFTypeRef) }
        }
    }

    /// A decoded picture: the decoder's own pixel buffer, retained.
    #[derive(Debug)]
    pub struct Picture(CFRetained<CVPixelBuffer>);

    // SAFETY: the buffer is written by the decoder before the output
    // callback hands it over and never after; CoreFoundation's retain and
    // release are thread-safe. It crosses from the decoding thread to the
    // interface's once, and is only read from there on.
    unsafe impl Send for Picture {}

    impl Picture {
        /// Its size in pixels.
        pub fn size(&self) -> (u32, u32) {
            let buffer = CFRetained::as_ptr(&self.0).as_ptr().cast::<c_void>();
            // SAFETY: a live pixel buffer, only read.
            unsafe { (CVPixelBufferGetWidth(buffer) as u32, CVPixelBufferGetHeight(buffer) as u32) }
        }

        /// The picture as the interface draws it (`ScriptHost::surface`).
        pub fn surface(self) -> Option<std::rc::Rc<NativeSurface>> {
            // SAFETY: the decoder finished writing the buffer before its
            // callback returned it and nothing writes to it again; it is
            // IOSurface-backed NV12, full range, as `Decoder` asks for.
            unsafe { NativeSurface::from_pixel_buffer(self.0) }.ok().map(std::rc::Rc::new)
        }
    }

    /// One stream's decoder: configured with the stream's parameter sets,
    /// then fed its access units in order.
    #[derive(Default)]
    pub struct Decoder {
        codec: Option<Codec>,
        sets: Vec<Vec<u8>>,
        format: Option<Owned>,
        session: Option<Owned>,
    }

    // SAFETY: a decompression session and its format description may be used
    // from any one thread at a time, which `&mut self` gives.
    unsafe impl Send for Decoder {}

    impl Drop for Decoder {
        fn drop(&mut self) {
            if let Some(session) = &self.session {
                // SAFETY: a live session; nothing decodes on it after this.
                unsafe { VTDecompressionSessionInvalidate(session.0) };
            }
        }
    }

    /// The decoder's callback: the picture retained into the slot its
    /// `DecodeFrame` call waits with.
    extern "C" fn decoded(_: *mut c_void, slot: *mut c_void, status: OSStatus, _: u32, image: *mut c_void, _: CMTime, _: CMTime) {
        if status != 0 || image.is_null() || slot.is_null() {
            return;
        }
        // SAFETY: `slot` is the `*mut *mut c_void` `decode` passed for this
        // very frame and waits on; `image` is a live buffer, retained here
        // for the caller to own.
        unsafe {
            CFRetain(image as CFTypeRef);
            let slot = slot.cast::<*mut c_void>();
            if !(*slot).is_null() {
                CFRelease(*slot as CFTypeRef);
            }
            *slot = image;
        }
    }

    impl Decoder {
        /// The stream's codec and parameter sets. The same again is nothing;
        /// new ones start a new session, which needs a keyframe first.
        pub fn configure(&mut self, codec: Codec, sets: &[Vec<u8>]) -> Result<(), String> {
            if sets.len() < codec.sets_needed() || sets.iter().any(Vec::is_empty) {
                return Err("the stream did not include its parameter sets".into());
            }
            if self.session.is_some() && self.codec == Some(codec) && self.sets == sets {
                return Ok(());
            }
            let pointers: Vec<*const u8> = sets.iter().map(|set| set.as_ptr()).collect();
            let sizes: Vec<usize> = sets.iter().map(Vec::len).collect();
            let mut format: *mut c_void = ptr::null_mut();
            // SAFETY: `pointers` and `sizes` name `sets.len()` live byte
            // runs; `format` is written on success, owned from then.
            let status = unsafe {
                match codec {
                    Codec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(ptr::null(), sets.len(), pointers.as_ptr(), sizes.as_ptr(), 4, &mut format),
                    Codec::Hevc => {
                        CMVideoFormatDescriptionCreateFromHEVCParameterSets(ptr::null(), sets.len(), pointers.as_ptr(), sizes.as_ptr(), 4, ptr::null(), &mut format)
                    }
                }
            };
            if status != 0 || format.is_null() {
                return Err(format!("the stream's format was refused ({status})"));
            }
            let format = Owned(format);
            // Pictures the interface can draw from where they are: NV12 in
            // IOSurface-backed buffers.
            let attributes = CFDictionary::from_CFType_pairs(&[
                (CFString::new("PixelFormatType").as_CFType(), CFNumber::from(NV12_FULL).as_CFType()),
                (CFString::new("IOSurfaceProperties").as_CFType(), CFDictionary::<CFString, CFString>::from_CFType_pairs(&[]).as_CFType()),
            ]);
            let record = OutputCallbackRecord { callback: decoded, refcon: ptr::null_mut() };
            let mut session: *mut c_void = ptr::null_mut();
            // SAFETY: a live format and dictionary; the record is copied by
            // the call; `session` is written on success, owned from then.
            let status = unsafe { VTDecompressionSessionCreate(ptr::null(), format.0, ptr::null(), attributes.as_concrete_TypeRef(), &record, &mut session) };
            if status != 0 || session.is_null() {
                return Err(format!("no decoder for the stream ({status})"));
            }
            // (The session before, if any, is invalidated before it goes.)
            if let Some(old) = self.session.replace(Owned(session)) {
                // SAFETY: a live session, no longer decoded on.
                unsafe { VTDecompressionSessionInvalidate(old.0) };
            }
            self.format = Some(format);
            self.codec = Some(codec);
            self.sets = sets.to_vec();
            Ok(())
        }

        /// One access unit's picture; `None` when it made none (not
        /// configured, a frame the decoder can't place, an empty unit).
        pub fn decode(&mut self, annex_b: &[u8]) -> Option<Picture> {
            let (session, format, codec) = (self.session.as_ref()?, self.format.as_ref()?, self.codec?);
            let sample = length_prefixed(codec, annex_b)?;
            let mut block: *mut c_void = ptr::null_mut();
            // SAFETY: asks CoreMedia for a block of `sample.len()` bytes of
            // its own, there on return; `block` is owned on success.
            let status =
                unsafe { CMBlockBufferCreateWithMemoryBlock(ptr::null(), ptr::null_mut(), sample.len(), ptr::null(), ptr::null(), 0, sample.len(), ASSURE_MEMORY_NOW, &mut block) };
            if status != 0 || block.is_null() {
                return None;
            }
            let block = Owned(block);
            // SAFETY: copies `sample.len()` bytes into a block that long.
            if unsafe { CMBlockBufferReplaceDataBytes(sample.as_ptr().cast(), block.0, 0, sample.len()) } != 0 {
                return None;
            }
            let size = sample.len();
            let mut buffer: *mut c_void = ptr::null_mut();
            // SAFETY: one sample of `size` bytes in a live block, in a live
            // format, with no timing; `buffer` is owned on success.
            let status = unsafe { CMSampleBufferCreateReady(ptr::null(), block.0, format.0, 1, 0, ptr::null(), 1, &size, &mut buffer) };
            if status != 0 || buffer.is_null() {
                return None;
            }
            let buffer = Owned(buffer);
            let mut picture: *mut c_void = ptr::null_mut();
            // SAFETY: decodes synchronously (no flags): the callback runs
            // with `&mut picture` before this returns, and the wait covers a
            // decoder that deferred anyway, so the slot outlives every use.
            let status = unsafe {
                let status = VTDecompressionSessionDecodeFrame(session.0, buffer.0, 0, (&mut picture as *mut *mut c_void).cast(), ptr::null_mut());
                VTDecompressionSessionWaitForAsynchronousFrames(session.0);
                status
            };
            let picture = NonNull::new(picture.cast::<CVPixelBuffer>())?;
            // SAFETY: the callback retained the buffer for this to own.
            let picture = unsafe { CFRetained::from_raw(picture) };
            (status == 0).then_some(Picture(picture))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_annex_b_stream_splits_at_its_start_codes() {
        let stream = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5, 6];
        assert_eq!(units(&stream), vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 4, 5, 6][..]]);
        assert!(units(&[1, 2, 3]).is_empty(), "no start code, no units");
        assert!(units(&[0, 0, 1]).is_empty(), "a start code and nothing after it");
    }

    #[test]
    fn a_sample_is_its_picture_units_behind_their_lengths() {
        // SPS, PPS and a delimiter go in the format, not the sample.
        let unit = [0, 0, 0, 1, 0x09, 0xF0, 0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x06, 9, 0, 0, 1, 0x65, 4, 5];
        assert_eq!(length_prefixed(Codec::H264, &unit), Some(vec![0, 0, 0, 2, 0x06, 9, 0, 0, 0, 3, 0x65, 4, 5]));
        assert_eq!(length_prefixed(Codec::H264, &[0, 0, 1, 0x67, 1]), None, "parameter sets alone are no picture");
        // HEVC's unit type is in bits 1..7 of its first byte: 32 (VPS) is
        // 0x40, 19 (an IDR slice) is 0x26.
        let hevc = [0, 0, 1, 0x40, 1, 0, 0, 1, 0x26, 1, 7];
        assert_eq!(length_prefixed(Codec::Hevc, &hevc), Some(vec![0, 0, 0, 3, 0x26, 1, 7]));
        assert_eq!(Codec::named("hevc"), Codec::Hevc);
        assert_eq!(Codec::named("h264"), Codec::H264);
    }

    /// A stream's parameter sets and its access units, as the engine hands
    /// them over: the sets apart, each picture unit an access unit (the
    /// fixtures have one slice a frame).
    #[cfg(target_os = "macos")]
    fn stream(codec: Codec, annex_b: &[u8]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let (mut sets, mut frames, mut pending) = (Vec::new(), Vec::new(), Vec::new());
        for unit in units(annex_b) {
            let kind = codec.unit_type(unit[0]);
            let (set, picture) = match codec {
                Codec::H264 => (matches!(kind, 7 | 8), matches!(kind, 1 | 5)),
                Codec::Hevc => (matches!(kind, 32..=34), kind < 32),
            };
            if set {
                sets.push(unit.to_vec());
                continue;
            }
            pending.extend_from_slice(&[0, 0, 0, 1]);
            pending.extend_from_slice(unit);
            if picture {
                frames.push(std::mem::take(&mut pending));
            }
        }
        (sets, frames)
    }

    /// The decoder makes a picture of every frame of a real stream, of the
    /// stream's size, in the format the interface's surfaces take; and of
    /// none before it is configured.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_stream_decodes_to_pictures_the_interface_can_draw() {
        for (codec, bytes, frames_in) in [
            (Codec::H264, &include_bytes!("fixtures/a.h264")[..], 3),
            (Codec::Hevc, &include_bytes!("fixtures/b.h265")[..], 2),
        ] {
            let (sets, frames) = stream(codec, bytes);
            assert_eq!(frames.len(), frames_in, "{codec:?}");
            let mut decoder = Decoder::default();
            assert!(decoder.decode(&frames[0]).is_none(), "{codec:?}: nothing before the parameter sets");
            assert!(decoder.configure(codec, &sets[..1]).is_err(), "{codec:?}: too few sets");
            decoder.configure(codec, &sets).unwrap();
            // (The same sets again keep the session.)
            decoder.configure(codec, &sets).unwrap();
            for (index, frame) in frames.iter().enumerate() {
                let picture = decoder.decode(frame).unwrap_or_else(|| panic!("{codec:?}: frame {index} made no picture"));
                assert_eq!(picture.size(), (64, 48), "{codec:?}");
                let surface = picture.surface().expect("a surface the interface draws");
                assert_eq!((surface.width(), surface.height()), (64, 48));
                assert_eq!(surface.format(), zgx::native_surface::SurfaceFormat::Nv12FullRange);
            }
            assert!(decoder.decode(&[0, 0, 0, 1]).is_none(), "{codec:?}: an empty unit");
        }
    }
}
