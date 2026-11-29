use std::{
    collections::VecDeque,
    error::Error,
    ffi::c_void,
    fmt, ptr, slice,
    sync::{Mutex, PoisonError},
};

/// The receive buffer limit in the pinned Moonlight AudioStream.c.
pub const MAX_OPUS_PACKET_BYTES: usize = 1400;
const QUEUE_CAPACITY: usize = 8;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusFormat {
    pub sample_rate: u32,
    pub samples_per_frame: u32,
    pub channels: u8,
    pub streams: u8,
    pub coupled_streams: u8,
    pub mapping: [u8; 8],
}

#[derive(Debug, PartialEq, Eq)]
pub enum AudioPacket<'a> {
    Opus(&'a [u8]),
    Lost,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AudioBufferError {
    pub required_bytes: usize,
}

impl fmt::Display for AudioBufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Moonlight Opus packet requires {} bytes",
            self.required_bytes
        )
    }
}

impl Error for AudioBufferError {}

struct QueuedPacket {
    bytes: [u8; MAX_OPUS_PACKET_BYTES],
    length: usize,
}

struct AudioState {
    format: Option<OpusFormat>,
    packets: VecDeque<QueuedPacket>,
}

pub(crate) struct AudioQueue(Mutex<AudioState>);

#[repr(C)]
pub(crate) struct NativeAudioSink {
    context: *mut c_void,
    configure: unsafe extern "C" fn(*mut c_void, *const OpusFormat),
    packet: unsafe extern "C" fn(*mut c_void, *const u8, usize),
}

impl AudioQueue {
    pub(crate) fn new() -> Self {
        Self(Mutex::new(AudioState {
            format: None,
            packets: VecDeque::with_capacity(QUEUE_CAPACITY),
        }))
    }

    pub(crate) fn sink(&self) -> NativeAudioSink {
        NativeAudioSink {
            context: ptr::from_ref(self).cast_mut().cast(),
            configure: configure_audio,
            packet: queue_audio,
        }
    }

    pub(crate) fn format(&self) -> Option<OpusFormat> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).format
    }

    pub(crate) fn poll<'a>(
        &self,
        buffer: &'a mut [u8],
    ) -> Result<Option<AudioPacket<'a>>, AudioBufferError> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(packet) = state.packets.front() else {
            return Ok(None);
        };
        let output = buffer.get_mut(..packet.length).ok_or(AudioBufferError {
            required_bytes: packet.length,
        })?;
        output.copy_from_slice(&packet.bytes[..packet.length]);
        state.packets.pop_front();
        Ok(Some(if output.is_empty() {
            AudioPacket::Lost
        } else {
            AudioPacket::Opus(output)
        }))
    }
}

unsafe extern "C" fn configure_audio(context: *mut c_void, format: *const OpusFormat) {
    // The connection owns the boxed queue until Limelight joins its callback threads.
    let audio = unsafe { &*context.cast::<AudioQueue>() };
    // The bridge supplies a validated format for the duration of this callback.
    let format = unsafe { *format };
    audio
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .format = Some(format);
}

unsafe extern "C" fn queue_audio(context: *mut c_void, data: *const u8, length: usize) {
    if length > MAX_OPUS_PACKET_BYTES || (length != 0 && data.is_null()) {
        return;
    }
    let mut packet = QueuedPacket {
        bytes: [0; MAX_OPUS_PACKET_BYTES],
        length,
    };
    if length != 0 {
        // Limelight lends its receive buffer only until this callback returns.
        packet.bytes[..length].copy_from_slice(unsafe { slice::from_raw_parts(data, length) });
    }
    // The connection owns the boxed queue until Limelight joins its callback threads.
    let audio = unsafe { &*context.cast::<AudioQueue>() };
    let mut state = audio.0.lock().unwrap_or_else(PoisonError::into_inner);
    if state.packets.len() == QUEUE_CAPACITY {
        state.packets.pop_front();
    }
    state.packets.push_back(packet);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_owns_the_format_and_packets_and_keeps_loss_events() {
        let queue = Box::new(AudioQueue::new());
        let sink = queue.sink();
        let mut format = OpusFormat {
            sample_rate: 48_000,
            samples_per_frame: 240,
            channels: 2,
            streams: 1,
            coupled_streams: 1,
            mapping: [0, 1, 0, 0, 0, 0, 0, 0],
        };
        let mut incoming = [1, 2, 3, 4];
        unsafe { (sink.configure)(sink.context, &format) };
        unsafe { (sink.packet)(sink.context, incoming.as_ptr(), incoming.len()) };
        unsafe { (sink.packet)(sink.context, ptr::null(), 0) };
        incoming.fill(0);
        format.sample_rate = 0;
        assert_eq!(queue.format().unwrap().sample_rate, 48_000);
        assert_ne!(queue.format(), Some(format));

        let mut output = [0; 4];
        assert_eq!(
            queue.poll(&mut output).unwrap(),
            Some(AudioPacket::Opus(&[1, 2, 3, 4]))
        );
        assert_eq!(queue.poll(&mut output).unwrap(), Some(AudioPacket::Lost));
        assert_eq!(queue.poll(&mut output).unwrap(), None);
    }

    #[test]
    fn callback_queue_drops_oldest_when_full_and_retries_small_reads() {
        let queue = Box::new(AudioQueue::new());
        let sink = queue.sink();
        for index in 0..=QUEUE_CAPACITY as u8 {
            unsafe { (sink.packet)(sink.context, &index, 1) };
        }
        assert_eq!(
            queue.poll(&mut []),
            Err(AudioBufferError { required_bytes: 1 })
        );
        let mut output = [0; 1];
        for expected in 1..=QUEUE_CAPACITY as u8 {
            assert_eq!(
                queue.poll(&mut output).unwrap(),
                Some(AudioPacket::Opus(&[expected]))
            );
        }
        assert_eq!(queue.poll(&mut output).unwrap(), None);
        let oversized = [0; MAX_OPUS_PACKET_BYTES + 1];
        unsafe { (sink.packet)(sink.context, oversized.as_ptr(), oversized.len()) };
        assert_eq!(queue.poll(&mut output).unwrap(), None);
    }
}
