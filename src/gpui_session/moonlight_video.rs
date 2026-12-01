//! Decode Moonlight H.264 access units through the platform codecs used by GPUI.

use super::Handler;
use hbb_common::{bail, ResultType};

cfg_if::cfg_if! {
    if #[cfg(any(
        target_os = "ios",
        all(target_os = "android", feature = "mediacodec"),
        all(not(any(target_os = "android", target_os = "ios")), feature = "hwcodec"),
    ))] {
        use super::InvokeUiSession;
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        use scrap::{ImageFormat, ImageRgb, hwcodec::HwRamDecoder};
        #[cfg(target_os = "android")]
        use scrap::{CodecFormat, ImageFormat, ImageRgb, mediacodec::MediaCodecDecoder};
        #[cfg(target_os = "ios")]
        use scrap::{
            CodecFormat,
            video_toolbox::{Decoder as VideoToolboxDecoder, Surface},
        };
        pub(super) struct H264FrameDecoder {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            decoder: HwRamDecoder,
            #[cfg(target_os = "android")]
            decoder: MediaCodecDecoder,
            #[cfg(target_os = "ios")]
            decoder: VideoToolboxDecoder,
            #[cfg(target_os = "ios")]
            surface: Option<Surface>,
            #[cfg(not(target_os = "ios"))]
            image: ImageRgb,
            #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux")))]
            scratch: Vec<u8>,
        }

        impl H264FrameDecoder {
            pub(super) fn new(width: u16, height: u16, fps: u16) -> ResultType<Self> {
                if width == 0 || height == 0 || fps == 0 {
                    bail!("Invalid H.264 stream mode");
                }

                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                let decoder = HwRamDecoder::new_preferred_h264()?;

                #[cfg(target_os = "android")]
                let decoder = {
                    let mut decoder = MediaCodecDecoder::new(CodecFormat::H264).ok_or_else(|| {
                        hbb_common::anyhow::anyhow!("H.264 MediaCodec decoder is unavailable")
                    })?;
                    decoder.set_video_size(width.into(), height.into(), fps.into())?;
                    decoder
                };

                #[cfg(target_os = "ios")]
                let decoder = VideoToolboxDecoder::new(CodecFormat::H264).ok_or_else(|| {
                    hbb_common::anyhow::anyhow!("H.264 VideoToolbox decoder is unavailable")
                })?;

                #[cfg(any(target_os = "linux", target_os = "android"))]
                let layout = ImageFormat::NV12;
                #[cfg(not(any(target_os = "ios", target_os = "linux", target_os = "android")))]
                let layout = ImageFormat::ARGB;

                Ok(Self {
                    decoder,
                    #[cfg(target_os = "ios")]
                    surface: None,
                    #[cfg(not(target_os = "ios"))]
                    image: ImageRgb::new(layout, 1),
                    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux")))]
                    scratch: Vec::new(),
                })
            }

            pub(super) fn decode(&mut self, annex_b: &[u8], _pts_ms: i64) -> ResultType<bool> {
                if annex_b.is_empty() {
                    return Ok(false);
                }

                #[cfg(target_os = "linux")]
                {
                    self.decoder.decode_nv12(annex_b, &mut self.image)
                }

                #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux")))]
                {
                    let frames = self.decoder.decode(annex_b)?;
                    let Some(frame) = frames.last() else {
                        return Ok(false);
                    };
                    frame.to_fmt(&mut self.image, &mut self.scratch)?;
                    Ok(true)
                }

                #[cfg(target_os = "android")]
                {
                    self.decoder.decode(annex_b, _pts_ms, &mut self.image)
                }

                #[cfg(target_os = "ios")]
                {
                    self.surface = self.decoder.decode_access_unit(annex_b, _pts_ms)?;
                    Ok(self.surface.is_some())
                }
            }

            pub(super) fn poll(&mut self) -> ResultType<bool> {
                #[cfg(target_os = "android")]
                if self.decoder.has_pending_output() {
                    return self.decoder.poll_output(&mut self.image);
                }
                Ok(false)
            }

            pub(super) fn extent(&self) -> Option<(u32, u32)> {
                #[cfg(target_os = "ios")]
                {
                    self.surface.as_ref().map(Surface::extent)
                }
                #[cfg(not(target_os = "ios"))]
                {
                    let (width, height) = (self.image.w.try_into().ok()?, self.image.h.try_into().ok()?);
                    (width > 0 && height > 0).then_some((width, height))
                }
            }

            pub(super) fn publish(&mut self, handler: &Handler, display: usize) {
                #[cfg(not(target_os = "ios"))]
                handler.on_rgba(display, &mut self.image);
                #[cfg(target_os = "ios")]
                if let Some(surface) = self.surface.take() {
                    handler.on_ios_surface(display, surface);
                }
            }
        }

        #[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
        mod tests {
            use super::*;
            use crate::gpui_session::SessionHandle;
            use base::message_proto::DisplayInfo;
            use session_model::FrameBuffer;

            const FIXTURE: &[u8] = include_bytes!("../../libs/hardware-video-codecs/src/res/720p.h264");

            #[test]
            fn annex_b_decode_produces_a_native_render_frame() {
                #[cfg(target_os = "linux")]
                let (format, stride, bytes) = (ImageFormat::NV12, 1280, 1280 * 720 * 3 / 2);
                #[cfg(not(target_os = "linux"))]
                let (format, stride, bytes) = (ImageFormat::ARGB, 1280 * 4, 1280 * 720 * 4);
                let mut decoder = H264FrameDecoder {
                    decoder: HwRamDecoder::new_software_h264().unwrap(),
                    image: ImageRgb::new(format, 1),
                    #[cfg(not(target_os = "linux"))]
                    scratch: Vec::new(),
                };
                #[cfg(target_os = "linux")]
                let mut reference = HwRamDecoder::new_software_h264().unwrap();
                let handle = SessionHandle {
                    session: Default::default(),
                };
                handle.session.ui_handler.set_displays(&vec![DisplayInfo {
                    width: 1280,
                    height: 720,
                    online: true,
                    ..Default::default()
                }]);

                for index in 0..2 {
                    assert!(decoder.decode(FIXTURE, index * 16).unwrap());
                    assert_eq!(decoder.extent(), Some((1280, 720)));
                    #[cfg(target_os = "linux")]
                    {
                        let mut expected = ImageRgb::new(format, 1);
                        reference
                            .decode(FIXTURE)
                            .unwrap()
                            .last()
                            .unwrap()
                            .to_fmt(&mut expected, &mut Vec::new())
                            .unwrap();
                        assert_eq!(decoder.image.raw, expected.raw);
                    }
                    decoder.publish(&handle.session.ui_handler, 0);
                    let frame = handle.take_frame(0).unwrap();
                    #[cfg(target_os = "linux")]
                    assert!(frame.is_nv12());
                    assert_eq!(frame.extent(), (1280, 720));
                    assert_eq!(frame.stride(), stride);
                    assert_eq!(frame.as_ref().len(), bytes);
                }
                assert!(!decoder.decode(&[], 32).unwrap());
                assert!(!decoder.poll().unwrap());
                assert!(handle.take_frame(0).is_none());
            }
        }
    } else {
        pub(super) enum H264FrameDecoder {}

        impl H264FrameDecoder {
            pub(super) fn new(_width: u16, _height: u16, _fps: u16) -> ResultType<Self> {
                bail!("This build does not include a native H.264 decoder");
            }

            pub(super) fn decode(&mut self, _annex_b: &[u8], _pts_ms: i64) -> ResultType<bool> {
                match *self {}
            }

            pub(super) fn poll(&mut self) -> ResultType<bool> {
                match *self {}
            }

            pub(super) fn extent(&self) -> Option<(u32, u32)> {
                match *self {}
            }

            pub(super) fn publish(&mut self, _handler: &Handler, _display: usize) {
                match *self {}
            }
        }
    }
}
