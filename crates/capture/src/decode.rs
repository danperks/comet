//! Viewer-side H.264/HEVC decode. macOS uses VideoToolbox; elsewhere unsupported.

use super::{CaptureError, Result};

/// One decoded frame, packed BGRA8 (no row padding).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedVideoFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Converts Annex-B start codes to 4-byte length-prefixed AVCC NAL units.
pub fn annex_b_to_avcc(input: &[u8]) -> Result<Vec<u8>> {
    let starts = annex_b_start_codes(input);
    if starts.is_empty() {
        return Err(CaptureError::Encode(
            "H.264 frame contained no Annex-B start codes".into(),
        ));
    }
    let mut out = Vec::with_capacity(input.len());
    for (i, (offset, prefix)) in starts.iter().copied().enumerate() {
        let nal_start = offset + prefix;
        let nal_end = starts
            .get(i + 1)
            .map(|(next, _)| *next)
            .unwrap_or(input.len());
        if nal_end <= nal_start {
            return Err(CaptureError::Encode("empty H.264 NAL".into()));
        }
        let len = u32::try_from(nal_end - nal_start)
            .map_err(|_| CaptureError::Encode("H.264 NAL too large".into()))?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&input[nal_start..nal_end]);
    }
    Ok(out)
}

fn annex_b_start_codes(input: &[u8]) -> Vec<(usize, usize)> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= input.len() {
        if i + 4 <= input.len()
            && input[i] == 0
            && input[i + 1] == 0
            && input[i + 2] == 0
            && input[i + 3] == 1
        {
            starts.push((i, 4));
            i += 4;
        } else if input[i] == 0 && input[i + 1] == 0 && input[i + 2] == 1 {
            starts.push((i, 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{DecodedVideoFrame, annex_b_to_avcc};
    use crate::pixels::PixelFrame;
    use crate::{CaptureError, EncodedVideoFrame, Result, VideoCodec};
    use apple_cf::cf::{AsCFType, CFDictionary, CFNumber, CFString};
    use apple_cf::cm::{
        CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime,
    };
    use apple_cf::cv::CVPixelBuffer;
    use apple_cf::raw;
    use std::sync::{Arc, Mutex};
    use videotoolbox::{DecompressionSession, PixelTransferSession};

    const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
    const NV12_FULL: u32 = u32::from_be_bytes(*b"420f");

    /// Destination attributes for the decompression session: NV12 full-range
    /// (the one pixel format the gpui Metal surface pipeline accepts) in
    /// IOSurface-backed buffers (what `CVMetalTextureCache` binds zero-copy).
    fn destination_attributes() -> CFDictionary {
        let format_key = CFString::new("PixelFormatType");
        let format = CFNumber::from_i64(i64::from(NV12_FULL));
        let surface_key = CFString::new("IOSurfaceProperties");
        let surface_props = CFDictionary::from_pairs(&[]);
        CFDictionary::from_pairs(&[
            (&format_key as &dyn AsCFType, &format as &dyn AsCFType),
            (
                &surface_key as &dyn AsCFType,
                &surface_props as &dyn AsCFType,
            ),
        ])
    }

    pub struct VideoDecoder {
        session: Option<DecompressionSession>,
        format: Option<CMFormatDescription>,
        latest: Arc<Mutex<Option<CVPixelBuffer>>>,
        transfer: Option<PixelTransferSession>,
        awaiting_keyframe: bool,
        last_codec: Option<VideoCodec>,
        last_sets: Vec<Vec<u8>>,
    }

    impl VideoDecoder {
        pub fn new() -> Self {
            Self {
                session: None,
                format: None,
                latest: Arc::new(Mutex::new(None)),
                transfer: None,
                awaiting_keyframe: true,
                last_codec: None,
                last_sets: Vec::new(),
            }
        }

        pub fn configure(&mut self, codec: VideoCodec, parameter_sets: &[Vec<u8>]) -> Result<()> {
            let minimum_sets = match codec {
                VideoCodec::H264 => 2, // SPS + PPS
                VideoCodec::Hevc => 3, // VPS + SPS + PPS
            };
            if parameter_sets.len() < minimum_sets {
                return Err(CaptureError::Encode(format!(
                    "{codec:?} stream did not include its parameter sets"
                )));
            }
            if self.session.is_some()
                && self.last_codec == Some(codec)
                && self.last_sets == parameter_sets
            {
                return Ok(());
            }
            let format = format_from_parameter_sets(codec, parameter_sets)?;
            let latest = self.latest.clone();
            let session = DecompressionSession::new_with_image_buffer_attributes(
                &format,
                Some(&destination_attributes()),
                move |frame| {
                    if frame.status == 0
                        && let Some(buffer) = frame.image_buffer
                        && let Ok(mut slot) = latest.lock()
                    {
                        *slot = Some(buffer);
                    }
                },
            )
            .map_err(|e| CaptureError::Encode(e.to_string()))?;
            let _ = session.set_real_time(true);
            self.format = Some(format);
            self.session = Some(session);
            self.transfer = PixelTransferSession::new().ok();
            self.awaiting_keyframe = true;
            self.last_codec = Some(codec);
            self.last_sets = parameter_sets.to_vec();
            Ok(())
        }

        /// Decodes one access unit and copies the result to packed BGRA.
        /// The still/screenshot path — anything that needs addressable pixels.
        pub fn decode(&mut self, frame: &EncodedVideoFrame) -> Result<Option<DecodedVideoFrame>> {
            let Some(buffer) = self.decode_buffer(frame)? else {
                return Ok(None);
            };
            Ok(Some(copy_bgra(&buffer, self.transfer.as_ref())?))
        }

        /// Decodes one access unit and hands back the decoder's own pixel
        /// buffer, uncopied. The live-viewer path: the buffer goes straight to
        /// the GPU via `gpui::surface`.
        pub fn decode_pixels(&mut self, frame: &EncodedVideoFrame) -> Result<Option<PixelFrame>> {
            Ok(self.decode_buffer(frame)?.map(PixelFrame::new))
        }

        fn decode_buffer(&mut self, frame: &EncodedVideoFrame) -> Result<Option<CVPixelBuffer>> {
            let Some(session) = self.session.as_ref() else {
                return Ok(None);
            };
            let Some(format) = self.format.as_ref() else {
                return Ok(None);
            };
            if self.awaiting_keyframe && !frame.keyframe {
                return Ok(None);
            }
            let avcc = annex_b_to_avcc(&frame.data)?;
            let sample = sample_buffer(&avcc, format, frame.pts_micros)?;
            session
                .decode(&sample)
                .map_err(|e| CaptureError::Encode(e.to_string()))?;
            session
                .wait_for_async_frames()
                .map_err(|e| CaptureError::Encode(e.to_string()))?;
            let Some(buffer) = self.latest.lock().ok().and_then(|mut g| g.take()) else {
                return Ok(None);
            };
            if frame.keyframe {
                self.awaiting_keyframe = false;
            }
            Ok(Some(buffer))
        }
    }

    fn format_from_parameter_sets(
        codec: VideoCodec,
        sets: &[Vec<u8>],
    ) -> Result<CMFormatDescription> {
        let pointers: Vec<*const u8> = sets.iter().map(|s| s.as_ptr()).collect();
        let sizes: Vec<usize> = sets.iter().map(Vec::len).collect();
        let mut out: raw::CMFormatDescriptionRef = std::ptr::null_mut();
        let status = match codec {
            VideoCodec::H264 => unsafe {
                raw::CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    std::ptr::null_mut(),
                    sets.len(),
                    pointers.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    &mut out,
                )
            },
            VideoCodec::Hevc => unsafe {
                raw::CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    std::ptr::null_mut(),
                    sets.len(),
                    pointers.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    std::ptr::null_mut(),
                    &mut out,
                )
            },
        };
        if status != 0 || out.is_null() {
            return Err(CaptureError::Encode(format!(
                "{codec:?} format description status {status}"
            )));
        }
        CMFormatDescription::from_raw(out as *mut std::ffi::c_void)
            .ok_or_else(|| CaptureError::Encode(format!("{codec:?} format description was null")))
    }

    fn sample_buffer(
        avcc: &[u8],
        format: &CMFormatDescription,
        pts_micros: u64,
    ) -> Result<CMSampleBuffer> {
        let block = CMBlockBuffer::create(avcc)
            .ok_or_else(|| CaptureError::Encode("could not wrap H.264 sample".into()))?;
        let pts = CMTime::new(i64::try_from(pts_micros).unwrap_or(0), 1_000_000);
        let timing = CMSampleTimingInfo::with_times(CMTime::INVALID, pts, CMTime::INVALID);
        let mut sample: raw::CMSampleBufferRef = std::ptr::null_mut();
        let size = avcc.len();
        let status = unsafe {
            raw::CMSampleBufferCreateReady(
                std::ptr::null_mut(),
                block.as_ptr() as raw::CMBlockBufferRef,
                format.as_ptr() as raw::CMFormatDescriptionRef,
                1,
                1,
                (&timing as *const CMSampleTimingInfo).cast(),
                1,
                &size,
                &mut sample,
            )
        };
        if status != 0 || sample.is_null() {
            return Err(CaptureError::Encode(format!(
                "H.264 sample buffer status {status}"
            )));
        }
        CMSampleBuffer::from_raw(sample as *mut std::ffi::c_void)
            .ok_or_else(|| CaptureError::Encode("H.264 sample buffer was null".into()))
    }

    fn copy_bgra(
        buffer: &CVPixelBuffer,
        transfer: Option<&PixelTransferSession>,
    ) -> Result<DecodedVideoFrame> {
        let owned;
        let src = if buffer.pixel_format() == BGRA {
            buffer
        } else {
            let dest = CVPixelBuffer::create(buffer.width(), buffer.height(), BGRA)
                .map_err(|e| CaptureError::Encode(format!("BGRA buffer {e}")))?;
            let xfer = transfer.ok_or_else(|| {
                CaptureError::Encode("no pixel transfer session for H.264 decode".into())
            })?;
            xfer.transfer(buffer, &dest)
                .map_err(|e| CaptureError::Encode(e.to_string()))?;
            owned = dest;
            &owned
        };
        let guard = src
            .lock_read_only()
            .map_err(|e| CaptureError::Encode(format!("lock decoded frame {e}")))?;
        let width = u32::try_from(guard.width())
            .map_err(|_| CaptureError::Encode("decoded width overflow".into()))?;
        let height = u32::try_from(guard.height())
            .map_err(|_| CaptureError::Encode("decoded height overflow".into()))?;
        let stride = guard.bytes_per_row();
        let row_bytes = (width as usize).saturating_mul(4);
        let src_bytes = guard.as_slice();
        let mut bgra = vec![0u8; row_bytes.saturating_mul(height as usize)];
        for y in 0..height as usize {
            let src_off = y.saturating_mul(stride);
            let dst_off = y.saturating_mul(row_bytes);
            let src_row = src_bytes
                .get(src_off..src_off.saturating_add(row_bytes))
                .ok_or_else(|| CaptureError::Encode("decoded frame row overflow".into()))?;
            bgra[dst_off..dst_off + row_bytes].copy_from_slice(src_row);
        }
        Ok(DecodedVideoFrame {
            width,
            height,
            bgra,
        })
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::DecodedVideoFrame;
    use crate::pixels::PixelFrame;
    use crate::{CaptureError, EncodedVideoFrame, Result, VideoCodec};

    pub struct VideoDecoder;

    impl VideoDecoder {
        pub fn new() -> Self {
            Self
        }

        pub fn configure(&mut self, _codec: VideoCodec, _parameter_sets: &[Vec<u8>]) -> Result<()> {
            Err(CaptureError::Unsupported)
        }

        pub fn decode(&mut self, _frame: &EncodedVideoFrame) -> Result<Option<DecodedVideoFrame>> {
            Err(CaptureError::Unsupported)
        }

        pub fn decode_pixels(&mut self, _frame: &EncodedVideoFrame) -> Result<Option<PixelFrame>> {
            Err(CaptureError::Unsupported)
        }
    }
}

pub use platform::VideoDecoder;

impl Default for VideoDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annex_b_to_avcc_round_trips_two_nals() {
        let annex = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 9];
        let avcc = annex_b_to_avcc(&annex).expect("avcc");
        assert_eq!(
            avcc,
            [
                0, 0, 0, 3, 0x67, 1, 2, //
                0, 0, 0, 2, 0x68, 9
            ]
        );
    }

    #[test]
    fn annex_b_rejects_empty() {
        assert!(annex_b_to_avcc(&[0, 1, 2]).is_err());
    }
}
