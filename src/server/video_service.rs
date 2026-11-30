// 24FPS (actually 23.976FPS) is what video professionals ages ago determined to be the
// slowest playback rate that still looks smooth enough to feel real.
// Our eyes can see a slight difference and even though 30FPS actually shows
// more information and is more realistic.
// 60FPS is commonly used in game, teamviewer 12 support this for video editing user.

// how to capture with mouse cursor:
// https://docs.microsoft.com/zh-cn/windows/win32/direct3ddxgi/desktop-dup-api?redirectedfrom=MSDN

// RECORD: The following Project has implemented audio capture, hardware codec and mouse cursor drawn.
// https://github.com/PHZ76/DesktopSharing

// dxgi memory leak issue
// https://stackoverflow.com/questions/47801238/memory-leak-in-creating-direct2d-device
// but per my test, it is more related to AcquireNextFrame,
// https://forums.developer.nvidia.com/t/dxgi-outputduplication-memory-leak-when-using-nv-but-not-amd-drivers/108582

// to-do:
// https://slhck.info/video/2017/03/01/rate-control.html

#[cfg(windows)]
mod encoder_retirement;

#[cfg(any(feature = "gpui-host", all(windows, feature = "vram"), test))]
mod frame_pacing;
#[cfg(all(feature = "gpui-host", debug_assertions))]
mod metrics;

use super::video_lifecycle::VideoRestart;
use super::{display_service::check_display_changed, service::ServiceTmpl, video_qos::VideoQoS, *};
use crate::privacy_mode::{get_privacy_mode_conn_id, INVALID_PRIVACY_MODE_CONN_ID};
#[cfg(windows)]
use crate::{
    platform::windows::is_process_consent_running,
    privacy_mode::{is_current_privacy_mode_impl, PRIVACY_MODE_IMPL_WIN_MAG},
    ui_interface::is_installed,
};
use hbb_common::anyhow::anyhow;
#[cfg(feature = "hwcodec")]
use scrap::hwcodec::{HwRamEncoder, HwRamEncoderConfig};
#[cfg(feature = "vram")]
use scrap::vram::{VRamEncoder, VRamEncoderConfig};
#[cfg(not(windows))]
use scrap::Capturer;
use scrap::{
    aom::AomEncoderConfig,
    codec::{Encoder, EncoderCfg},
    vpxcodec::{VpxEncoderConfig, VpxVideoCodecId},
    CodecFormat, Display, EncodeInput, EncodeYuvFormat, TraitCapturer, TraitPixelBuffer,
};
#[cfg(windows)]
use std::io::ErrorKind::ConnectionReset;
#[cfg(windows)]
use std::sync::Once;
use std::{
    collections::HashSet,
    io::ErrorKind::WouldBlock,
    ops::{Deref, DerefMut},
    sync::mpsc,
    time::{self, Duration, Instant},
};

pub const OPTION_REFRESH: &'static str = "refresh";
#[cfg(all(windows, feature = "gpui-host", feature = "vram", feature = "hwcodec"))]
pub(super) const OPTION_VRAM_RUNTIME_FAILED: &str = "vram-runtime-failed";

#[cfg(windows)]
const DXGI_RECOVERY_LIMIT: usize = 3;
#[cfg(windows)]
const DXGI_RECOVERY_WINDOW: Duration = Duration::from_secs(10);
#[cfg(windows)]
const DXGI_RECOVERY_FRAME_GRACE: Duration = Duration::from_secs(2);

#[cfg(windows)]
struct DxgiRecoveryState {
    attempts: usize,
    window_started: Option<Instant>,
    restart_pending: bool,
    fallback_pending: bool,
}

#[cfg(windows)]
impl DxgiRecoveryState {
    fn new() -> Self {
        Self {
            attempts: 0,
            window_started: None,
            restart_pending: false,
            fallback_pending: false,
        }
    }

    fn next_attempt(&mut self) -> Option<usize> {
        if self
            .window_started
            .map(|started| started.elapsed() > DXGI_RECOVERY_WINDOW)
            .unwrap_or(true)
        {
            self.attempts = 0;
            self.window_started = Some(Instant::now());
        }
        if self.attempts >= DXGI_RECOVERY_LIMIT {
            self.fallback_pending = true;
            return None;
        }
        self.attempts += 1;
        self.restart_pending = true;
        Some(self.attempts)
    }

    fn take_restart_pending(&mut self) -> bool {
        std::mem::take(&mut self.restart_pending)
    }

    fn take_fallback_pending(&mut self) -> bool {
        std::mem::take(&mut self.fallback_pending)
    }
}

type FrameFetchedNotifierSender = mpsc::Sender<(i32, Option<Instant>)>;
type FrameFetchedNotifierReceiver = Arc<Mutex<mpsc::Receiver<(i32, Option<Instant>)>>>;

lazy_static::lazy_static! {
    static ref FRAME_FETCHED_NOTIFIERS: Mutex<HashMap<usize, (FrameFetchedNotifierSender, FrameFetchedNotifierReceiver)>> = Mutex::new(HashMap::default());

    // display_idx -> set of conn id.
    // Used to record which connections need to be notified when
    // 1. A new frame is received from a web client.
    //   Because web client does not send the display index in message `VideoReceived`.
    // 2. The client is closing.
    static ref DISPLAY_CONN_IDS: Arc<Mutex<HashMap<usize, HashSet<i32>>>> = Default::default();
    pub static ref VIDEO_QOS: Arc<Mutex<VideoQoS>> = Default::default();
    pub static ref IS_UAC_RUNNING: Arc<Mutex<bool>> = Default::default();
    pub static ref IS_FOREGROUND_WINDOW_ELEVATED: Arc<Mutex<bool>> = Default::default();
    static ref SCREENSHOTS: Mutex<HashMap<(VideoSource, usize), Screenshot>> = Default::default();
}

struct Screenshot {
    sid: String,
    tx: Sender,
    restore_vram: bool,
}

#[inline]
pub fn notify_video_frame_fetched(display_idx: usize, conn_id: i32, frame_tm: Option<Instant>) {
    if let Some(notifier) = FRAME_FETCHED_NOTIFIERS.lock().unwrap().get(&display_idx) {
        notifier.0.send((conn_id, frame_tm)).ok();
    }
}

#[inline]
pub fn notify_video_frame_fetched_by_conn_id(conn_id: i32, frame_tm: Option<Instant>) {
    let vec_display_idx: Vec<usize> = {
        let display_conn_ids = DISPLAY_CONN_IDS.lock().unwrap();
        display_conn_ids
            .iter()
            .filter_map(|(display_idx, conn_ids)| {
                if conn_ids.contains(&conn_id) {
                    Some(*display_idx)
                } else {
                    None
                }
            })
            .collect()
    };
    let notifiers = FRAME_FETCHED_NOTIFIERS.lock().unwrap();
    for display_idx in vec_display_idx {
        if let Some(notifier) = notifiers.get(&display_idx) {
            notifier.0.send((conn_id, frame_tm)).ok();
        }
    }
}

struct VideoFrameController {
    display_idx: usize,
    cur: Instant,
    send_conn_ids: HashSet<i32>,
}

impl VideoFrameController {
    fn new(display_idx: usize) -> Self {
        Self {
            display_idx,
            cur: Instant::now(),
            send_conn_ids: HashSet::new(),
        }
    }

    fn reset(&mut self) {
        self.send_conn_ids.clear();
    }

    fn set_send(&mut self, tm: Instant, conn_ids: HashSet<i32>) {
        self.cur = tm;
        self.send_conn_ids = conn_ids;
        let mut displays = DISPLAY_CONN_IDS.lock().unwrap();
        if self.send_conn_ids.is_empty() {
            displays.remove(&self.display_idx);
        } else {
            displays.insert(self.display_idx, self.send_conn_ids.clone());
        }
    }

    fn try_wait_next(&mut self, fetched_conn_ids: &mut HashSet<i32>, timeout_millis: u64) {
        if self.send_conn_ids.is_empty() {
            return;
        }

        let timeout_dur = Duration::from_millis(timeout_millis as u64);
        let receiver = {
            match FRAME_FETCHED_NOTIFIERS
                .lock()
                .unwrap()
                .get(&self.display_idx)
            {
                Some(notifier) => notifier.1.clone(),
                None => {
                    return;
                }
            }
        };
        let receiver_guard = receiver.lock().unwrap();
        let first = match receiver_guard.recv_timeout(timeout_dur) {
            Ok(notification) => Some(notification),
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => None,
        };
        for (id, instant) in first.into_iter().chain(receiver_guard.try_iter()) {
            if let Some(tm) = instant {
                if tm < self.cur {
                    continue;
                }
                log::trace!("Channel recv latency: {}", tm.elapsed().as_secs_f32());
            }
            if self.send_conn_ids.contains(&id) {
                fetched_conn_ids.insert(id);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum VideoSource {
    Monitor,
}

impl VideoSource {
    pub fn service_name_prefix(&self) -> &'static str {
        match self {
            VideoSource::Monitor => "monitor",
        }
    }

    pub fn is_monitor(&self) -> bool {
        matches!(self, VideoSource::Monitor)
    }
}

#[derive(Clone)]
pub struct VideoService {
    sp: GenericService,
    idx: usize,
    source: VideoSource,
    #[cfg(windows)]
    dxgi_recovery_state: Arc<Mutex<DxgiRecoveryState>>,
}

impl Deref for VideoService {
    type Target = ServiceTmpl<ConnInner>;

    fn deref(&self) -> &Self::Target {
        &self.sp
    }
}

impl DerefMut for VideoService {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sp
    }
}

pub fn get_service_name(source: VideoSource, idx: usize) -> String {
    format!("{}{}", source.service_name_prefix(), idx)
}

pub fn new(source: VideoSource, idx: usize) -> GenericService {
    let _ = FRAME_FETCHED_NOTIFIERS
        .lock()
        .unwrap()
        .entry(idx)
        .or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            (tx, Arc::new(Mutex::new(rx)))
        });
    let vs = VideoService {
        sp: GenericService::new(get_service_name(source, idx), true),
        idx,
        source,
        #[cfg(windows)]
        dxgi_recovery_state: Arc::new(Mutex::new(DxgiRecoveryState::new())),
    };
    GenericService::run(&vs, run);
    vs.sp
}

