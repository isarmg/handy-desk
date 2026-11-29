//! Native bridge to the pinned Moonlight Common C engine.

// Link the same target OpenSSL used to compile the C library.
extern crate openssl_sys as _;

mod audio;
mod input;

pub use audio::{AudioBufferError, AudioPacket, MAX_OPUS_PACKET_BYTES, OpusFormat};
pub use input::{InputError, InputEvent, KeyModifiers, PointerButton, ScrollAxis};

use audio::{AudioQueue, NativeAudioSink};
use std::{
    error::Error,
    ffi::{CStr, c_char, c_int},
    fmt,
    num::{NonZeroI32, NonZeroU16, NonZeroU32},
    ptr,
    sync::{Mutex, MutexGuard, TryLockError},
};

static ENGINE: Mutex<()> = Mutex::new(());

#[repr(C)]
struct NativeLaunch {
    host: *const c_char,
    app_version: *const c_char,
    gfe_version: *const c_char,
    rtsp_url: *const c_char,
    codec_modes: c_int,
    width: c_int,
    height: c_int,
    fps: c_int,
    bitrate_kbps: c_int,
    input_key: [u8; 16],
    input_iv: [u8; 16],
}

unsafe extern "C" {
    #[link_name = "LiGetLaunchUrlQueryParameters"]
    fn get_launch_url_query_parameters() -> *const c_char;
    #[link_name = "LiStopConnection"]
    fn stop_connection();
    #[link_name = "LiWasConnectionTerminated"]
    fn was_connection_terminated() -> bool;
    #[link_name = "LiRequestIdrFrame"]
    fn request_idr_frame();
    fn xscc_moonlight_start(launch: *const NativeLaunch, audio: *const NativeAudioSink) -> c_int;
    fn xscc_moonlight_poll_video(
        buffer: *mut u8,
        capacity: usize,
        length: *mut usize,
        key_frame: *mut bool,
    ) -> c_int;
}

/// Parameters the current engine appends to the Sunshine launch or resume request.
pub fn launch_query_parameters() -> &'static CStr {
    // The pinned engine returns a pointer to a NUL-terminated string literal.
    unsafe { CStr::from_ptr(get_launch_url_query_parameters()) }
}

/// Values from the authorization-checked Sunshine server information and launch responses.
pub struct StreamLaunch<'a> {
    pub host: &'a CStr,
    pub app_version: &'a CStr,
    pub gfe_version: Option<&'a CStr>,
    pub rtsp_url: &'a CStr,
    pub server_codec_modes: NonZeroI32,
    pub input_key: &'a [u8; 16],
    pub input_iv: &'a [u8; 16],
}

pub struct StreamOptions {
    pub width: NonZeroU16,
    pub height: NonZeroU16,
    pub fps: NonZeroU16,
    pub bitrate_kbps: NonZeroU32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    InvalidLaunch,
    BitrateOutOfRange,
    EngineInUse,
    EnginePoisoned,
    Engine(c_int),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLaunch => f.write_str("Incomplete Sunshine launch response"),
            Self::BitrateOutOfRange => f.write_str("Moonlight bitrate is out of range"),
            Self::EngineInUse => f.write_str("Moonlight already has a connection"),
            Self::EnginePoisoned => f.write_str("Moonlight engine is unavailable"),
            Self::Engine(code) => write!(f, "Moonlight connection failed ({code})"),
        }
    }
}

impl Error for StartError {}

/// The only active Moonlight connection in this process. Keep it on its owning worker.
pub struct Connection {
    _exclusive: MutexGuard<'static, ()>,
    audio: Box<AudioQueue>,
}

/// One H.264 Annex B decode unit copied into the caller's buffer.
pub struct VideoFrame<'a> {
    pub data: &'a [u8],
    pub key_frame: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VideoFrameError;

impl fmt::Display for VideoFrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Moonlight video frame exceeds the buffer or has invalid lengths")
    }
}

impl Error for VideoFrameError {}

fn valid_app_version(value: &CStr) -> bool {
    let Ok(version) = value.to_str() else {
        return false;
    };
    let mut parts = version.split('.');
    (0..4).all(|index| {
        parts
            .next()
            .and_then(|part| part.parse::<c_int>().ok())
            .is_some_and(|value| index == 3 || value >= 0)
    }) && parts.next().is_none()
}

