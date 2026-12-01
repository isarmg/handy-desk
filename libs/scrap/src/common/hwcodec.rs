use crate::{
    codec::{
        base_bitrate, bitrate_for_fps, codec_thread_num, enable_hwcodec_option, EncoderApi,
        EncoderCfg,
    },
    convert::*,
    CodecFormat, EncodeInput, ImageFormat, ImageRgb, Pixfmt, HW_STRIDE_ALIGN,
};
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use hbb_common::{
    anyhow::{anyhow, bail, Context},
    bytes::Bytes,
    log,
    serde_derive::{Deserialize, Serialize},
    serde_json, ResultType,
};
use hwcodec::{
    common::{
        DataFormat, HwcodecErrno,
        Quality::{self, *},
        RateControl::{self, *},
    },
    ffmpeg::AVPixelFormat,
    ffmpeg_ram::{
        decode::{DecodeContext, DecodeFrame, Decoder},
        encode::{EncodeContext, EncodeFrame, Encoder},
        CodecInfo,
    },
};

#[cfg(windows)]
pub use hwcodec::common::child_exit_when_parent_exit;

const DEFAULT_PIXFMT: AVPixelFormat = AVPixelFormat::AV_PIX_FMT_NV12;
pub const DEFAULT_FPS: i32 = 30;
const DEFAULT_GOP: i32 = i32::MAX;
const DEFAULT_HW_QUALITY: Quality = Quality_Default;
pub const ERR_HEVC_POC: i32 = HwcodecErrno::HWCODEC_ERR_HEVC_COULD_NOT_FIND_POC as i32;

crate::generate_call_macro!(call_yuv, false);

#[cfg(not(target_os = "android"))]
lazy_static::lazy_static! {
    static ref CONFIG: std::sync::Arc<std::sync::Mutex<Option<HwCodecConfig>>> = Default::default();
    static ref CONFIG_SET_BY_IPC: std::sync::Arc<std::sync::Mutex<bool>> = Default::default();
}

#[derive(Debug, Clone)]
pub struct HwRamEncoderConfig {
    pub name: String,
    pub mc_name: Option<String>,
    pub width: usize,
    pub height: usize,
    pub quality: f32,
    pub keyframe_interval: Option<usize>,
}

pub struct HwRamEncoder {
    encoder: Encoder,
    pub format: DataFormat,
    pub pixfmt: AVPixelFormat,
    bitrate: u32, //kbs
    config: HwRamEncoderConfig,
    streaming_fps: Option<u32>,
    bitrate_limit: Option<u32>,
}

impl EncoderApi for HwRamEncoder {
    fn new(cfg: EncoderCfg, i444: bool) -> ResultType<Self> {
        Self::create(cfg, i444, None)
    }

    fn new_streaming(cfg: EncoderCfg, i444: bool, fps: u32) -> ResultType<Self> {
        Self::create(cfg, i444, Some(fps))
    }

    fn encode_to_message(&mut self, input: EncodeInput, ms: i64) -> ResultType<VideoFrame> {
        let mut vf = VideoFrame::new();
        let mut frames = Vec::new();
        for frame in self
            .encode(input.yuv()?, ms)
            .with_context(|| "Failed to encode")?
        {
            frames.push(EncodedVideoFrame {
                data: Bytes::from(frame.data),
                pts: frame.pts,
                key: frame.key == 1,
                ..Default::default()
            });
        }
        if frames.len() > 0 {
            let frames = EncodedVideoFrames {
                frames: frames.into(),
                ..Default::default()
            };
            match self.format {
                DataFormat::H264 => vf.set_h264s(frames),
                DataFormat::H265 => vf.set_h265s(frames),
                _ => bail!("unsupported format: {:?}", self.format),
            }
            Ok(vf)
        } else {
            Ok(vf)
        }
    }

    #[cfg(windows)]
    fn retirement_supported(&self) -> bool {
        true // All RAM hardware encoding here uses the owned FFmpeg encoder.
    }

