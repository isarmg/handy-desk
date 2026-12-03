use super::{moonlight_input, moonlight_video::H264FrameDecoder, Handler};
use crate::{
    client::{Data, QualityStatus},
    management::{self, transport, SessionPermit},
    ui_session_interface::{InvokeUiSession, Session},
};
use base::message_proto::{message, misc, AudioFormat, AudioFrame, DisplayInfo, PeerInfo};
use hbb_common::{anyhow::Context, bail, stream::Stream, tokio, ResultType};
use moonlight_client::{
    AudioPacket, Connection, StartError, StreamLaunch, StreamOptions, MAX_OPUS_PACKET_BYTES,
};
use std::{
    ffi::CString,
    num::NonZeroU32,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use sunshine_host::stream_control::PreparedStream;
use tokio::{
    sync::mpsc::{error::TryRecvError, UnboundedReceiver},
    task::JoinHandle,
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(750);
const ENGINE_SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
const MAX_H264_ACCESS_UNIT: usize = 8 * 1024 * 1024;
const SUNSHINE_BITRATE_KBPS: NonZeroU32 =
    NonZeroU32::new(6_000).expect("invariant: Sunshine bitrate is positive");

pub(super) async fn run(
    session: Session<Handler>,
    receiver: UnboundedReceiver<Data>,
    prepared: PreparedStream,
    mut control: Stream,
    permit: SessionPermit,
) -> ResultType<()> {
    let handler = session.ui_handler.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let mut worker =
        tokio::task::spawn_blocking(move || play(session, receiver, prepared, &worker_stop));
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut close_check = tokio::time::interval(Duration::from_millis(50));
    let result = loop {
        tokio::select! {
            outcome = &mut worker => return outcome?,
            packet = control.next() => {
                break match packet {
                    None => Err(hbb_common::anyhow::anyhow!("Sunshine control session ended")),
                    Some(Err(error)) => Err(error).context("Sunshine control session failed"),
                    Some(Ok(_)) => Err(hbb_common::anyhow::anyhow!("Unexpected Sunshine control message")),
                };
            }
            _ = close_check.tick() => {
                if handler.0.closed.load(Ordering::Acquire) {
                    break Ok(());
                }
            }
            _ = heartbeat.tick() => {
                match tokio::time::timeout(Duration::from_millis(1500), async {
                    if !management::check_controller(Some(&permit)).await {
                        bail!("Management authorization expired");
                    }
                    transport::send_sunshine_heartbeat(&mut control).await
                }).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => break Err(error),
                    Err(_) => break Err(hbb_common::anyhow::anyhow!("Sunshine authorization check timed out")),
                }
            }
        }
    };
    let finished = finish_playback(&stop, control, worker).await;
    result.and(finished)
}

async fn finish_playback(
    stop: &AtomicBool,
    control: Stream,
    worker: JoinHandle<ResultType<()>>,
) -> ResultType<()> {
    stop.store(true, Ordering::Release);
    // Closing the control socket releases the host's lease even while Moonlight is starting.
    drop(control);
    // A reconnect needs the sole Moonlight engine released before emitting Disconnected.
    worker.await?
}

fn display(extent: (u32, u32)) -> DisplayInfo {
    DisplayInfo {
        name: "Desktop".to_owned(),
        width: extent.0 as i32,
        height: extent.1 as i32,
        online: true,
        ..Default::default()
    }
}

fn play(
    session: Session<Handler>,
    mut receiver: UnboundedReceiver<Data>,
    prepared: PreparedStream,
    stop: &AtomicBool,
) -> ResultType<()> {
    let handler = &session.ui_handler;
    let mode = prepared.video_mode;
    let width = mode.width.get();
    let height = mode.height.get();
    let fps = mode.fps.get();
    let mut extent = (u32::from(width), u32::from(height));
    let mut decoder = H264FrameDecoder::new(width, height, fps)?;
    let host = CString::new(prepared.host.to_string())?;
    let retry_until = Instant::now() + ENGINE_SHUTDOWN_GRACE;
    let mut connection = loop {
        if stop.load(Ordering::Acquire) || handler.0.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let launch = StreamLaunch {
            host: &host,
            app_version: &prepared.app_version,
            gfe_version: Some(&prepared.gfe_version),
            rtsp_url: &prepared.rtsp_url,
            server_codec_modes: prepared.server_codec_modes,
            input_key: &prepared.input_key,
            input_iv: &prepared.input_iv,
        };
        let options = StreamOptions {
            width: mode.width,
            height: mode.height,
            fps: mode.fps,
            bitrate_kbps: SUNSHINE_BITRATE_KBPS,
        };
        match Connection::start(launch, options) {
            Err(StartError::EngineInUse) if Instant::now() < retry_until => {
                // Host lease release can finish before the previous ENet connection drains.
                std::thread::sleep(Duration::from_millis(20));
            }
            result => break result?,
        }
    };
    drop(prepared);
    if stop.load(Ordering::Acquire) || handler.0.closed.load(Ordering::Acquire) {
        return Ok(());
    }

    let format = connection.audio_format().filter(|format| {
        format.channels == 2
            && format.streams == 1
            && format.coupled_streams == 1
            && format.sample_rate == 48_000
            && format.mapping[..2] == [0, 1]
    });
    #[cfg(all(
        any(target_os = "android", target_os = "ios"),
        feature = "gpui-mobile-session"
    ))]
    let audio = {
        let mut config = session.lc.write().unwrap();
        config.mobile_audio_allowed = format.is_some();
        config.mobile_audio.clone()
    };
    #[cfg(all(
        any(target_os = "android", target_os = "ios"),
        feature = "gpui-mobile-session"
    ))]
    if let (Some(audio), None) = (&audio, format) {
        audio.set_enabled(false);
    }
    #[cfg(not(all(
        any(target_os = "android", target_os = "ios"),
        feature = "gpui-mobile-session"
    )))]
    let audio = format.map(|_| crate::client::start_audio_thread());
    if let (Some(audio), Some(format)) = (&audio, format) {
        let format = AudioFormat {
            sample_rate: format.sample_rate,
            channels: u32::from(format.channels),
            ..Default::default()
        };
        #[cfg(all(
            any(target_os = "android", target_os = "ios"),
            feature = "gpui-mobile-session"
        ))]
        audio.handle_format(format);
        #[cfg(not(all(
            any(target_os = "android", target_os = "ios"),
            feature = "gpui-mobile-session"
        )))]
        audio.set_format(format);
    }

    handler.set_peer_info(&PeerInfo {
        displays: vec![display(extent)],
        ..Default::default()
    });
    handler.set_connection_type(true, true, "Sunshine / Moonlight");
    let mut video = vec![0; MAX_H264_ACCESS_UNIT];
    let mut opus = [0; MAX_OPUS_PACKET_BYTES];
    let began = Instant::now();
    let mut status_at = began;
    let mut received_bytes = 0_u64;
    let mut needs_keyframe = false;
    let mut decode_errors = 0;

    while !stop.load(Ordering::Acquire) && !handler.0.closed.load(Ordering::Acquire) {
        if connection.is_terminated() {
            bail!("The Moonlight stream disconnected");
        }
        let mut busy = false;
        for _ in 0..64 {
            match receiver.try_recv() {
                Ok(Data::Close) | Err(TryRecvError::Disconnected) => return Ok(()),
                Ok(Data::Message(message)) => {
                    busy = true;
                    let result = match message.union {
                        Some(message::Union::KeyEvent(event)) => {
                            moonlight_input::key(&mut connection, &event)
                        }
                        Some(message::Union::MouseEvent(event)) => {
                            moonlight_input::pointer(&mut connection, &event, extent)
                        }
                        Some(message::Union::Misc(misc)) => {
                            if matches!(
                                misc.union,
                                Some(
                                    misc::Union::RefreshVideo(true)
                                        | misc::Union::RefreshVideoDisplay(0)
                                )
                            ) {
                                connection.request_keyframe();
                            }
                            Ok(())
                        }
                        _ => Ok(()),
                    };
                    if let Err(error) = result {
                        hbb_common::log::trace!("Moonlight input was not queued: {error}");
                    }
                }
                Ok(_) => busy = true,
                Err(TryRecvError::Empty) => break,
            }
        }

        for _ in 0..16 {
            let Some(packet) = connection.poll_audio(&mut opus)? else {
                break;
            };
            busy = true;
            if let (Some(audio), AudioPacket::Opus(packet)) = (&audio, packet) {
                received_bytes += packet.len() as u64;
                let frame = AudioFrame {
                    data: hbb_common::bytes::Bytes::copy_from_slice(packet),
                    ..Default::default()
                };
                #[cfg(all(
                    any(target_os = "android", target_os = "ios"),
                    feature = "gpui-mobile-session"
                ))]
                audio.push_frame(frame);
                #[cfg(not(all(
                    any(target_os = "android", target_os = "ios"),
                    feature = "gpui-mobile-session"
                )))]
                audio.push(frame);
            }
        }

        // Return to input and audio after each video access unit, even with a video backlog.
        let frame = connection.poll_video(&mut video);
        busy |= !matches!(&frame, Ok(None));
        match frame {
            Ok(Some(frame)) if !needs_keyframe || frame.key_frame => {
                needs_keyframe = false;
                received_bytes += frame.data.len() as u64;
                handler.on_video_received(0, 1);
                let now = Instant::now();
                match decoder.decode(frame.data, began.elapsed().as_millis() as i64) {
                    Ok(true) => {
                        decode_errors = 0;
                        handler.on_video_decoded(0, now.elapsed());
                        publish(&mut decoder, handler, &mut extent);
                    }
                    Ok(false) => {}
                    Err(error) => {
                        decode_errors += 1;
                        if decode_errors >= 4 {
                            return Err(error.context("Moonlight H.264 decoding failed"));
                        }
                        hbb_common::throttled_log!(
                            Duration::from_secs(5),
                            warn,
                            "Moonlight decoder reset: {error}"
                        );
                        decoder = H264FrameDecoder::new(width, height, fps)?;
                        connection.request_keyframe();
                        needs_keyframe = true;
                    }
                }
            }
            // The bridge requested an IDR before discarding the access unit.
            Err(_) => needs_keyframe = true,
            _ => {}
        }
        if decoder.poll()? {
            busy = true;
            decode_errors = 0;
            publish(&mut decoder, handler, &mut extent);
        }

        let elapsed = status_at.elapsed();
        if elapsed >= Duration::from_secs(1) {
            handler.update_quality_status(QualityStatus {
                speed: Some(format!(
                    "{:.2}kB/s",
                    received_bytes as f64 / 1024.0 / elapsed.as_secs_f64()
                )),
                codec_format: Some(scrap::CodecFormat::H264),
                target_bitrate: Some(SUNSHINE_BITRATE_KBPS.get() as i32),
                ..Default::default()
            });
            status_at = Instant::now();
            received_bytes = 0;
        }
        if !busy {
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    Ok(())
}

fn publish(decoder: &mut H264FrameDecoder, handler: &Handler, extent: &mut (u32, u32)) {
    let Some(decoded) = decoder.extent() else {
        return;
    };
    if decoded != *extent {
        *extent = decoded;
        handler.set_displays(&vec![display(decoded)]);
        handler.set_display(0, 0, decoded.0 as i32, decoded.1 as i32, false, 1.0);
    }
    decoder.publish(handler, 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::AsyncReadExt,
        net::{TcpListener, TcpStream},
    };

    #[tokio::test]
    async fn shutdown_releases_the_lease_before_waiting_for_playback_to_exit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = TcpStream::connect(address).await.unwrap();
        let (mut host, _) = listener.accept().await.unwrap();
        let control = Stream::from(client, address);
        let stop = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let worker = tokio::spawn({
            let stop = stop.clone();
            let exited = exited.clone();
            async move {
                assert_eq!(host.read(&mut [0]).await.unwrap(), 0);
                assert!(stop.load(Ordering::Acquire));
                exited.store(true, Ordering::Release);
                Ok(())
            }
        });

        tokio::time::timeout(
            Duration::from_secs(2),
            finish_playback(&stop, control, worker),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(exited.load(Ordering::Acquire));
    }
}