// Capturer object is expensive, avoiding to create it frequently.
fn create_capturer(
    privacy_mode_id: i32,
    display: Display,
    _current: usize,
    _portable_service_running: bool,
) -> ResultType<Box<dyn TraitCapturer>> {
    #[cfg(not(windows))]
    let c: Option<Box<dyn TraitCapturer>> = None;
    #[cfg(windows)]
    let mut c: Option<Box<dyn TraitCapturer>> = None;
    if privacy_mode_id > 0 {
        #[cfg(windows)]
        {
            // Windows Mode 1 can cover every local monitor with overlay windows,
            // but the legacy magnifier capture backend is still single-monitor
            // constrained. Keep display-switch gating aligned with that backend
            // limit, not just the overlay coverage.
            if let Some(c1) = crate::privacy_mode::win_mag::create_capturer(
                privacy_mode_id,
                display.origin(),
                display.width(),
                display.height(),
            )? {
                c = Some(Box::new(c1));
            }
        }
    }

    match c {
        Some(c1) => return Ok(c1),
        None => {
            #[cfg(windows)]
            {
                log::debug!("Create capturer dxgi|gdi");
                return crate::portable_service::client::create_capturer(
                    _current,
                    display,
                    _portable_service_running,
                );
            }
            #[cfg(not(windows))]
            {
                log::debug!("Create capturer from scrap");
                return Ok(Box::new(
                    Capturer::new(display).with_context(|| "Failed to create capturer")?,
                ));
            }
        }
    };
}