    #[cfg(windows)]
    fn retire_for_display_change(
        &mut self,
        capture_device: *mut std::ffi::c_void,
        timeout: std::time::Duration,
    ) -> ResultType<()> {
        self.encoder
            .retire(capture_device, timeout.as_millis().min(1500) as i32)
            .map_err(|error| anyhow!("RAM GPU encoder retirement failed: code={error}"))
    }

    fn yuvfmt(&self) -> crate::EncodeYuvFormat {
        let pixfmt = if self.pixfmt == AVPixelFormat::AV_PIX_FMT_NV12 {
            Pixfmt::NV12
        } else {
            Pixfmt::I420
        };
        let stride = self
            .encoder
            .linesize
            .clone()
            .drain(..)
            .map(|i| i as usize)
            .collect();
        crate::EncodeYuvFormat {
            pixfmt,
            w: self.encoder.ctx.width as _,
            h: self.encoder.ctx.height as _,
            stride,
            u: self.encoder.offset[0] as _,
            v: if pixfmt == Pixfmt::NV12 {
                0
            } else {
                self.encoder.offset[1] as _
            },
        }
    }

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool {
        false
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()> {
        let mut bitrate = Self::bitrate(
            &self.config.name,
            self.config.width,
            self.config.height,
            ratio,
        );
        if bitrate > 0 {
            bitrate = Self::check_bitrate_range(&self.config, bitrate);
            if self.streaming_fps.is_some() {
                bitrate = bitrate_for_fps(bitrate, self.streaming_fps);
            }
            if let Some(limit) = self.bitrate_limit {
                bitrate = bitrate.min(limit);
            }
            if self.streaming_fps.is_some() || self.bitrate_limit.is_some() {
                self.encoder
                    .set_bitrate(bitrate as _)
                    .map_err(|err| anyhow!("streaming bitrate update failed: {err:?}"))?;
            } else {
                self.encoder.set_bitrate(bitrate as _).ok();
            }
            self.bitrate = bitrate;
        }
        self.config.quality = ratio;
        Ok(())
    }

    fn bitrate_limit(&self) -> Option<u32> {
        self.bitrate_limit
    }

    fn set_bitrate_limit(&mut self, limit: Option<u32>) -> ResultType<()> {
        let previous = self.bitrate_limit;
        self.bitrate_limit = limit;
        // Even restoring Auto must surface a native encoder update failure.
        let result = if limit.is_none() && self.streaming_fps.is_none() {
            let bitrate = Self::check_bitrate_range(
                &self.config,
                Self::bitrate(
                    &self.config.name,
                    self.config.width,
                    self.config.height,
                    self.config.quality,
                ),
            );
            self.encoder
                .set_bitrate(bitrate as _)
                .map_err(|error| anyhow!("Automatic bitrate restore failed: {error:?}"))
                .map(|_| {
                    self.bitrate = bitrate;
                })
        } else {
            self.set_quality(self.config.quality)
        };
        if result.is_err() {
            self.bitrate_limit = previous;
        }
        result
    }

    fn bitrate(&self) -> u32 {
        self.bitrate
    }

    fn support_changing_quality(&self) -> bool {
        ["vaapi"].iter().all(|&x| !self.config.name.contains(x))
    }

    fn latency_free(&self) -> bool {
        ["mediacodec", "videotoolbox"]
            .iter()
            .all(|&x| !self.config.name.contains(x))
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn disable(&self) {
        HwCodecConfig::clear(false, true);
    }
}

impl HwRamEncoder {
    fn create(cfg: EncoderCfg, _i444: bool, streaming_fps: Option<u32>) -> ResultType<Self> {
        match cfg {
            EncoderCfg::HWRAM(config) => {
                let rc = Self::rate_control(&config);
                let mut bitrate =
                    Self::bitrate(&config.name, config.width, config.height, config.quality);
                bitrate = Self::check_bitrate_range(&config, bitrate);
                bitrate = bitrate_for_fps(bitrate, streaming_fps);
                let gop = config.keyframe_interval.unwrap_or(DEFAULT_GOP as _) as i32;
                let ctx = EncodeContext {
                    name: config.name.clone(),
                    mc_name: config.mc_name.clone(),
                    width: config.width as _,
                    height: config.height as _,
                    pixfmt: DEFAULT_PIXFMT,
                    align: HW_STRIDE_ALIGN as _,
                    kbs: bitrate as i32,
                    fps: streaming_fps.map(|fps| fps as i32).unwrap_or(DEFAULT_FPS),
                    gop,
                    quality: DEFAULT_HW_QUALITY,
                    rc,
                    q: -1,
                    thread_count: codec_thread_num(16) as _, // ffmpeg's thread_count is used for cpu
                };
                let format = match Encoder::format_from_name(config.name.clone()) {
                    Ok(format) => format,
                    Err(_) => {
                        return Err(anyhow!(format!(
                            "failed to get format from name:{}",
                            config.name
                        )))
                    }
                };
                match Encoder::new(ctx.clone()) {
                    Ok(encoder) => Ok(HwRamEncoder {
                        encoder,
                        format,
                        pixfmt: ctx.pixfmt,
                        bitrate,
                        config,
                        streaming_fps,
                        bitrate_limit: None,
                    }),
                    Err(err) => Err(anyhow!(
                        "Failed to create hardware encoder {}: {err:?}",
                        config.name
                    )),
                }
            }
            _ => Err(anyhow!("encoder type mismatch")),
        }
    }

    pub fn try_get(format: CodecFormat) -> Option<CodecInfo> {
        let mut info = None;
        let best = CodecInfo::prioritized(HwCodecConfig::get().ram_encode);
        match format {
            CodecFormat::H264 => {
                if let Some(v) = best.h264 {
                    info = Some(v);
                }
            }
            CodecFormat::H265 => {
                if let Some(v) = best.h265 {
                    info = Some(v);
                }
            }
            _ => {}
        }
        info
    }

    pub fn encode(&mut self, yuv: &[u8], ms: i64) -> ResultType<Vec<EncodeFrame>> {
        self.encoder
            .encode(yuv, ms)
            .map(std::mem::take)
            .map_err(|code| {
                anyhow!(
                    "{} encoder failed with FFmpeg error {code}",
                    self.config.name
                )
            })
    }

    fn rate_control(_config: &HwRamEncoderConfig) -> RateControl {
        #[cfg(target_os = "android")]
        if _config.name.contains("mediacodec") {
            return RC_VBR;
        }
        RC_CBR
    }

    pub fn bitrate(name: &str, width: usize, height: usize, ratio: f32) -> u32 {
        Self::calc_bitrate(width, height, ratio, name.contains("h264"))
    }

    pub fn calc_bitrate(width: usize, height: usize, ratio: f32, h264: bool) -> u32 {
        let base = base_bitrate(width as _, height as _) as f32 * ratio;
        let threshold = 2000.0;
        let decay_rate = 0.001; // 1000 * 0.001 = 1
        let factor: f32 = if cfg!(target_os = "android") {
            // https://stackoverflow.com/questions/26110337/what-are-valid-bit-rates-to-set-for-mediacodec?rq=3
            if base > threshold {
                1.0 + 4.0 / (1.0 + (base - threshold) * decay_rate)
            } else {
                5.0
            }
        } else if h264 {
            if base > threshold {
                1.0 + 1.0 / (1.0 + (base - threshold) * decay_rate)
            } else {
                2.0
            }
        } else {
            if base > threshold {
                1.0 + 0.5 / (1.0 + (base - threshold) * decay_rate)
            } else {
                1.5
            }
        };
        (base * factor) as u32
    }

    pub fn check_bitrate_range(_config: &HwRamEncoderConfig, bitrate: u32) -> u32 {
        bitrate
    }
}

pub struct HwRamDecoder {
    decoder: Decoder,
    pub info: CodecInfo,
}

impl HwRamDecoder {
    pub fn try_get(format: CodecFormat) -> Option<CodecInfo> {
        if !enable_hwcodec_option() {
            return None;
        }
        let best = CodecInfo::prioritized(HwCodecConfig::get().ram_decode);
        match format {
            CodecFormat::H264 => best.h264,
            CodecFormat::H265 => best.h265,
            _ => None,
        }
    }

    pub fn new(format: CodecFormat) -> ResultType<Self> {
        let info = HwRamDecoder::try_get(format);
        log::info!("try create {info:?} ram decoder");
        let Some(info) = info else {
            bail!("unsupported format: {:?}", format);
        };
        Self::from_codec_info(info).inspect_err(|_| HwCodecConfig::clear(false, false))
    }

    /// Open H.264 for a stream which requires that codec even without hardware support.
    pub fn new_preferred_h264() -> ResultType<Self> {
        let Some(info) = Self::try_get(CodecFormat::H264) else {
            return Self::new_software_h264();
        };
        Self::from_codec_info(info).or_else(|hardware_error| {
            log::warn!("H.264 hardware decoding unavailable, using software: {hardware_error}");
            Self::new_software_h264().context(hardware_error)
        })
    }

    pub fn new_software_h264() -> ResultType<Self> {
        let info = CodecInfo::soft()
            .h264
            .expect("invariant: software H.264 decoder profile exists");
        Self::from_codec_info(info)
    }

    fn from_codec_info(info: CodecInfo) -> ResultType<Self> {
        let ctx = DecodeContext {
            name: info.name.clone(),
            device_type: info.hwdevice.clone(),
            thread_count: codec_thread_num(16) as _,
        };
        let decoder = Decoder::new(ctx).map_err(|_| anyhow!("Failed to create decoder"))?;
        Ok(Self { decoder, info })
    }
    pub fn decode<'a>(&'a mut self, data: &[u8]) -> ResultType<Vec<HwRamDecoderImage<'a>>> {
        match self.decoder.decode(data) {
            Ok(v) => Ok(v.iter().map(|f| HwRamDecoderImage { frame: f }).collect()),
            Err(e) => Err(anyhow!(e)),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn decode_nv12(&mut self, data: &[u8], image: &mut ImageRgb) -> ResultType<bool> {
        if !matches!(image.fmt(), ImageFormat::NV12) {
            bail!("H.264 output requires an NV12 image");
        }
        let mut produced = false;
        self.decoder
            .visit_frames(data, |frame| {
                super::nv12::pack_yuv420_rows(
                    frame.width,
                    frame.height,
                    frame.y.rows(),
                    frame.u.rows(),
                    frame.v.as_ref().map(|plane| plane.rows()),
                    &mut image.raw,
                )
                .ok_or(HwcodecErrno::HWCODEC_ERR_COMMON as i32)?;
                image.w = frame.width;
                image.h = frame.height;
                produced = true;
                Ok(())
            })
            .map_err(|error| anyhow!("Failed to decode NV12 frame: {error}"))?;
        Ok(produced)
    }
}

pub struct HwRamDecoderImage<'a> {
    frame: &'a DecodeFrame,
}

impl HwRamDecoderImage<'_> {
    // rgb [in/out] fmt and stride must be set in ImageRgb
    pub fn to_fmt(&self, rgb: &mut ImageRgb, i420: &mut Vec<u8>) -> ResultType<()> {
        let frame = self.frame;
        let width = frame.width;
        let height = frame.height;
        #[cfg(target_os = "linux")]
        if matches!(rgb.fmt(), ImageFormat::NV12) {
            use std::convert::TryFrom;

            let width = usize::try_from(width).context("Invalid decoded NV12 width")?;
            let height = usize::try_from(height).context("Invalid decoded NV12 height")?;
            let planar = match frame.pixfmt {
                AVPixelFormat::AV_PIX_FMT_NV12 => false,
                AVPixelFormat::AV_PIX_FMT_YUV420P => true,
            };
            super::nv12::copy_yuv420(
                &frame.data,
                &frame.linesize,
                width,
                height,
                planar,
                &mut rgb.raw,
            )
            .context("Invalid decoded YUV420 planes")?;
            rgb.w = width;
            rgb.h = height;
            return Ok(());
        }
        rgb.w = width as _;
        rgb.h = height as _;
        let dst_align = rgb.align();
        let bytes_per_row = (rgb.w * 4 + dst_align - 1) & !(dst_align - 1);
        rgb.raw.resize(rgb.h * bytes_per_row, 0);
        match frame.pixfmt {
            AVPixelFormat::AV_PIX_FMT_NV12 => {
                // Keep the existing I420 route in small even-row blocks, without allocating an AVFrame for layout.
                if cfg!(windows) {
                    const ROWS: usize = 32;
                    let stride_y = rgb.w;
                    let stride_uv = rgb.w.div_ceil(2);
                    let rows = rgb.h.min(ROWS);
                    let offset_u = stride_y * rows;
                    let offset_v = offset_u + stride_uv * rows.div_ceil(2);
                    i420.resize(offset_v + stride_uv * rows.div_ceil(2), 0);
                    let y = i420.as_mut_ptr();
                    let u = unsafe { y.add(offset_u) };
                    let v = unsafe { y.add(offset_v) };
                    let f = match rgb.fmt() {
                        ImageFormat::ARGB => I420ToARGB,
                        ImageFormat::ABGR => I420ToABGR,
                        _ => bail!("unsupported format: {:?} -> {:?}", frame.pixfmt, rgb.fmt()),
                    };
                    for row in (0..rgb.h).step_by(ROWS) {
                        let rows = (rgb.h - row).min(ROWS) as i32;
                        call_yuv!(NV12ToI420(
                            frame.data[0].as_ptr().add(row * frame.linesize[0] as usize),
                            frame.linesize[0],
                            frame.data[1]
                                .as_ptr()
                                .add((row / 2) * frame.linesize[1] as usize),
                            frame.linesize[1],
                            y,
                            stride_y as i32,
                            u,
                            stride_uv as i32,
                            v,
                            stride_uv as i32,
                            width,
                            rows,
                        ));
                        call_yuv!(f(
                            y,
                            stride_y as i32,
                            u,
                            stride_uv as i32,
                            v,
                            stride_uv as i32,
                            rgb.raw.as_mut_ptr().add(row * bytes_per_row),
                            bytes_per_row as i32,
                            width,
                            rows,
                        ));
                    }
                } else {
                    let f = match rgb.fmt() {
                        ImageFormat::ARGB => NV12ToARGB,
                        ImageFormat::ABGR => NV12ToABGR,
                        _ => bail!("unsupported format: {:?} -> {:?}", frame.pixfmt, rgb.fmt()),
                    };
                    call_yuv!(f(
                        frame.data[0].as_ptr(),
                        frame.linesize[0],
                        frame.data[1].as_ptr(),
                        frame.linesize[1],
                        rgb.raw.as_mut_ptr(),
                        bytes_per_row as _,
                        width,
                        height,
                    ));
                }
            }
            AVPixelFormat::AV_PIX_FMT_YUV420P => {
                let f = match rgb.fmt() {
                    ImageFormat::ARGB => I420ToARGB,
                    ImageFormat::ABGR => I420ToABGR,
                    _ => bail!("unsupported format: {:?} -> {:?}", frame.pixfmt, rgb.fmt()),
                };
                call_yuv!(f(
                    frame.data[0].as_ptr(),
                    frame.linesize[0],
                    frame.data[1].as_ptr(),
                    frame.linesize[1],
                    frame.data[2].as_ptr(),
                    frame.linesize[2],
                    rgb.raw.as_mut_ptr(),
                    bytes_per_row as _,
                    width,
                    height,
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct HwCodecConfig {
    #[serde(default)]
    pub signature: u64,
    #[serde(default)]
    pub ram_encode: Vec<CodecInfo>,
    #[serde(default)]
    pub ram_decode: Vec<CodecInfo>,
    #[cfg(feature = "vram")]
    #[serde(default)]
    pub vram_encode: Vec<hwcodec::vram::FeatureContext>,
    #[cfg(feature = "vram")]
    #[serde(default)]
    pub vram_decode: Vec<hwcodec::vram::DecodeContext>,
}

// HwCodecConfig2 is used to store the config in json format,
// confy can't serde HwCodecConfig successfully if the non-first struct Vec is empty due to old toml version.
// struct T { a: Vec<A>, b: Vec<String>} will fail if b is empty, but struct T { a: Vec<String>, b: Vec<String>} is ok.
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
struct HwCodecConfig2 {
    #[serde(default)]
    pub config: String,
}

// Hosts retain IPC-based probing; clients independently probe before their first connection.
impl HwCodecConfig {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn set(config: String) {
        let config = serde_json::from_str(&config).unwrap_or_default();
        log::info!("set hwcodec config");
        log::debug!("{config:?}");
        #[cfg(any(windows, target_os = "macos"))]
        hbb_common::config::common_store(
            &HwCodecConfig2 {
                config: serde_json::to_string_pretty(&config).unwrap_or_default(),
            },
            "_hwcodec",
        );
        *CONFIG.lock().unwrap() = Some(config);
        *CONFIG_SET_BY_IPC.lock().unwrap() = true;
    }

    pub fn get() -> HwCodecConfig {
        #[cfg(any(windows, target_os = "macos"))]
        {
            let config = CONFIG.lock().unwrap().clone();
            match config {
                Some(c) => c,
                None => {
                    log::info!("try load cached hwcodec config");
                    let c = hbb_common::config::common_load::<HwCodecConfig2>("_hwcodec");
                    let c: HwCodecConfig = serde_json::from_str(&c.config).unwrap_or_default();
                    let new_signature = hwcodec::common::get_gpu_signature();
                    if c.signature == new_signature {
                        log::debug!("load cached hwcodec config: {c:?}");
                        *CONFIG.lock().unwrap() = Some(c.clone());
                        c
                    } else {
                        log::info!(
                            "gpu signature changed, {} -> {}",
                            c.signature,
                            new_signature
                        );
                        HwCodecConfig::default()
                    }
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            CONFIG.lock().unwrap().clone().unwrap_or_default()
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            HwCodecConfig::default()
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn get_set_value() -> Option<HwCodecConfig> {
        let set = CONFIG_SET_BY_IPC.lock().unwrap().clone();
        if set {
            CONFIG.lock().unwrap().clone()
        } else {
            None
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn already_set() -> bool {
        CONFIG_SET_BY_IPC.lock().unwrap().clone()
    }

    pub fn clear(vram: bool, encode: bool) {
        log::info!("clear hwcodec config, vram: {vram}, encode: {encode}");
        #[cfg(not(target_os = "android"))]
        {
            let mut c = CONFIG.lock().unwrap();
            if let Some(c) = c.as_mut() {
                if vram {
                    #[cfg(feature = "vram")]
                    if encode {
                        c.vram_encode = vec![];
                    } else {
                        c.vram_decode = vec![];
                    }
                } else {
                    if encode {
                        c.ram_encode = vec![];
                    } else {
                        c.ram_decode = vec![];
                    }
                }
            }
        }
        crate::codec::Encoder::update(crate::codec::EncodingUpdate::Check);
    }
}

pub fn check_available_hwcodec() -> String {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    hwcodec::common::setup_parent_death_signal();
    let ctx = EncodeContext {
        name: String::from(""),
        mc_name: None,
        width: 1280,
        height: 720,
        pixfmt: DEFAULT_PIXFMT,
        align: HW_STRIDE_ALIGN as _,
        kbs: 1000,
        fps: DEFAULT_FPS,
        gop: DEFAULT_GOP,
        quality: DEFAULT_HW_QUALITY,
        rc: RC_CBR,
        q: -1,
        thread_count: 4,
    };
    #[cfg(feature = "vram")]
    let vram = crate::vram::check_available_vram();
    #[cfg(not(feature = "vram"))]
    let vram_string = "".to_owned();
    let c = HwCodecConfig {
        // Texture interop failures must not hide usable RAM hardware encoders.
        #[cfg(feature = "vram")]
        ram_encode: Encoder::available_encoders(ctx, None),
        #[cfg(not(feature = "vram"))]
        ram_encode: Encoder::available_encoders(ctx, Some(vram_string)),
        ram_decode: Decoder::available_decoders(),
        #[cfg(feature = "vram")]
        vram_encode: vram.0,
        #[cfg(feature = "vram")]
        vram_decode: vram.1,
        signature: hwcodec::common::get_gpu_signature(),
    };
    log::debug!("{c:?}");
    serde_json::to_string(&c).unwrap_or_default()
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn start_check_process() {
    if !enable_hwcodec_option() || HwCodecConfig::already_set() {
        return;
    }
    use hbb_common::allow_err;
    use std::sync::Once;
    let f = || {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(_) = exe.file_name().to_owned() {
                let arg = "--check-hwcodec-config";
                if let Ok(mut child) = std::process::Command::new(exe).arg(arg).spawn() {
                    #[cfg(windows)]
                    hwcodec::common::child_exit_when_parent_exit(child.id());
                    // wait up to 30 seconds, it maybe slow on windows startup for poorly performing machines
                    for _ in 0..30 {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                        if let Ok(Some(_)) = child.try_wait() {
                            break;
                        }
                    }
                    allow_err!(child.kill());
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            log::info!("Check hwcodec config, exit with: {status}")
                        }
                        Ok(None) => {
                            log::info!(
                                "Check hwcodec config, status not ready yet, let's really wait"
                            );
                            let res = child.wait();
                            log::info!("Check hwcodec config, wait result: {res:?}");
                        }
                        Err(e) => {
                            log::error!("Check hwcodec config, error attempting to wait: {e}")
                        }
                    }
                }
            }
        };
    };
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(f);
    });
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod nv12_conversion_tests {
    use super::*;

    #[test]
    fn staged_nv12_keeps_pixels_strides_and_bounds_scratch() {
        for (width, height) in [
            (1usize, 1usize),
            (31, 31),
            (33, 33),
            (1921, 129),
            (1920, 1080),
        ] {
            let y_stride = width + 16;
            let uv_stride = width.div_ceil(2) * 2 + 32;
            let frame = DecodeFrame {
                pixfmt: AVPixelFormat::AV_PIX_FMT_NV12,
                width: width as i32,
                height: height as i32,
                data: vec![
                    (0..y_stride * height)
                        .map(|i| (i * 37 + i / y_stride) as u8)
                        .collect(),
                    (0..uv_stride * height.div_ceil(2))
                        .map(|i| (i * 19 + 71) as u8)
                        .collect(),
                ],
                linesize: vec![y_stride as i32, uv_stride as i32],
                key: false,
            };
            for format in [ImageFormat::ARGB, ImageFormat::ABGR] {
                let mut image = ImageRgb::new(format, 16);
                let mut scratch = Vec::new();
                HwRamDecoderImage { frame: &frame }
                    .to_fmt(&mut image, &mut scratch)
                    .unwrap();
                let stride = (width * 4 + 15) & !15;
                let mut expected = vec![0; stride * height];
                let reference = match format {
                    ImageFormat::ARGB => NV12ToARGB,
                    ImageFormat::ABGR => NV12ToABGR,
                    _ => unreachable!(),
                };
                assert_eq!(
                    unsafe {
                        reference(
                            frame.data[0].as_ptr(),
                            y_stride as i32,
                            frame.data[1].as_ptr(),
                            uv_stride as i32,
                            expected.as_mut_ptr(),
                            stride as i32,
                            width as i32,
                            height as i32,
                        )
                    },
                    0
                );
                assert_eq!((image.w, image.h), (width, height));
                assert_eq!(image.raw, expected);
                assert!(scratch.len() <= width * 64);
            }
            #[cfg(target_os = "linux")]
            {
                let mut image = ImageRgb::new(ImageFormat::NV12, 16);
                HwRamDecoderImage { frame: &frame }
                    .to_fmt(&mut image, &mut Vec::new())
                    .unwrap();
                let expected: Vec<_> = frame.data[0]
                    .chunks(y_stride)
                    .flat_map(|row| &row[..width])
                    .chain(
                        frame.data[1]
                            .chunks(uv_stride)
                            .flat_map(|row| &row[..width.div_ceil(2) * 2]),
                    )
                    .copied()
                    .collect();
                assert_eq!((image.w, image.h), (width, height));
                assert_eq!(image.raw, expected);
            }
        }
    }
}
