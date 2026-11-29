//! Decode Moonlight H.264 access units into the native renderer's Linux NV12 layout.

use hbb_common::ResultType;
use scrap::{ImageFormat, ImageRgb, hwcodec::HwRamDecoder};

pub struct H264FrameDecoder {
    decoder: HwRamDecoder,
    image: ImageRgb,
    scratch: Vec<u8>,
}

impl H264FrameDecoder {
    pub fn new() -> ResultType<Self> {
        Ok(Self {
            decoder: HwRamDecoder::new_software_h264()?,
            image: ImageRgb::new(ImageFormat::NV12, 1),
            scratch: Vec::new(),
        })
    }

    /// Return the newest image from one Annex B access unit. The caller may take the pixel buffer.
    pub fn decode(&mut self, annex_b: &[u8]) -> ResultType<Option<&mut ImageRgb>> {
        if annex_b.is_empty() {
            return Ok(None);
        }
        let frames = self.decoder.decode(annex_b)?;
        let Some(frame) = frames.last() else {
            return Ok(None);
        };
        frame.to_fmt(&mut self.image, &mut self.scratch)?;
        Ok(Some(&mut self.image))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpui_session::{InvokeUiSession, SessionHandle};
    use base::message_proto::DisplayInfo;
    use xscc_session_model::FrameBuffer;

    const FIXTURE: &[u8] = include_bytes!("../../libs/hardware-video-codecs/src/res/720p.h264");

    #[test]
    fn annex_b_decode_produces_a_native_render_frame() {
        let mut decoder = H264FrameDecoder::new().unwrap();
        let handle = SessionHandle {
            session: Default::default(),
        };
        handle.session.ui_handler.set_displays(&vec![DisplayInfo {
            width: 1280,
            height: 720,
            online: true,
            ..Default::default()
        }]);

        for _ in 0..2 {
            let image = decoder.decode(FIXTURE).unwrap().unwrap();
            handle.session.ui_handler.on_rgba(0, image);
            let frame = handle.take_frame(0).unwrap();
            assert!(frame.is_nv12());
            assert_eq!(frame.extent(), (1280, 720));
            assert_eq!(frame.stride(), 1280);
            assert_eq!(frame.as_ref().len(), 1280 * 720 * 3 / 2);
        }
        assert!(decoder.decode(&[]).unwrap().is_none());
        assert!(handle.take_frame(0).is_none());
    }
}