// This function works on privacy mode. Windows only for now.
pub fn test_create_capturer(
    privacy_mode_id: i32,
    display_idx: usize,
    timeout_millis: u64,
) -> String {
    let test_begin = Instant::now();
    loop {
        let err = match Display::all() {
            Ok(mut displays) => {
                if displays.len() <= display_idx {
                    anyhow!(
                        "Failed to get display {}, the displays' count is {}",
                        display_idx,
                        displays.len()
                    )
                } else {
                    let display = displays.remove(display_idx);
                    match create_capturer(privacy_mode_id, display, display_idx, false) {
                        Ok(_) => return "".to_owned(),
                        Err(e) => e,
                    }
                }
            }
            Err(e) => e.into(),
        };
        if test_begin.elapsed().as_millis() >= timeout_millis as _ {
            return err.to_string();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

// Note: This function is extremely expensive, do not call it frequently.
#[cfg(windows)]
fn check_uac_switch(privacy_mode_id: i32, capturer_privacy_mode_id: i32) -> ResultType<()> {
    if capturer_privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
        && is_current_privacy_mode_impl(PRIVACY_MODE_IMPL_WIN_MAG)
    {
        if !is_installed() {
            if privacy_mode_id != capturer_privacy_mode_id {
                if !is_process_consent_running()? {
                    bail!("consent.exe is not running");
                }
            }
            if is_process_consent_running()? {
                bail!("consent.exe is running");
            }
        }
    }
    Ok(())
}

pub(super) struct CapturerInfo {
    pub origin: (i32, i32),
    pub width: usize,
    pub height: usize,
    pub ndisplay: usize,
    pub current: usize,
    #[cfg(target_os = "macos")]
    display_name: String,
    pub privacy_mode_id: i32,
    pub _capturer_privacy_mode_id: i32,
    pub capturer: Box<dyn TraitCapturer>,
}

impl Deref for CapturerInfo {
    type Target = Box<dyn TraitCapturer>;

    fn deref(&self) -> &Self::Target {
        &self.capturer
    }
}

impl DerefMut for CapturerInfo {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.capturer
    }
}

#[cfg(target_os = "linux")]
fn get_capturer_monitor(
    current: usize,
    _portable_service_running: bool,
) -> ResultType<CapturerInfo> {
    super::wayland::get_capturer_for_display(current)
}

#[cfg(not(target_os = "linux"))]
fn get_capturer_monitor(
    current: usize,
    portable_service_running: bool,
) -> ResultType<CapturerInfo> {
    let mut displays = Display::all()?;
    let ndisplay = displays.len();
    if ndisplay <= current {
        bail!(
            "Failed to get display {}, displays len: {}",
            current,
            ndisplay
        );
    }

    let display = displays.remove(current);

    let (origin, width, height) = (display.origin(), display.width(), display.height());
    let name = display.name();
    log::debug!(
        "#displays={}, current={}, origin: {:?}, width={}, height={}, cpus={}/{}, name:{}",
        ndisplay,
        current,
        &origin,
        width,
        height,
        num_cpus::get_physical(),
        num_cpus::get(),
        &name,
    );

    let privacy_mode_id = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    #[cfg(not(windows))]
    let capturer_privacy_mode_id = privacy_mode_id;
    #[cfg(windows)]
    let mut capturer_privacy_mode_id = privacy_mode_id;
    #[cfg(windows)]
    {
        if capturer_privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
            && is_current_privacy_mode_impl(PRIVACY_MODE_IMPL_WIN_MAG)
        {
            if !is_installed() {
                if is_process_consent_running()? {
                    capturer_privacy_mode_id = INVALID_PRIVACY_MODE_CONN_ID;
                }
            }
        }
    }
    log::debug!(
        "Try create capturer with capturer privacy mode id {}",
        capturer_privacy_mode_id,
    );

    if privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID {
        if privacy_mode_id != capturer_privacy_mode_id {
            log::info!("In privacy mode, but show UAC prompt window for now");
        } else {
            log::info!("In privacy mode, the peer side cannot watch the screen");
        }
    }
    let capturer = create_capturer(
        capturer_privacy_mode_id,
        display,
        current,
        portable_service_running,
    )?;
    Ok(CapturerInfo {
        origin,
        width,
        height,
        ndisplay,
        current,
        #[cfg(target_os = "macos")]
        display_name: name,
        privacy_mode_id,
        _capturer_privacy_mode_id: capturer_privacy_mode_id,
        capturer,
    })
}

fn get_capturer(
    source: VideoSource,
    current: usize,
    portable_service_running: bool,
) -> ResultType<CapturerInfo> {
    match source {
        VideoSource::Monitor => get_capturer_monitor(current, portable_service_running),
    }
}

fn run(vs: VideoService) -> ResultType<()> {
    // Registered first so the acknowledgement follows every encoder/capturer destructor.
    #[cfg(windows)]
    let _capture_lifetime =
        capture_lifecycle::begin_capture().map_err(hbb_common::anyhow::Error::msg)?;
    let raii = Raii::new(vs.idx, vs.sp.name());
    #[cfg(not(windows))]
    let mut raii = raii;
    #[cfg(target_os = "linux")]
    let _capture_lifetime = {
        let capture = super::wayland::begin_capture();
        super::wayland::ensure_inited()?;
        capture
    };

    #[cfg(windows)]
    let last_portable_service_running = crate::portable_service::client::running();
    #[cfg(not(windows))]
    let last_portable_service_running = false;

    let display_idx = vs.idx;
    #[cfg(windows)]
    let dxgi_recovery_state = vs.dxgi_recovery_state.clone();
    let sp = vs.sp.clone();
    let mut c = get_capturer(vs.source, display_idx, last_portable_service_running)?;
    #[cfg(windows)]
    // ACCESS_LOST marks the next successful capturer creation as a recovery. This timestamp is
    // consumed once and temporarily holds off the normal WouldBlock-to-GDI fallback, giving the
    // replacement DXGI capturer time to produce its first frame. Normal startup is unaffected.
    let dxgi_recovery_started = dxgi_recovery_state
        .lock()
        .unwrap()
        .take_restart_pending()
        .then(Instant::now);
    #[cfg(windows)]
    if dxgi_recovery_state.lock().unwrap().take_fallback_pending() {
        if !c.is_gdi() && !c.set_gdi() {
            bail!("DXGI recovery exhausted and GDI capture could not be started");
        }
        log::info!("dxgi recovery exhausted, fall back to gdi");
    }
    #[cfg(windows)]
    if !scrap::codec::enable_directx_capture() && !c.is_gdi() && c.set_gdi() {
        log::info!("disable dxgi with option, fall back to gdi");
    }
    #[cfg(all(windows, feature = "gpui-host"))]
    let _capture_scheduling = if vs.source.is_monitor() && !c.is_gdi() {
        crate::platform::windows::capture_thread::CaptureThreadScheduling::register()
    } else {
        None
    };
    #[cfg(windows)]
    let mut capture_owner = encoder_retirement::CaptureOwner::new(c, raii, _capture_lifetime);
    #[cfg(windows)]
    let (mut c, mut raii, retirement_failed) = capture_owner.parts();
    let mut cached = CaptureFrameCache::default();
    loop {
        let result = run_encoder(
            &vs,
            &sp,
            &mut c,
            &mut raii,
            &mut cached,
            last_portable_service_running,
            #[cfg(windows)]
            dxgi_recovery_started,
            #[cfg(windows)]
            &dxgi_recovery_state,
            #[cfg(windows)]
            retirement_failed,
        );
        #[cfg(windows)]
        if retirement_failed.get() {
            return Err(anyhow!(
                "GPU retirement failed; capture and virtual displays were preserved; restart Host"
            ));
        }
        if let Err(error) = &result {
            if let Some(reason) = error.downcast_ref::<VideoRestart>() {
                if reason.reuse_capture() {
                    // DXGI desktop surfaces are invalid after ReleaseFrame; only owned YUV is replayable.
                    if cached.texture {
                        return Err(VideoRestart::CaptureBackendChanged.into());
                    }
                    log::debug!("Reconfigure encoder while retaining capture: {reason:?}");
                    continue;
                }
            }
        }
        return result;
    }
}

#[derive(Default)]
struct CaptureFrameCache {
    yuv: Vec<u8>,
    format: Option<EncodeYuvFormat>,
    valid: bool,
    texture: bool,
}

fn same_yuv_layout(left: &EncodeYuvFormat, right: &EncodeYuvFormat) -> bool {
    left.pixfmt == right.pixfmt
        && left.w == right.w
        && left.h == right.h
        && left.stride == right.stride
        && left.u == right.u
        && left.v == right.v
}

fn run_encoder(
    vs: &VideoService,
    sp: &GenericService,
    c: &mut CapturerInfo,
    raii: &mut Raii,
    cached: &mut CaptureFrameCache,
    last_portable_service_running: bool,
    #[cfg(windows)] dxgi_recovery_started: Option<Instant>,
    #[cfg(windows)] dxgi_recovery_state: &Arc<Mutex<DxgiRecoveryState>>,
    #[cfg(windows)] retirement_failed: &std::cell::Cell<bool>,
) -> ResultType<()> {
    let display_idx = vs.idx;
    #[cfg(feature = "gpui-host")]
    let subscriber_ids = sp.subscriber_ids();
    let mut video_qos = VIDEO_QOS.lock().unwrap();
    #[cfg(feature = "gpui-host")]
    let mut spf = Duration::from_secs_f32(
        1. / video_qos.frame_rates_for_connections(&subscriber_ids).0 as f32,
    );
    #[cfg(not(feature = "gpui-host"))]
    let mut spf = video_qos.spf();
    let mut quality = video_qos.ratio();
    drop(video_qos);
    let requested_codec = Encoder::negotiated_codec();
    let (encoder, encoder_cfg, codec_format, use_i444) =
        match setup_encoder(&c, sp, quality, last_portable_service_running) {
            Ok(result) => result,
            Err(err) => {
                if !allow_software_encoder_fallback(requested_codec) {
                    return Err(anyhow!(
                        "Failed to initialize {requested_codec:?} hardware encoder: {err:#}"
                    ));
                }
                log::error!("Failed to create encoder: {err:?}, fallback to VP9");
                Encoder::set_fallback(&EncoderCfg::VPX(VpxEncoderConfig {
                    width: c.width as _,
                    height: c.height as _,
                    quality,
                    codec: VpxVideoCodecId::VP9,
                    keyframe_interval: None,
                }));
                setup_encoder(&c, sp, quality, last_portable_service_running)?
            }
        };
    #[cfg(not(windows))]
    let mut encoder = encoder;
    #[cfg(windows)]
    let capture_device = if c.is_gdi() {
        Some(std::ptr::null_mut())
    } else {
        #[cfg(feature = "vram")]
        {
            let device = c.device().device;
            (!device.is_null()).then_some(device)
        }
        #[cfg(not(feature = "vram"))]
        {
            None
        }
    };
    #[cfg(windows)]
    let mut encoder_owner =
        encoder_retirement::EncoderOwner::new(encoder, c, capture_device, retirement_failed);
    #[cfg(windows)]
    let (mut encoder, c) = encoder_owner.parts();
    #[cfg(feature = "gpui-host")]
    let (metric_backend, metric_driver) = match &encoder_cfg {
        EncoderCfg::VPX(_) => (1, 0),
        EncoderCfg::AOM(_) => (2, 0),
        #[cfg(feature = "hwcodec")]
        EncoderCfg::HWRAM(config) => (
            3,
            match config.name.as_str() {
                "h264_nvenc" | "hevc_nvenc" => 1,
                "h264_amf" | "hevc_amf" => 2,
                "h264_qsv" | "hevc_qsv" => 3,
                "h264_vaapi" | "hevc_vaapi" => 5,
                "h264_videotoolbox" | "hevc_videotoolbox" => 6,
                _ => 0,
            },
        ),
        #[cfg(feature = "vram")]
        EncoderCfg::VRAM(config) => (4, config.feature.driver.clone() as u8 + 1),
    };
    #[cfg(feature = "vram")]
    c.set_output_texture(encoder.input_texture());
    #[cfg(target_os = "android")]
    if vs.source.is_monitor() {
        if let Err(e) = check_change_scale(encoder.is_hardware()) {
            try_broadcast_display_changed(&sp, display_idx, &c, true).ok();
            bail!(e);
        }
    }
    let bitrate_limit = {
        let qos = VIDEO_QOS.lock().unwrap();
        #[cfg(feature = "gpui-host")]
        let limit = qos.bitrate_limit_for_connections(&subscriber_ids);
        #[cfg(not(feature = "gpui-host"))]
        let limit = qos.bitrate_limit();
        limit
    };
    apply_bitrate_limit(&mut encoder, sp, bitrate_limit)?;
    {
        let name = sp.name();
        let mut qos = VIDEO_QOS.lock().unwrap();
        qos.store_display_bitrate(&name, encoder.bitrate());
        qos.set_support_changing_quality(&name, encoder.support_changing_quality());
    }
    log::info!("initial quality: {quality:?}");

    if sp.is_option_true(OPTION_REFRESH) {
        sp.set_option_bool(OPTION_REFRESH, false);
    }

    let mut frame_controller = VideoFrameController::new(display_idx);

    let start = time::Instant::now();
    let mut last_check_displays = time::Instant::now();
    #[cfg(windows)]
    let mut try_gdi = 1;
    #[cfg(windows)]
    log::info!("gdi: {}", c.is_gdi());
    #[cfg(windows)]
    start_uac_elevation_check();

    let yuv_format = encoder.yuvfmt();
    if cached
        .format
        .as_ref()
        .is_some_and(|format| !same_yuv_layout(format, &yuv_format))
    {
        return Err(VideoRestart::CaptureBackendChanged.into());
    }
    #[cfg(feature = "vram")]
    if encoder.input_texture() && cached.valid {
        return Err(VideoRestart::CaptureBackendChanged.into());
    }
    let mut replay_cached = cached.valid;
    let mut mid_data = Vec::new();
    let mut repeat_encode_counter = 0;
    let repeat_encode_max = 10;
    let mut encode_fail_counter = 0;
    let mut first_frame = true;
    // Set once the encoder emits its first packet; until then it may legitimately return nothing.
    let mut encoder_warmed_up = false;
    let (mut second_instant, mut send_counter) = (Instant::now(), 0);
    #[cfg(all(feature = "gpui-host", feature = "udp-media"))]
    let mut rejected_transport_limit = None;
    #[cfg(all(feature = "gpui-host", debug_assertions))]
    let mut stages = metrics::Metrics::new(Instant::now());
    let sp_name = sp.name();
    #[cfg(all(windows, feature = "vram"))]
    let vram_failure = |error| {
        handle_vram_runtime_failure(sp, matches!(&encoder_cfg, EncoderCfg::VRAM(_)), error)
    };
    #[cfg(feature = "gpui-host")]
    let mut frame_pacer = frame_pacing::FramePacer::new();

    while sp.ok() {
        #[cfg(feature = "gpui-host")]
        let iteration_started = Instant::now();
        #[cfg(windows)]
        if capture_lifecycle::change_pending() {
            // The service restarts after the topology operation releases its idle guard.
            return Ok(());
        }
        // A static desktop still needs a fresh reference frame for newly joined viewers.
        sp.snapshot(|subscribers| {
            if subscribers.has_subscribes() {
                bail!(VideoRestart::NewSubscriber);
            }
            Ok(())
        })?;
        #[cfg(windows)]
        check_uac_switch(c.privacy_mode_id, c._capturer_privacy_mode_id)?;
        check_qos(
            &mut encoder,
            &mut quality,
            &mut spf,
            &mut send_counter,
            &mut second_instant,
            &sp_name,
            sp,
            #[cfg(all(feature = "gpui-host", feature = "udp-media"))]
            &mut rejected_transport_limit,
        )?;
        #[cfg(all(feature = "gpui-host", debug_assertions))]
        if let Some(sample) = stages.sample(Instant::now(), spf) {
            #[cfg(windows)]
            let sample = sample.with_capture_gdi(c.is_gdi());
            let sample = sample.with_encoder(metric_backend, metric_driver, encoder.bitrate());
            log::info!(target: "xscc::host_video_metrics", "host_video_pipeline {sample}");
        }
        // On macOS, a refresh here would destroy a hardware encoder that has been fed a frame but
        // not yet produced its first packet, restarting the warm-up forever. Defer until it has;
        // one that never does is still switched away from by max_fail_times in handle_one_frame.
        if sp.is_option_true(OPTION_REFRESH)
            && refresh_allowed(first_frame, encoder_warmed_up, encoder.latency_free())
        {
            #[cfg(all(windows, feature = "gpui-host", feature = "vram"))]
            let keyframe_requested = encoder.request_keyframe().map_err(vram_failure)?;
            #[cfg(not(all(windows, feature = "gpui-host", feature = "vram")))]
            let keyframe_requested = false;
            if keyframe_requested {
                // Keep capture, codec, texture pool and stream epoch. The owner
                // thread will also replay its owned input if the desktop is idle.
                sp.set_option_bool(OPTION_REFRESH, false);
                log::info!("video_keyframe_request supported=true");
            } else {
                if vs.source.is_monitor() {
                    let _ = try_broadcast_display_changed(&sp, display_idx, &c, true);
                }
                log::info!("switch to refresh");
                bail!(VideoRestart::Refresh);
            }
        }
        if codec_format != Encoder::negotiated_codec() {
            log::info!(
                "switch due to codec changed, {:?} -> {:?}",
                codec_format,
                Encoder::negotiated_codec()
            );
            bail!(VideoRestart::CodecChanged);
        }
        #[cfg(windows)]
        if last_portable_service_running != crate::portable_service::client::running() {
            log::info!("switch due to portable service running changed");
            bail!(VideoRestart::PortableChanged);
        }
        if Encoder::use_i444(&encoder_cfg) != use_i444 {
            log::info!("switch due to i444 changed");
            bail!(VideoRestart::ChromaChanged);
        }
        #[cfg(all(windows, feature = "vram"))]
        if c.is_gdi() && encoder.input_texture() {
            log::info!("changed to gdi when using vram");
            VRamEncoder::set_fallback_gdi(sp.name(), true);
            *cached = CaptureFrameCache::default();
            bail!(VideoRestart::EncoderReconfiguration);
        }
        if vs.source.is_monitor() {
            check_privacy_mode_changed(&sp, display_idx, &c)?;
        }
        #[cfg(windows)]
        {
            if crate::platform::windows::desktop_changed()
                && !crate::portable_service::client::running()
            {
                bail!(VideoRestart::DesktopChanged);
            }
        }
        let now = time::Instant::now();
        #[cfg(all(feature = "gpui-host", debug_assertions))]
        stages.preflight(now.saturating_duration_since(iteration_started));
        #[cfg(feature = "gpui-host")]
        let pacing_start = iteration_started;
        #[cfg(not(feature = "gpui-host"))]
        let pacing_start = now;
        if vs.source.is_monitor() && last_check_displays.elapsed().as_millis() > 1000 {
            last_check_displays = now;
            // This check may be redundant, but it is better to be safe.
            // The previous check in `sp.is_option_true(OPTION_REFRESH)` block may be enough.
            try_broadcast_display_changed(&sp, display_idx, &c, false)?;
        }

        frame_controller.reset();

        let time = now - start;
        let ms = (time.as_secs() * 1000 + time.subsec_millis() as u64) as i64;
        let res = if replay_cached {
            replay_cached = false;
            #[cfg(all(feature = "gpui-host", debug_assertions))]
            let encode_started = Instant::now();
            let ids = handle_one_frame(
                display_idx,
                &sp,
                EncodeInput::YUV(&cached.yuv),
                ms,
                &mut encoder,
                &mut encode_fail_counter,
                &mut first_frame,
                &mut encoder_warmed_up,
                #[cfg(all(feature = "gpui-host", debug_assertions))]
                &mut stages,
            )?;
            #[cfg(all(feature = "gpui-host", debug_assertions))]
            stages.encoded(encode_started.elapsed(), metrics::EncodeKind::Replay);
            frame_controller.set_send(now, ids);
            send_counter += 1;
            Ok(())
        } else {
            #[cfg(all(windows, feature = "gpui-host", feature = "vram"))]
            let input_ready = encoder.input_ready().map_err(vram_failure)?;
            #[cfg(all(feature = "gpui-host", debug_assertions))]
            let capture_started = Instant::now();
            #[cfg(all(windows, feature = "gpui-host", feature = "vram"))]
            let captured = if input_ready {
                c.frame(spf)
            } else {
                #[cfg(debug_assertions)]
                stages.encoder_backpressure();
                Err(WouldBlock.into())
            };
            #[cfg(not(all(windows, feature = "gpui-host", feature = "vram")))]
            let captured = c.frame(spf);
            #[cfg(all(feature = "gpui-host", debug_assertions, not(all(windows, feature = "vram"))))]
            let input_ready = true;
            #[cfg(all(feature = "gpui-host", debug_assertions))]
            if input_ready {
                stages.captured(
                    capture_started.elapsed(),
                    match &captured {
                        Ok(frame) if frame.valid() => metrics::CaptureState::Ready,
                        Ok(_) => metrics::CaptureState::Empty,
                        Err(error) if error.kind() == WouldBlock => metrics::CaptureState::WouldBlock,
                        Err(_) => metrics::CaptureState::Failed,
                    },
                );
            }
            match captured {
                Ok(frame) => {
                    repeat_encode_counter = 0;
                    if frame.valid() {
                        let screenshot_key = (vs.source, display_idx);
                        let screenshot = SCREENSHOTS.lock().unwrap().remove(&screenshot_key);
                        if let Some(mut screenshot) = screenshot {
                            let restore_vram = screenshot.restore_vram;
                            let (msg, w, h, data) = match &frame {
                                scrap::Frame::PixelBuffer(f) => match get_rgba_from_pixelbuf(f) {
                                    Ok(rgba) => ("".to_owned(), f.width(), f.height(), rgba),
                                    Err(e) => {
                                        let serr = e.to_string();
                                        log::error!(
                                            "Failed to convert the pix format into rgba, {}",
                                            &serr
                                        );
                                        (format!("Convert pixfmt: {}", serr), 0, 0, vec![])
                                    }
                                },
                                scrap::Frame::Texture(_) => {
                                    if restore_vram {
                                        // Already set one time, just ignore to break infinite loop.
                                        // Though it's unreachable, this branch is kept to avoid infinite loop.
                                        (
                                            "Please change codec and try again.".to_owned(),
                                            0,
                                            0,
                                            vec![],
                                        )
                                    } else {
                                        #[cfg(all(windows, feature = "vram"))]
                                        VRamEncoder::set_not_use(sp.name(), true);
                                        screenshot.restore_vram = true;
                                        SCREENSHOTS
                                            .lock()
                                            .unwrap()
                                            .insert(screenshot_key, screenshot);
                                        raii.try_vram = false;
                                        bail!(VideoRestart::Screenshot);
                                    }
                                }
                            };
                            std::thread::spawn(move || {
                                handle_screenshot(screenshot, msg, w, h, data);
                            });
                            if restore_vram {
                                bail!(VideoRestart::Screenshot);
                            }
                        }

                        cached.texture = matches!(frame, scrap::Frame::Texture(_));
                        if cached.texture {
                            cached.format = None;
                        } else {
                            cached.format.get_or_insert_with(|| yuv_format.clone());
                        }
                        #[cfg(all(feature = "gpui-host", debug_assertions))]
                        let convert_started = Instant::now();
                        let frame = frame.to(&yuv_format, &mut cached.yuv, &mut mid_data)?;
                        #[cfg(all(feature = "gpui-host", debug_assertions))]
                        stages.converted(convert_started.elapsed());
                        cached.valid = !cached.texture;
                        #[cfg(all(feature = "gpui-host", debug_assertions))]
                        let encode_started = Instant::now();
                        let send_conn_ids = handle_one_frame(
                            display_idx,
                            &sp,
                            frame,
                            ms,
                            &mut encoder,
                            &mut encode_fail_counter,
                            &mut first_frame,
                            &mut encoder_warmed_up,
                            #[cfg(all(feature = "gpui-host", debug_assertions))]
                            &mut stages,
                        )?;
                        #[cfg(all(feature = "gpui-host", debug_assertions))]
                        stages.encoded(encode_started.elapsed(), metrics::EncodeKind::Fresh);
                        frame_controller.set_send(now, send_conn_ids);
                        send_counter += 1;
                    }
                    #[cfg(windows)]
                    {
                        #[cfg(feature = "vram")]
                        if try_gdi > 0 && !c.is_gdi() {
                            VRamEncoder::set_fallback_gdi(sp.name(), false);
                        }
                        try_gdi = 0;
                    }
                    Ok(())
                }
                Err(err) => Err(err),
            }
        };

        #[cfg(all(windows, feature = "vram"))]
        let capture_would_block = matches!(&res, Err(error) if error.kind() == WouldBlock);

        match res {
            Err(ref e) if e.kind() == WouldBlock => {
                #[cfg(all(windows, feature = "vram"))]
                let pending_frame = match encoder.replay_keyframe(ms).map_err(vram_failure)? {
                    Some(frame) => Some(frame),
                    None => encoder.poll_video_frame().map_err(vram_failure)?,
                };
                #[cfg(all(windows, feature = "vram"))]
                if let Some(mut frame) = pending_frame {
                    frame.display = display_idx as _;
                    #[cfg(all(feature = "gpui-host", debug_assertions))]
                    let encoded_frames = crate::common::video_frame_count(&frame);
                    let mut message = Message::new();
                    message.set_video_frame(frame);
                    #[cfg(all(feature = "gpui-host", debug_assertions))]
                    let enqueue_started = Instant::now();
                    let ids = sp.send_video_frame(message);
                    #[cfg(all(feature = "gpui-host", debug_assertions))]
                    stages.enqueue_time(enqueue_started.elapsed(), encoded_frames);
                    frame_controller.set_send(now, ids);
                    encoder_warmed_up = true;
                    send_counter += 1;
                }
                #[cfg(windows)]
                // WouldBlock includes a static desktop, mode-switch settling and encoder backpressure.
                // None proves a DXGI failure; GPUI recovers from actual capture errors below.
                if !cfg!(feature = "gpui-host")
                    && dxgi_recovery_started
                        .map(|started| started.elapsed() >= DXGI_RECOVERY_FRAME_GRACE)
                        .unwrap_or(true)
                {
                    if try_gdi > 0 && !c.is_gdi() {
                        if try_gdi > 3 {
                            if c.set_gdi() {
                                log::info!("No image, fall back to gdi");
                            }
                            try_gdi = 0;
                        } else {
                            try_gdi += 1;
                        }
                    }
                }
                if !encoder.latency_free() && !cached.texture && !cached.yuv.is_empty() {
                    // yun.len() > 0 means the frame is not texture.
                    if repeat_encode_counter < repeat_encode_max {
                        repeat_encode_counter += 1;
                        #[cfg(all(feature = "gpui-host", debug_assertions))]
                        let encode_started = Instant::now();
                        let send_conn_ids = handle_one_frame(
                            display_idx,
                            &sp,
                            EncodeInput::YUV(&cached.yuv),
                            ms,
                            &mut encoder,
                            &mut encode_fail_counter,
                            &mut first_frame,
                            &mut encoder_warmed_up,
                            #[cfg(all(feature = "gpui-host", debug_assertions))]
                            &mut stages,
                        )?;
                        #[cfg(all(feature = "gpui-host", debug_assertions))]
                        stages.encoded(encode_started.elapsed(), metrics::EncodeKind::Repeat);
                        frame_controller.set_send(now, send_conn_ids);
                        send_counter += 1;
                    }
                }
            }
            Err(err) => {
                #[cfg(windows)]
                // The display-change check can restart capture before error handling below.
                let recovery_attempt = if !c.is_gdi() && err.kind() == ConnectionReset {
                    dxgi_recovery_state.lock().unwrap().next_attempt()
                } else {
                    None
                };
                // This check may be redundant, but it is better to be safe.
                // The previous check in `sp.is_option_true(OPTION_REFRESH)` block may be enough.
                if vs.source.is_monitor() {
                    try_broadcast_display_changed(&sp, display_idx, &c, true)?;
                }

                #[cfg(windows)]
                if !c.is_gdi() {
                    if err.kind() == ConnectionReset {
                        if let Some(attempt) = recovery_attempt {
                            log::debug!(
                                "dxgi access lost, restart capture: attempt {attempt}, error: {err:?}"
                            );
                            bail!(VideoRestart::CaptureLost);
                        }
                        dxgi_recovery_state.lock().unwrap().take_fallback_pending();
                    }
                    if c.set_gdi() {
                        log::info!("capture error, fall back to gdi: {err:?}");
                        continue;
                    }
                }
                return Err(err.into());
            }
            _ => {}
        }

        let mut fetched_conn_ids = HashSet::new();
        let timeout_millis = 3_000u64;
        let wait_begin = Instant::now();
        while fetched_conn_ids.len() < frame_controller.send_conn_ids.len()
            && wait_begin.elapsed().as_millis() < timeout_millis as _
        {
            #[cfg(windows)]
            if !sp.ok() || capture_lifecycle::change_pending() {
                break;
            }
            if vs.source.is_monitor() {
                check_privacy_mode_changed(&sp, display_idx, &c)?;
            }
            frame_controller.try_wait_next(&mut fetched_conn_ids, 300);
        }
        DISPLAY_CONN_IDS.lock().unwrap().remove(&display_idx);
        #[cfg(all(feature = "gpui-host", debug_assertions))]
        stages.handoff(wait_begin.elapsed());

        #[cfg(all(windows, feature = "vram"))]
        // Cursor-only updates carry no encodable image and must not spend a requested image frame slot.
        if try_gdi == 0
            && !frame_pacing::should_pace_capture(spf, encoder.input_texture(), capture_would_block)
            && encoder.input_ready().map_err(vram_failure)?
        {
            continue;
        }

        let elapsed = pacing_start.elapsed();
        // may need to enable frame(timeout)
        log::trace!("{:?} {:?}", time::Instant::now(), elapsed);
        #[cfg(all(feature = "gpui-host", debug_assertions))]
        let pacing_wait_started = Instant::now();
        #[cfg(feature = "gpui-host")]
        frame_pacer.wait_until(pacing_start, spf);
        #[cfg(not(feature = "gpui-host"))]
        if elapsed < spf {
            std::thread::sleep(spf - elapsed);
        }
        #[cfg(all(feature = "gpui-host", debug_assertions))]
        stages.paced(pacing_wait_started.elapsed());
    }

    Ok(())
}

struct Raii {
    display_idx: usize,
    name: String,
    try_vram: bool,
}

impl Raii {
    fn new(display_idx: usize, name: String) -> Self {
        log::info!("new video service: {}", name);
        VIDEO_QOS.lock().unwrap().new_display(name.clone());
        Raii {
            display_idx,
            name,
            try_vram: true,
        }
    }
}

impl Drop for Raii {
    fn drop(&mut self) {
        log::info!("stop video service: {}", self.name);
        #[cfg(all(windows, feature = "vram"))]
        VRamEncoder::set_fallback_gdi(self.name.clone(), false);
        #[cfg(feature = "vram")]
        if self.try_vram {
            VRamEncoder::set_not_use(self.name.clone(), false);
        }
        #[cfg(feature = "vram")]
        Encoder::update(scrap::codec::EncodingUpdate::Check);
        VIDEO_QOS.lock().unwrap().remove_display(&self.name);
        DISPLAY_CONN_IDS.lock().unwrap().remove(&self.display_idx);
    }
}

#[cfg(all(windows, feature = "vram"))]
fn handle_vram_runtime_failure(
    _service: &GenericService,
    _vram: bool,
    error: hbb_common::anyhow::Error,
) -> hbb_common::anyhow::Error {
    #[cfg(all(feature = "gpui-host", feature = "hwcodec"))]
    if _vram {
        _service.set_option_bool(OPTION_VRAM_RUNTIME_FAILED, true);
        hbb_common::throttled_log!(
            Duration::from_secs(5), warn,
            "video_encoder_runtime_fallback display={} error={error:#}",
            _service.name()
        );
        return VideoRestart::CaptureBackendChanged.into();
    }
    error
}

fn setup_encoder(
    c: &CapturerInfo,
    service: &GenericService,
    quality: f32,
    last_portable_service_running: bool,
) -> ResultType<(Encoder, EncoderCfg, CodecFormat, bool)> {
    let name = service.name();
    let encoder_cfg =
        get_encoder_config(&c, name.to_string(), quality, last_portable_service_running)?;
    #[cfg(all(windows, feature = "gpui-host", feature = "vram", feature = "hwcodec"))]
    let encoder_cfg = match encoder_cfg {
        EncoderCfg::VRAM(config) if service.is_option_true(OPTION_VRAM_RUNTIME_FAILED) => {
            config.ram_fallback()?
        }
        config => config,
    };
    let use_i444 = Encoder::use_i444(&encoder_cfg);
    #[cfg(feature = "gpui-host")]
    let requested_fps = {
        let ids = service.subscriber_ids();
        VIDEO_QOS.lock().unwrap().frame_rates_for_connections(&ids).1
    };
    #[cfg(not(feature = "gpui-host"))]
    let requested_fps = VIDEO_QOS.lock().unwrap().streaming_encoder_fps();
    #[cfg(all(windows, feature = "vram", feature = "hwcodec"))]
    if matches!(&encoder_cfg, EncoderCfg::VRAM(_)) {
        return setup_vram_encoder_with_ram_fallback(encoder_cfg, use_i444, requested_fps);
    }
    let encoder = match requested_fps {
        Some(fps) => Encoder::new_streaming(encoder_cfg.clone(), use_i444, fps)?,
        None => Encoder::new(encoder_cfg.clone(), use_i444)?,
    };
    Encoder::set_fallback(&encoder_cfg);
    let codec_format = Encoder::negotiated_codec();
    Ok((encoder, encoder_cfg, codec_format, use_i444))
}

#[cfg(all(windows, feature = "vram", feature = "hwcodec"))]
fn setup_vram_encoder_with_ram_fallback(
    encoder_cfg: EncoderCfg,
    use_i444: bool,
    requested_fps: Option<u32>,
) -> ResultType<(Encoder, EncoderCfg, CodecFormat, bool)> {
    let result = match requested_fps {
        Some(fps) => Encoder::new_streaming(encoder_cfg.clone(), use_i444, fps),
        None => Encoder::new(encoder_cfg.clone(), use_i444),
    };
    let (encoder, encoder_cfg, use_i444) = match result {
        Ok(encoder) => (encoder, encoder_cfg, use_i444),
        Err(vram_error) => {
            let EncoderCfg::VRAM(config) = encoder_cfg else {
                return Err(vram_error);
            };
            let ram_result = (|| {
                let config = config.ram_fallback()?;
                let i444 = Encoder::use_i444(&config);
                let encoder = match requested_fps {
                    Some(fps) => Encoder::new_streaming(config.clone(), i444, fps)?,
                    None => Encoder::new(config.clone(), i444)?,
                };
                Ok::<_, hbb_common::anyhow::Error>((encoder, config, i444))
            })();
            let fallback = ram_result.map_err(|ram_error| {
                anyhow!(
                    "VRAM initialization failed: {vram_error:#}; RAM fallback failed: {ram_error:#}"
                )
            })?;
            hbb_common::throttled_log!(
                Duration::from_secs(5),
                warn,
                "VRAM initialization failed; using the same codec in RAM: {vram_error:#}"
            );
            fallback
        }
    };
    Encoder::set_fallback(&encoder_cfg);
    let codec_format = Encoder::negotiated_codec();
    Ok((encoder, encoder_cfg, codec_format, use_i444))
}

fn allow_software_encoder_fallback(format: CodecFormat) -> bool {
    matches!(
        format,
        CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1
    )
}

fn require_hardware_encoder(
    format: CodecFormat,
    config: Option<EncoderCfg>,
) -> ResultType<EncoderCfg> {
    config.ok_or_else(|| anyhow!("No available hardware encoder for negotiated codec {format:?}"))
}

fn get_encoder_config(
    c: &CapturerInfo,
    _name: String,
    quality: f32,
    _portable_service: bool,
) -> ResultType<EncoderCfg> {
    let negotiated_codec = Encoder::negotiated_codec();
    #[cfg(all(windows, feature = "vram"))]
    if _portable_service || c.is_gdi() {
        log::info!("gdi:{}, portable:{}", c.is_gdi(), _portable_service);
        VRamEncoder::set_not_use(_name, true);
    }
    // Resolve the codec already negotiated with peers; a transient unavailable
    // backend must not silently replace the stream with a software codec.
    Ok(match negotiated_codec {
        CodecFormat::H264 | CodecFormat::H265 => {
            #[cfg(feature = "vram")]
            if let Some(feature) = VRamEncoder::try_get(&c.device(), negotiated_codec) {
                return Ok(EncoderCfg::VRAM(VRamEncoderConfig {
                    device: c.device(),
                    width: c.width,
                    height: c.height,
                    quality,
                    feature,
                    keyframe_interval: None,
                }));
            }
            #[cfg(feature = "hwcodec")]
            if let Some(hw) = HwRamEncoder::try_get(negotiated_codec) {
                return Ok(EncoderCfg::HWRAM(HwRamEncoderConfig {
                    name: hw.name,
                    mc_name: hw.mc_name,
                    width: c.width,
                    height: c.height,
                    quality,
                    keyframe_interval: None,
                }));
            }
            return require_hardware_encoder(negotiated_codec, None);
        }
        format @ (CodecFormat::VP8 | CodecFormat::VP9) => EncoderCfg::VPX(VpxEncoderConfig {
            width: c.width as _,
            height: c.height as _,
            quality,
            codec: if format == CodecFormat::VP8 {
                VpxVideoCodecId::VP8
            } else {
                VpxVideoCodecId::VP9
            },
            keyframe_interval: None,
        }),
        CodecFormat::AV1 => EncoderCfg::AOM(AomEncoderConfig {
            width: c.width as _,
            height: c.height as _,
            quality,
            keyframe_interval: None,
        }),
        _ => EncoderCfg::VPX(VpxEncoderConfig {
            width: c.width as _,
            height: c.height as _,
            quality,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval: None,
        }),
    })
}

#[cfg(target_os = "android")]
fn check_change_scale(hardware: bool) -> ResultType<()> {
    use base::config::keys::OPTION_ENABLE_ANDROID_SOFTWARE_ENCODING_HALF_SCALE as SCALE_SOFT;

    // isStart flag is set at the end of startCapture() in Android, wait it to be set.
    let n = 60; // 3s
    for i in 0..n {
        if scrap::is_start() == Some(true) {
            log::info!("start flag is set");
            break;
        }
        log::info!("wait for start, {i}");
        std::thread::sleep(Duration::from_millis(50));
        if i == n - 1 {
            log::error!("wait for start timeout");
        }
    }
    let screen_size = scrap::screen_size();
    let scale_soft = hbb_common::config::option2bool(SCALE_SOFT, &Config::get_option(SCALE_SOFT));
    let half_scale = !hardware && scale_soft;
    log::info!("hardware: {hardware}, scale_soft: {scale_soft}, screen_size: {screen_size:?}",);
    scrap::android::call_main_service_set_by_name(
        "half_scale",
        Some(half_scale.to_string().as_str()),
        None,
    )
    .ok();
    let old_scale = screen_size.2;
    let new_scale = scrap::screen_size().2;
    log::info!("old_scale: {old_scale}, new_scale: {new_scale}");
    if old_scale != new_scale {
        log::info!("switch due to scale changed, {old_scale} -> {new_scale}");
        bail!(VideoRestart::ScaleChanged);
    }
    Ok(())
}

fn check_privacy_mode_changed(
    sp: &GenericService,
    display_idx: usize,
    ci: &CapturerInfo,
) -> ResultType<()> {
    let privacy_mode_id_2 = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    if ci.privacy_mode_id != privacy_mode_id_2 {
        if privacy_mode_id_2 != INVALID_PRIVACY_MODE_CONN_ID {
            let msg_out = crate::common::make_privacy_mode_msg(
                back_notification::PrivacyModeState::PrvOnByOther,
                "".to_owned(),
            );
            sp.send_to_others(msg_out, privacy_mode_id_2);
        }
        log::info!("switch due to privacy mode changed");
        try_broadcast_display_changed(&sp, display_idx, ci, true).ok();
        bail!(VideoRestart::PrivacyChanged);
    }
    Ok(())
}

#[inline]
fn refresh_allowed(unfed: bool, warmed_up: bool, latency_free: bool) -> bool {
    // Only VideoToolbox has been seen to need this; other platforms keep refreshing as before.
    !cfg!(target_os = "macos") || unfed || warmed_up || latency_free
}

#[inline]
fn handle_one_frame(
    display: usize,
    sp: &GenericService,
    frame: EncodeInput,
    ms: i64,
    encoder: &mut Encoder,
    encode_fail_counter: &mut usize,
    first_frame: &mut bool,
    encoder_warmed_up: &mut bool,
    #[cfg(all(feature = "gpui-host", debug_assertions))] stages: &mut metrics::Metrics,
) -> ResultType<HashSet<i32>> {
    sp.snapshot(|sps| {
        // so that new sub and old sub share the same encoder after switch
        if sps.has_subscribes() {
            log::info!("switch due to new subscriber");
            bail!(VideoRestart::NewSubscriber);
        }
        Ok(())
    })?;

    let mut send_conn_ids: HashSet<i32> = Default::default();
    let first = *first_frame;
    *first_frame = false;
    #[cfg(all(feature = "gpui-host", debug_assertions))]
    let encode_started = Instant::now();
    let encoded = encoder.encode_to_message(frame, ms);
    #[cfg(all(feature = "gpui-host", debug_assertions))]
    stages.encode_time(encode_started.elapsed());
    match encoded {
        Ok(mut vf) => {
            if vf.union.is_none() {
                return Ok(send_conn_ids);
            }
            *encode_fail_counter = 0;
            *encoder_warmed_up = true;
            vf.display = display as _;
            #[cfg(all(feature = "gpui-host", debug_assertions))]
            let encoded_frames = crate::common::video_frame_count(&vf);
            let mut msg = Message::new();
            msg.set_video_frame(vf);
            #[cfg(all(feature = "gpui-host", debug_assertions))]
            let enqueue_started = Instant::now();
            send_conn_ids = sp.send_video_frame(msg);
            #[cfg(all(feature = "gpui-host", debug_assertions))]
            stages.enqueue_time(enqueue_started.elapsed(), encoded_frames);
        }
        Err(e) => {
            *encode_fail_counter += 1;
            // Encoding errors are not frequent except on Android
            if !cfg!(target_os = "android") {
                hbb_common::throttled_log!(
                    Duration::from_secs(1),
                    error,
                    "encode fail: {e:?}, times: {}",
                    *encode_fail_counter
                );
            }
            let reconfigure = scrap::codec::encoder_needs_reconfigure(&e);
            let max_fail_times = if cfg!(target_os = "android") && encoder.is_hardware() {
                9
            } else {
                3
            };
            let repeat = !encoder.latency_free();
            // repeat encoders can reach max_fail_times on the first frame
            let repeated_failure = (first && !repeat) || *encode_fail_counter >= max_fail_times;
            #[cfg(all(windows, feature = "gpui-host", feature = "vram", feature = "hwcodec"))]
            if encoder.input_texture() && (reconfigure || repeated_failure) {
                return Err(handle_vram_runtime_failure(sp, true, e));
            }
            if reconfigure {
                encoder.disable();
                bail!(VideoRestart::EncoderReconfiguration);
            }
            if repeated_failure {
                *encode_fail_counter = 0;
                if encoder.is_hardware() {
                    encoder.disable();
                    log::error!("switch due to encoding fails, first frame: {first}, error: {e:?}");
                    return Err(e.context("hardware encoder failed after repeated input"));
                }
            }
        }
    }
    Ok(send_conn_ids)
}

#[inline]
pub fn refresh() {
    #[cfg(target_os = "android")]
    Display::refresh_size();
}

#[cfg(windows)]
fn start_uac_elevation_check() {
    static START: Once = Once::new();
    START.call_once(|| {
        if !crate::platform::is_installed() && !crate::platform::is_root() {
            std::thread::spawn(|| loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if let Ok(uac) = is_process_consent_running() {
                    *IS_UAC_RUNNING.lock().unwrap() = uac;
                }
                if !crate::platform::is_elevated(None).unwrap_or(false) {
                    if let Ok(elevated) = crate::platform::is_foreground_window_elevated() {
                        *IS_FOREGROUND_WINDOW_ELEVATED.lock().unwrap() = elevated;
                    }
                }
            });
        }
    });
}

#[inline]
fn try_broadcast_display_changed(
    sp: &GenericService,
    display_idx: usize,
    cap: &CapturerInfo,
    refresh: bool,
) -> ResultType<()> {
    if refresh {
        // Get display information immediately.
        crate::display_service::check_displays_changed().ok();
    }
    let display = check_display_changed(
        cap.ndisplay,
        cap.current,
        (cap.origin.0, cap.origin.1, cap.width, cap.height),
    );
    #[cfg(target_os = "macos")]
    let display = display.or_else(|| {
        display_service::get_display_info(cap.current)
            .filter(|display| display.name != cap.display_name)
    });
    if let Some(display) = display {
        log::info!("Display {} changed", display);
        #[cfg(all(target_os = "macos", feature = "gpui-host"))]
        if display.name != cap.display_name {
            // The topology notification remaps the selected monitor using its display ID.
            bail!(VideoRestart::DisplayChanged);
        }
        if let Some(msg_out) =
            make_display_changed_msg(display_idx, Some(display), VideoSource::Monitor)
        {
            let msg_out = Arc::new(msg_out);
            sp.send_shared(msg_out.clone());
            // switch display may occur before the first video frame, add snapshot to send to new subscribers
            sp.snapshot(move |sps| {
                sps.send_shared(msg_out.clone());
                Ok(())
            })?;
            bail!(VideoRestart::DisplayChanged);
        }
    }
    Ok(())
}

pub fn make_display_changed_msg(
    display_idx: usize,
    opt_display: Option<DisplayInfo>,
    source: VideoSource,
) -> Option<Message> {
    let display = match opt_display {
        Some(d) => d,
        None => match source {
            VideoSource::Monitor => display_service::get_display_info(display_idx)?,
        },
    };
    let mut misc = Misc::new();
    misc.set_switch_display(SwitchDisplay {
        display: display_idx as _,
        x: display.x,
        y: display.y,
        width: display.width,
        height: display.height,
        cursor_embedded: match source {
            VideoSource::Monitor => display_service::capture_cursor_embedded(),
        },
        #[cfg(not(target_os = "android"))]
        resolutions: Some(match source {
            VideoSource::Monitor => {
                if display.name.is_empty() {
                    SupportedResolutions::default()
                } else {
                    crate::platform::session_resolutions(&display.name)
                }
            }
        })
        .into(),
        original_resolution: display.original_resolution,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_misc(misc);
    Some(msg_out)
}

fn encoder_bitrate_limit(limit: Option<u32>) -> ResultType<Option<u32>> {
    #[cfg(feature = "udp-media")]
    {
        // QoS keeps the user's wire ceiling. Only the codec receives the payload
        // budget; comparing that same value avoids a native reset on every frame.
        Ok(limit
            .map(base::direct_transport::udp_media::video_payload_bitrate_limit_kbps)
            .transpose()?)
    }
    #[cfg(not(feature = "udp-media"))]
    {
        Ok(limit)
    }
}

fn apply_bitrate_limit(
    encoder: &mut Encoder,
    service: &GenericService,
    limit: Option<u32>,
) -> ResultType<()> {
    let encoder_limit = encoder_bitrate_limit(limit)?;
    if encoder.bitrate_limit() == encoder_limit {
        return Ok(());
    }
    if let Err(error) = encoder.set_bitrate_limit(encoder_limit) {
        // A driver may reject a valid target. Restore Auto rather than restarting forever.
        #[cfg(feature = "gpui-host")]
        {
            let ids = service.subscriber_ids();
            VIDEO_QOS
                .lock()
                .unwrap()
                .clear_bitrate_limits_for_connections(&ids);
        }
        #[cfg(not(feature = "gpui-host"))]
        VIDEO_QOS.lock().unwrap().clear_bitrate_limits();
        let mut misc = Misc::new();
        misc.set_option(OptionMessage {
            bitrate_limit_kbps: Some(0),
            ..Default::default()
        });
        let mut response = Message::new();
        response.set_misc(misc);
        service.send(response);
        let mut failure = Message::new();
        failure.set_message_box(MessageBox {
            msgtype: "media-control-error".into(),
            title: "Video bitrate".into(),
            text: format!("Encoder rejected the bitrate limit; restored Auto: {error}"),
            ..Default::default()
        });
        service.send(failure);
        encoder.set_bitrate_limit(None)?;
    }
    let name = service.name();
    VIDEO_QOS
        .lock()
        .unwrap()
        .store_display_bitrate(&name, encoder.bitrate());
    Ok(())
}

fn check_qos(
    encoder: &mut Encoder,
    ratio: &mut f32,
    spf: &mut Duration,
    send_counter: &mut usize,
    second_instant: &mut Instant,
    name: &str,
    service: &GenericService,
    #[cfg(all(feature = "gpui-host", feature = "udp-media"))]
    rejected_transport_limit: &mut Option<u32>,
) -> ResultType<()> {
    #[cfg(feature = "gpui-host")]
    let subscriber_ids = service.subscriber_ids();
    #[cfg(all(feature = "gpui-host", feature = "udp-media"))]
    let transport_budget;
    let (requested_fps, requested_ratio, in_vbr, custom_quality, bitrate_limit) = {
        let mut qos = VIDEO_QOS.lock().unwrap();
        #[cfg(feature = "gpui-host")]
        let (paced_fps, requested_fps) = qos.frame_rates_for_connections(&subscriber_ids);
        #[cfg(feature = "gpui-host")]
        {
            *spf = Duration::from_secs_f32(1. / paced_fps as f32);
        }
        #[cfg(not(feature = "gpui-host"))]
        {
            *spf = qos.spf();
        }
        #[cfg(not(feature = "gpui-host"))]
        let requested_fps = qos.streaming_encoder_fps();
        #[cfg(feature = "gpui-host")]
        let bitrate_limit = qos.bitrate_limit_for_connections(&subscriber_ids);
        #[cfg(not(feature = "gpui-host"))]
        let bitrate_limit = qos.bitrate_limit();
        #[cfg(all(feature = "gpui-host", feature = "udp-media"))]
        {
            transport_budget = qos.transport_bitrate_for_connections(&subscriber_ids);
        }
        if second_instant.elapsed() > Duration::from_secs(1) {
            *second_instant = Instant::now();
            qos.update_display_data(name, *send_counter);
            *send_counter = 0;
        }
        (
            requested_fps,
            qos.ratio(),
            qos.in_vbr_state(),
            qos.latest_quality().is_custom(),
            bitrate_limit,
        )
    };
    #[cfg(all(feature = "gpui-host", feature = "udp-media"))]
    {
        let effective_limit =
            transport_budget.map(|budget| bitrate_limit.map_or(budget, |limit| budget.min(limit)));
        if let Some(limit) = effective_limit.filter(|limit| Some(*limit) != *rejected_transport_limit) {
            let wire_limit = limit;
            let limit = encoder_bitrate_limit(Some(limit))?;
            if encoder.bitrate_limit() != limit {
                if let Err(error) = encoder.set_bitrate_limit(limit) {
                    // Keep the user's ceiling and do not retry a rejected driver target every frame.
                    *rejected_transport_limit = Some(wire_limit);
                    hbb_common::throttled_log!(
                        Duration::from_secs(10),
                        warn,
                        "Encoder rejected UDP budget: {error}"
                    );
                    apply_bitrate_limit(encoder, service, bitrate_limit)?;
                }
                VIDEO_QOS
                    .lock()
                    .unwrap()
                    .store_display_bitrate(name, encoder.bitrate());
            }
        } else {
            apply_bitrate_limit(encoder, service, bitrate_limit)?;
        }
    }
    #[cfg(not(all(feature = "gpui-host", feature = "udp-media")))]
    apply_bitrate_limit(encoder, service, bitrate_limit)?;
    // Driver reconfiguration can block; it must never hold the global QoS mutex.
    if encoder.frame_rate() != requested_fps {
        match requested_fps {
            Some(fps) if encoder.frame_rate().is_some() && encoder.set_frame_rate(fps)? => {}
            _ => bail!(VideoRestart::FrameRateChanged),
        }
    }
    if *ratio != requested_ratio {
        *ratio = requested_ratio;
        if encoder.support_changing_quality() {
            allow_err!(encoder.set_quality(*ratio));
            let bitrate = encoder.bitrate();
            VIDEO_QOS.lock().unwrap().store_display_bitrate(name, bitrate);
        } else if !in_vbr && !custom_quality {
            log::info!("switch to change quality");
            bail!(VideoRestart::QualityChanged);
        }
    }
    Ok(())
}

pub fn set_take_screenshot(source: VideoSource, display_idx: usize, sid: String, tx: Sender) {
    SCREENSHOTS.lock().unwrap().insert(
        (source, display_idx),
        Screenshot {
            sid,
            tx,
            restore_vram: false,
        },
    );
}

fn get_rgba_from_pixelbuf(pixbuf: &scrap::PixelBuffer<'_>) -> ResultType<Vec<u8>> {
    let row_bytes = pixbuf
        .width()
        .checked_mul(4)
        .filter(|&bytes| bytes != 0)
        .ok_or_else(|| anyhow!("Invalid screenshot width"))?;
    let stride = pixbuf.stride();
    let stride = *stride
        .first()
        .filter(|&&stride| stride >= row_bytes)
        .ok_or_else(|| anyhow!("Invalid screenshot stride"))?;
    let data = stride
        .checked_mul(pixbuf.height())
        .and_then(|len| pixbuf.data().get(..len))
        .ok_or_else(|| anyhow!("Incomplete screenshot buffer"))?;

    if stride == row_bytes && data.len() == pixbuf.data().len() {
        let mut rgba = vec![];
        scrap::convert(pixbuf, scrap::Pixfmt::RGBA, &mut rgba)?;
        return Ok(rgba);
    }

    let rows = data.chunks_exact(stride).map(|row| &row[..row_bytes]);
    let mut rgba = Vec::with_capacity(row_bytes * pixbuf.height());
    match pixbuf.pixfmt() {
        scrap::Pixfmt::RGBA => {
            for row in rows {
                rgba.extend_from_slice(row);
            }
        }
        scrap::Pixfmt::BGRA => {
            for pixel in rows.flat_map(|row| row.chunks_exact(4)) {
                rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
            }
        }
        format => bail!("Unsupported screenshot pixel format: {format:?}"),
    }
    Ok(rgba)
}

fn handle_screenshot(screenshot: Screenshot, msg: String, w: usize, h: usize, data: Vec<u8>) {
    let mut response = ScreenshotResponse::new();
    response.sid = screenshot.sid;
    if msg.is_empty() {
        if data.is_empty() {
            response.msg = "Failed to take screenshot, please try again later.".to_owned();
        } else {
            fn encode_png(width: usize, height: usize, rgba: Vec<u8>) -> ResultType<Vec<u8>> {
                let mut png = Vec::new();
                let mut encoder =
                    repng::Options::smallest(width as _, height as _).build(&mut png)?;
                encoder.write(&rgba)?;
                encoder.finish()?;
                Ok(png)
            }
            match encode_png(w as _, h as _, data) {
                Ok(png) => {
                    response.data = png.into();
                }
                Err(e) => {
                    response.msg = format!("Error encoding png: {}", e);
                }
            }
        }
    } else {
        response.msg = msg;
    }
    let mut msg_out = Message::new();
    msg_out.set_screenshot_response(response);
    if let Err(e) = screenshot
        .tx
        .send((hbb_common::tokio::time::Instant::now(), Arc::new(msg_out)))
    {
        log::error!("Failed to send screenshot, {}", e);
    }
}

#[cfg(test)]
mod tests {
    use super::{refresh_allowed, VideoFrameController, FRAME_FETCHED_NOTIFIERS};
    use hbb_common::tokio;
    use std::{
        collections::HashSet,
        sync::{mpsc, Arc, Mutex},
        time::{Duration, Instant},
    };

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn screenshot_preserves_channels_and_removes_padded_rows() {
        let rgba = [1, 2, 3, 255, 0, 0, 0, 0, 4, 5, 6, 255, 0, 0, 0, 0];
        let bgra = [3, 2, 1, 255, 0, 0, 0, 0, 6, 5, 4, 255, 0, 0, 0, 0];
        for (format, pixels) in [(scrap::Pixfmt::RGBA, rgba), (scrap::Pixfmt::BGRA, bgra)] {
            let pixels = scrap::PixelBuffer::new(&pixels, format, 1, 2);
            assert_eq!(
                super::get_rgba_from_pixelbuf(&pixels).unwrap(),
                [1, 2, 3, 255, 4, 5, 6, 255]
            );
        }
    }

    #[cfg(feature = "udp-media")]
    #[test]
    fn gpui_encoder_budget_maps_the_wire_ceiling_once_and_keeps_auto() {
        assert_eq!(super::encoder_bitrate_limit(None).unwrap(), None);
        assert_eq!(super::encoder_bitrate_limit(Some(64)).unwrap(), Some(53));
        let raw = Some(8_000);
        let cached_encoder_limit = super::encoder_bitrate_limit(raw).unwrap();
        assert_eq!(cached_encoder_limit, Some(6_744));
        assert_eq!(
            super::encoder_bitrate_limit(raw).unwrap(),
            cached_encoder_limit
        );
        assert_eq!(
            super::encoder_bitrate_limit(Some(1_000)).unwrap(),
            Some(843)
        );
        assert_eq!(
            super::encoder_bitrate_limit(Some(1_000_000)).unwrap(),
            Some(843_000)
        );
    }

    #[test]
    fn retained_capture_frame_requires_the_exact_encoder_plane_layout() {
        let format = scrap::EncodeYuvFormat {
            pixfmt: scrap::Pixfmt::NV12,
            w: 1920,
            h: 1080,
            stride: vec![1920, 1920],
            u: 1920 * 1080,
            v: 0,
        };
        assert!(super::same_yuv_layout(&format, &format));
        let mut changed = format.clone();
        changed.stride[0] += 16;
        assert!(!super::same_yuv_layout(&format, &changed));
        changed = format.clone();
        changed.pixfmt = scrap::Pixfmt::I444;
        assert!(!super::same_yuv_layout(&format, &changed));
        changed = format.clone();
        changed.h += 1;
        assert!(!super::same_yuv_layout(&format, &changed));
        changed = format.clone();
        changed.u += 1;
        assert!(!super::same_yuv_layout(&format, &changed));
    }

    #[test]
    fn hardware_encoder_failure_does_not_allow_software_fallback() {
        for codec in [scrap::CodecFormat::H264, scrap::CodecFormat::H265] {
            assert!(!super::allow_software_encoder_fallback(codec));
        }
        assert!(super::allow_software_encoder_fallback(
            scrap::CodecFormat::VP9
        ));
    }

    #[test]
    fn unavailable_hardware_encoder_reports_requested_codec() {
        for codec in [scrap::CodecFormat::H264, scrap::CodecFormat::H265] {
            let error = super::require_hardware_encoder(codec, None).unwrap_err();
            assert!(error.to_string().contains(&format!("{codec:?}")));
        }
    }

    #[tokio::test]
    async fn frame_notifications_drain_without_creating_a_runtime() {
        let idx = usize::MAX;
        let (tx, rx) = mpsc::channel();
        FRAME_FETCHED_NOTIFIERS
            .lock()
            .unwrap()
            .insert(idx, (tx.clone(), Arc::new(Mutex::new(rx))));
        let mut controller = VideoFrameController::new(idx);
        controller.send_conn_ids.extend([1, 2, 3]);
        let current_frame = controller.cur;
        tx.send((3, Some(current_frame - Duration::from_secs(1))))
            .unwrap();
        for id in [1, 1, 2, 99] {
            tx.send((id, Some(current_frame))).unwrap();
        }
        let mut fetched = HashSet::new();
        controller.try_wait_next(&mut fetched, 0);
        FRAME_FETCHED_NOTIFIERS.lock().unwrap().remove(&idx);
        assert_eq!(fetched, HashSet::from([1, 2]));
    }

    #[test]
    fn removing_the_last_legacy_viewer_removes_the_frame_barrier() {
        let idx = usize::MAX - 2;
        let mut controller = VideoFrameController::new(idx);
        controller.set_send(Instant::now(), HashSet::from([7]));
        controller.set_send(Instant::now(), HashSet::new());
        assert!(controller.send_conn_ids.is_empty());
        assert!(!super::DISPLAY_CONN_IDS.lock().unwrap().contains_key(&idx));
        let mut fetched = HashSet::new();
        controller.try_wait_next(&mut fetched, 3_000);
        assert!(fetched.is_empty());
    }

    #[test]
    fn frame_notification_timeout_preserves_later_notifications() {
        let idx = usize::MAX - 1;
        let (tx, rx) = mpsc::channel();
        FRAME_FETCHED_NOTIFIERS
            .lock()
            .unwrap()
            .insert(idx, (tx.clone(), Arc::new(Mutex::new(rx))));
        let mut controller = VideoFrameController::new(idx);
        controller.send_conn_ids.insert(1);
        let mut fetched = HashSet::new();
        let started = Instant::now();
        controller.try_wait_next(&mut fetched, 1);
        assert!(started.elapsed() >= Duration::from_millis(1));
        assert!(fetched.is_empty());
        tx.send((1, None)).unwrap();
        controller.try_wait_next(&mut fetched, 0);
        controller.reset();
        controller.try_wait_next(&mut fetched, 0);
        FRAME_FETCHED_NOTIFIERS.lock().unwrap().remove(&idx);
        assert_eq!(fetched, HashSet::from([1]));
    }

    #[test]
    fn refresh_waits_for_hw_encoder_warmup() {
        // Deferred on macOS only; everywhere else a refresh is always allowed.
        assert_eq!(
            refresh_allowed(false, false, false),
            !cfg!(target_os = "macos")
        );
        assert!(refresh_allowed(false, true, false));
        assert!(refresh_allowed(false, false, true));
        // Nothing fed yet: no warm-up to lose, and a refresh can restart a stalled capturer.
        assert!(refresh_allowed(true, false, false));
    }
}