impl Connection {
    /// Start reception on the calling worker. The caller must verify the Sunshine host,
    /// current device authorization and the launch response before starting.
    pub fn start(launch: StreamLaunch<'_>, options: StreamOptions) -> Result<Self, StartError> {
        if launch.host.is_empty()
            || !valid_app_version(launch.app_version)
            || launch.rtsp_url.is_empty()
        {
            return Err(StartError::InvalidLaunch);
        }
        let native = NativeLaunch {
            host: launch.host.as_ptr(),
            app_version: launch.app_version.as_ptr(),
            gfe_version: launch.gfe_version.map_or(ptr::null(), CStr::as_ptr),
            rtsp_url: launch.rtsp_url.as_ptr(),
            codec_modes: launch.server_codec_modes.get(),
            width: options.width.get().into(),
            height: options.height.get().into(),
            fps: options.fps.get().into(),
            bitrate_kbps: c_int::try_from(options.bitrate_kbps.get())
                .map_err(|_| StartError::BitrateOutOfRange)?,
            input_key: *launch.input_key,
            input_iv: *launch.input_iv,
        };
        let exclusive = ENGINE.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => StartError::EngineInUse,
            TryLockError::Poisoned(_) => StartError::EnginePoisoned,
        })?;
        let audio = Box::new(AudioQueue::new());
        let sink = audio.sink();
        // Startup copies the callback table. The boxed audio context stays alive until
        // the engine has stopped on either failure or Connection::drop.
        let result = unsafe { xscc_moonlight_start(&native, &sink) };
        if result != 0 {
            return Err(StartError::Engine(result));
        }
        Ok(Self {
            _exclusive: exclusive,
            audio,
        })
    }

    /// Poll without blocking. An oversized frame is dropped and the engine requests a key frame.
    pub fn poll_video<'a>(
        &mut self,
        buffer: &'a mut [u8],
    ) -> Result<Option<VideoFrame<'a>>, VideoFrameError> {
        let mut length = 0;
        let mut key_frame = false;
        // The bridge copies into the supplied capacity and releases the engine frame before return.
        let result = unsafe {
            xscc_moonlight_poll_video(
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut length,
                &mut key_frame,
            )
        };
        match result {
            0 => Ok(None),
            1 => Ok(Some(VideoFrame {
                data: buffer.get(..length).ok_or(VideoFrameError)?,
                key_frame,
            })),
            _ => Err(VideoFrameError),
        }
    }

    /// Opus multistream parameters negotiated by Sunshine and Moonlight.
    pub fn audio_format(&self) -> Option<OpusFormat> {
        self.audio.format()
    }

    /// The peer or a network failure ended this session. Drop it on the owning worker.
    pub fn is_terminated(&self) -> bool {
        // The engine publishes the flag atomically and session ownership is exclusive.
        unsafe { was_connection_terminated() }
    }

    /// Copy the next Opus packet, preserving the engine's packet-loss indicator.
    pub fn poll_audio<'a>(
        &mut self,
        buffer: &'a mut [u8],
    ) -> Result<Option<AudioPacket<'a>>, AudioBufferError> {
        self.audio.poll(buffer)
    }

    /// Queue input on the same worker that owns this connection.
    pub fn send_input(&mut self, event: InputEvent) -> Result<(), InputError> {
        input::send(event)
    }

    /// Send committed UTF-8 text through the connection's input channel.
    pub fn send_text(&mut self, text: &str) -> Result<(), InputError> {
        input::send_text(text)
    }

    /// Request a new keyframe after a local decoder reset.
    pub fn request_keyframe(&mut self) {
        // A successful connection owns the global Moonlight control stream until drop.
        unsafe { request_idr_frame() };
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // The guard is released after the engine has stopped its connection threads.
        unsafe { stop_connection() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_the_linked_engines_launch_parameters() {
        assert_eq!(launch_query_parameters(), c"&corever=1");
    }

    #[test]
    fn bridge_reaches_the_real_engine_validation() {
        let _exclusive = ENGINE.lock().unwrap();
        let native = NativeLaunch {
            host: c"127.0.0.1".as_ptr(),
            app_version: c"7.1.431.-1".as_ptr(),
            gfe_version: ptr::null(),
            rtsp_url: c"rtsp://127.0.0.1:48010".as_ptr(),
            codec_modes: 0,
            width: 1280,
            height: 720,
            fps: 60,
            bitrate_kbps: 5_000,
            input_key: [0; 16],
            input_iv: [0; 16],
        };
        // Moonlight rejects an empty capability mask before starting its network stack.
        assert_ne!(unsafe { xscc_moonlight_start(&native, ptr::null()) }, 0);
    }

    #[test]
    fn rejects_malformed_versions_before_starting_the_engine() {
        assert!(valid_app_version(c"7.1.431.-1"));
        for app_version in [c"invalid", c"7.1.431", c"7.1.4294967296.-1"] {
            let result = Connection::start(
                StreamLaunch {
                    host: c"127.0.0.1",
                    app_version,
                    gfe_version: None,
                    rtsp_url: c"rtsp://127.0.0.1:48010",
                    server_codec_modes: NonZeroI32::new(1).unwrap(),
                    input_key: &[0; 16],
                    input_iv: &[0; 16],
                },
                StreamOptions {
                    width: NonZeroU16::new(1280).unwrap(),
                    height: NonZeroU16::new(720).unwrap(),
                    fps: NonZeroU16::new(60).unwrap(),
                    bitrate_kbps: NonZeroU32::new(5_000).unwrap(),
                },
            );
            assert!(matches!(result, Err(StartError::InvalidLaunch)));
        }
    }
}
