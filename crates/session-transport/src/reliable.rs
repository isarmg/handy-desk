//! Owns the ordered TCP writer and the bounded queues on both sides of it.

use super::{fail, StreamKey, CONTROL_LIMIT, CONTROL_QUEUE, MAX_STREAMS};
use base::{
    direct_transport::udp_media::{FrameMetadata, FrameNotice, MediaKind, SessionId},
    message_proto::{udp_media_control, Message, Misc, UdpMediaControl},
};
use hbb_common::{
    anyhow::{bail, Context},
    bytes::{Bytes, BytesMut},
    config::CONNECT_TIMEOUT,
    protobuf::Message as _,
    tcp::{FramedStream, FramedStreamReader, FramedStreamWriter},
    tokio::{
        self,
        sync::{mpsc, oneshot, watch, Notify},
        task::JoinHandle,
        time::timeout,
    },
    ResultType,
};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

pub(super) const RELIABLE_BYTES: usize = 64 * 1024 * 1024;
const INTERNAL_QUEUE: usize = 8;
const INTERNAL_BYTES: usize = 1024 * 1024;

fn reserve(counter: &AtomicUsize, amount: usize, limit: usize) -> bool {
    let mut used = counter.load(Ordering::Acquire);
    loop {
        let Some(next) = used.checked_add(amount).filter(|next| *next <= limit) else {
            return false;
        };
        match counter.compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(current) => used = current,
        }
    }
}

struct WriteBudget {
    count: AtomicUsize,
    bytes: AtomicUsize,
    count_limit: usize,
    byte_limit: usize,
}

impl WriteBudget {
    fn new(count_limit: usize, byte_limit: usize) -> Self {
        Self {
            count: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
            count_limit,
            byte_limit,
        }
    }

    fn reserve(self: &Arc<Self>, size: usize) -> ResultType<WriteReservation> {
        if !reserve(&self.count, 1, self.count_limit) {
            bail!("TCP reliable queue is full");
        }
        let mut reservation = WriteReservation {
            budget: self.clone(),
            bytes: 0,
        };
        if !reserve(&self.bytes, size, self.byte_limit) {
            bail!("TCP reliable queue byte budget exhausted");
        }
        reservation.bytes = size;
        Ok(reservation)
    }
}

struct WriteReservation {
    budget: Arc<WriteBudget>,
    bytes: usize,
}

impl Drop for WriteReservation {
    fn drop(&mut self) {
        self.budget.count.fetch_sub(1, Ordering::AcqRel);
        self.budget.bytes.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

enum Payload {
    Plain(Vec<u8>),
    Sealed(Bytes),
}

impl Payload {
    fn len(&self) -> usize {
        match self {
            Self::Plain(bytes) => bytes.len(),
            Self::Sealed(bytes) => bytes.len(),
        }
    }
}

type WriteCompletion = oneshot::Sender<Result<(), String>>;

struct QueuedWrite {
    payload: Payload,
    completion: Option<WriteCompletion>,
    reservation: WriteReservation,
}

#[derive(Default)]
struct CoalescedNotices {
    slots: Mutex<BTreeMap<StreamKey, (FrameMetadata, Vec<u8>)>>,
    available: Notify,
}

impl CoalescedNotices {
    fn pop(&self) -> Option<Vec<u8>> {
        let mut slots = self.slots.lock().unwrap();
        let (_, (_, bytes)) = slots.pop_first()?;
        if !slots.is_empty() {
            self.available.notify_one();
        }
        Some(bytes)
    }
}

#[derive(Clone)]
pub(super) struct ReliableWriter {
    sender: mpsc::Sender<QueuedWrite>,
    application: Arc<WriteBudget>,
    internal: Arc<WriteBudget>,
    notices: Arc<CoalescedNotices>,
    send_timeout: Arc<AtomicU64>,
}

impl ReliableWriter {
    fn channel(send_timeout: u64) -> (Self, mpsc::Receiver<QueuedWrite>) {
        let (sender, receiver) = mpsc::channel(CONTROL_QUEUE + INTERNAL_QUEUE);
        (
            Self {
                sender,
                application: Arc::new(WriteBudget::new(CONTROL_QUEUE, RELIABLE_BYTES)),
                internal: Arc::new(WriteBudget::new(INTERNAL_QUEUE, INTERNAL_BYTES)),
                notices: Arc::new(CoalescedNotices::default()),
                send_timeout: Arc::new(AtomicU64::new(send_timeout)),
            },
            receiver,
        )
    }

    fn push(
        &self,
        budget: &Arc<WriteBudget>,
        payload: Payload,
        completion: Option<WriteCompletion>,
    ) -> ResultType<()> {
        let reservation = budget.reserve(payload.len())?;
        if let Err(error) = self.sender.try_send(QueuedWrite {
            payload,
            completion,
            reservation,
        }) {
            bail!("UDP session reliable writer unavailable: {error}");
        }
        Ok(())
    }

    pub(super) fn enqueue(&self, bytes: Vec<u8>) -> ResultType<()> {
        self.push(&self.application, Payload::Plain(bytes), None)
    }

    pub(super) fn enqueue_sealed(&self, bytes: Bytes) -> ResultType<()> {
        self.push(&self.application, Payload::Sealed(bytes), None)
    }

    pub(super) async fn send_confirmed(&self, bytes: Vec<u8>) -> ResultType<()> {
        let (completed, written) = oneshot::channel();
        self.push(&self.application, Payload::Plain(bytes), Some(completed))?;
        let deadline = self.send_timeout.load(Ordering::Acquire);
        timeout(
            Duration::from_millis(if deadline == 0 {
                CONNECT_TIMEOUT
            } else {
                deadline
            }),
            written,
        )
        .await
        .context("TCP control write timed out")?
        .context("TCP control writer stopped")?
        .map_err(hbb_common::anyhow::Error::msg)
    }

    pub(super) fn set_send_timeout(&self, ms: u64) {
        self.send_timeout.store(ms, Ordering::Release);
    }

    pub(super) fn control(
        &self,
        sid: SessionId,
        union: udp_media_control::Union,
    ) -> ResultType<()> {
        let bytes = encode_control(sid, union)?;
        if bytes.len() > CONTROL_LIMIT {
            bail!("UDP media internal control exceeds its limit");
        }
        self.push(&self.internal, Payload::Plain(bytes), None)
    }

    pub(super) fn notice(&self, sid: SessionId, notice: FrameNotice) -> ResultType<()> {
        let metadata = match notice {
            FrameNotice::Sent(frame) => frame.metadata,
            FrameNotice::Abandoned(metadata) => metadata,
        };
        if metadata.kind == MediaKind::Audio {
            return Ok(());
        }
        let union = udp_media_control::Union::Notice(serde_json::to_vec(&notice)?.into());
        if metadata.keyframe {
            return self.control(sid, union);
        }
        let key = (metadata.kind, metadata.display_id);
        let mut slots = self.notices.slots.lock().unwrap();
        if !slots.contains_key(&key) && slots.len() >= MAX_STREAMS {
            bail!("Too many UDP notice streams");
        }
        if slots.get(&key).is_none_or(|(previous, _)| {
            (previous.epoch, previous.frame_id) <= (metadata.epoch, metadata.frame_id)
        }) {
            slots.insert(key, (metadata, encode_control(sid, union)?));
        }
        drop(slots);
        self.notices.available.notify_one();
        Ok(())
    }
}

fn encode_control(sid: SessionId, union: udp_media_control::Union) -> ResultType<Vec<u8>> {
    let mut misc = Misc::new();
    misc.set_udp_media(UdpMediaControl {
        session_id: sid.0.to_vec().into(),
        union: Some(union),
        ..Default::default()
    });
    let mut message = Message::new();
    message.set_misc(misc);
    Ok(message.write_to_bytes()?)
}

pub(super) struct ReceivedPacket {
    bytes: BytesMut,
    charged: usize,
    budget: Arc<AtomicUsize>,
}

impl Drop for ReceivedPacket {
    fn drop(&mut self) {
        self.budget.fetch_sub(self.charged, Ordering::AcqRel);
    }
}

impl ReceivedPacket {
    pub(super) fn into_bytes(mut self) -> BytesMut {
        std::mem::take(&mut self.bytes)
    }
}

pub(super) struct ReliableTcp {
    pub(super) writer: ReliableWriter,
    pub(super) incoming: mpsc::Receiver<ReceivedPacket>,
    pub(super) limits: watch::Sender<Option<usize>>,
    pub(super) tasks: [JoinHandle<()>; 2],
}

impl ReliableTcp {
    pub(super) fn start(stream: FramedStream, failed: watch::Sender<Option<String>>) -> Self {
        let (writer, queued) = ReliableWriter::channel(stream.3);
        let (incoming, received) = mpsc::channel(CONTROL_QUEUE);
        let (limits, reader_limits) = watch::channel(None);
        let (reader, tcp_writer) = stream.into_split();
        let tasks = [
            tokio::spawn(tcp_write(
                tcp_writer,
                queued,
                writer.notices.clone(),
                writer.send_timeout.clone(),
                failed.clone(),
            )),
            tokio::spawn(tcp_read(reader, incoming, reader_limits, failed)),
        ];
        Self {
            writer,
            incoming: received,
            limits,
            tasks,
        }
    }
}

async fn tcp_write(
    mut writer: FramedStreamWriter,
    mut packets: mpsc::Receiver<QueuedWrite>,
    notices: Arc<CoalescedNotices>,
    send_timeout: Arc<AtomicU64>,
    failed: watch::Sender<Option<String>>,
) {
    loop {
        let (payload, completion, reservation) = tokio::select! {
            biased;
            packet = packets.recv() => {
                let Some(packet) = packet else { return; };
                (packet.payload, packet.completion, Some(packet.reservation))
            }
            _ = notices.available.notified() => {
                let Some(bytes) = notices.pop() else { continue; };
                (Payload::Plain(bytes), None, None)
            }
        };
        writer.set_send_timeout(send_timeout.load(Ordering::Acquire));
        let result = match payload {
            Payload::Plain(bytes) => writer.send_raw(bytes).await,
            Payload::Sealed(bytes) => writer.send_bytes(bytes).await,
        }
        .map_err(|error| format!("TCP writer failed: {error:#}"));
        drop(reservation);
        if let Some(completed) = completion {
            let _ = completed.send(result.clone());
        }
        if let Err(error) = result {
            fail(&failed, error);
            return;
        }
    }
}

async fn tcp_read(
    mut reader: FramedStreamReader,
    incoming: mpsc::Sender<ReceivedPacket>,
    mut limits: watch::Receiver<Option<usize>>,
    failed: watch::Sender<Option<String>>,
) {
    let budget = Arc::new(AtomicUsize::new(0));
    reader.set_max_packet_length(RELIABLE_BYTES);
    loop {
        tokio::select! {
            changed = limits.changed() => {
                if changed.is_err() { return; }
                if let Some(limit) = *limits.borrow_and_update() { reader.set_max_packet_length(limit.min(RELIABLE_BYTES)); }
            }
            bytes = reader.next() => match bytes {
                Some(Ok(bytes)) => {
                    let charged = bytes.len();
                    if !reserve(&budget, charged, RELIABLE_BYTES) {
                        fail(&failed, "TCP receive queue byte budget exhausted".into()); return;
                    }
                    match timeout(Duration::from_secs(1), incoming.send(ReceivedPacket { bytes, charged, budget: budget.clone() })).await {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => return,
                        Err(_) => { fail(&failed, "TCP receive queue admission timed out".into()); return; }
                    }
                }
                Some(Err(error)) => { fail(&failed, format!("TCP reader failed: {error}")); return; }
                None => { fail(&failed, "TCP peer closed".into()); return; }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::{
        direct_transport::udp_media::FrameDescriptor,
        message_proto::{message, misc},
    };
    use hbb_common::{
        sodiumoxide::crypto::secretbox::Key,
        tcp::Encrypt,
        tokio::{io::AsyncReadExt, net::TcpListener},
    };
    use std::future::ready;

    #[tokio::test]
    async fn writer_cancellation_refunds_queued_and_in_flight_admissions() {
        let (socket, mut peer) = tokio::io::duplex(1);
        let mut stream = FramedStream::from(socket, ([127, 0, 0, 1], 0).into());
        stream.set_key(Key([11; 32]));
        let (_, tcp_writer) = stream.into_split();
        let (mut writer, queue) = ReliableWriter::channel(0);
        writer.application = Arc::new(WriteBudget::new(3, 10));
        writer.enqueue(vec![1; 6]).unwrap();
        let (failed, _) = watch::channel(None);
        let task = tokio::spawn(tcp_write(
            tcp_writer,
            queue,
            writer.notices.clone(),
            writer.send_timeout.clone(),
            failed,
        ));
        timeout(Duration::from_secs(3), peer.read_u8())
            .await
            .unwrap()
            .unwrap();
        writer.enqueue(vec![2; 4]).unwrap();
        assert_eq!(
            writer.enqueue(vec![3]).unwrap_err().to_string(),
            "TCP reliable queue byte budget exhausted"
        );
        writer.enqueue(Vec::new()).unwrap();
        assert_eq!(
            writer.enqueue(Vec::new()).unwrap_err().to_string(),
            "TCP reliable queue is full"
        );
        writer
            .control(SessionId([1; 16]), udp_media_control::Union::Ready(true))
            .unwrap();

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        for _ in 0..2 {
            assert!(writer
                .enqueue(vec![0; 10])
                .unwrap_err()
                .to_string()
                .starts_with("UDP session reliable writer unavailable:"));
        }
    }

    #[tokio::test]
    async fn encrypted_writer_flushes_plain_and_sealed_payloads_in_order() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut client = FramedStream::new(address, None, 3000).await.unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        let mut peer = FramedStream::from_connected(socket, address);
        let key = Key([11; 32]);
        client.set_key(key.clone());
        peer.set_key(key.clone());
        let (failed, _) = watch::channel(None);
        let tcp = ReliableTcp::start(client, failed);
        tcp.writer.enqueue(b"first plain payload".to_vec()).unwrap();

        let confirmed = tcp
            .writer
            .send_confirmed(b"confirmed plain payload".to_vec());
        tokio::pin!(confirmed);
        tokio::select! {
            biased;
            _ = &mut confirmed => panic!("confirmation completed before the writer ran"),
            _ = ready(()) => {}
        }

        // Presealed input follows the caller's encryption sequence and does not advance the actor's.
        let mut seal = Encrypt::new(key);
        seal.enc(b"first plain payload");
        seal.enc(b"confirmed plain payload");
        tcp.writer
            .enqueue_sealed(seal.enc(b"already sealed").into())
            .unwrap();

        timeout(Duration::from_secs(3), confirmed)
            .await
            .unwrap()
            .unwrap();
        for expected in [
            &b"first plain payload"[..],
            &b"confirmed plain payload"[..],
            &b"already sealed"[..],
        ] {
            let actual = peer.next_timeout(3000).await.unwrap().unwrap();
            assert_eq!(&actual[..], expected);
        }
        for task in tcp.tasks {
            task.abort();
        }
    }

    #[test]
    fn coalesced_notice_keeps_a_newer_unsent_frame_watermark() {
        let (writer, _queued) = ReliableWriter::channel(0);
        let metadata = FrameMetadata {
            kind: MediaKind::Video,
            display_id: 0,
            epoch: 1,
            frame_id: 3,
            keyframe: false,
        };
        let sid = SessionId([1; 16]);
        writer
            .notice(sid, FrameNotice::Abandoned(metadata))
            .unwrap();
        for frame_id in [1, 2] {
            writer
                .notice(
                    sid,
                    FrameNotice::Sent(FrameDescriptor {
                        metadata: FrameMetadata {
                            frame_id,
                            ..metadata
                        },
                        total_size: 100,
                        fragment_count: 1,
                    }),
                )
                .unwrap();
        }
        let bytes = writer.notices.pop().unwrap();
        let message = Message::parse_from_bytes(&bytes).unwrap();
        let Some(message::Union::Misc(misc)) = message.union else {
            panic!("expected media control");
        };
        let Some(misc::Union::UdpMedia(control)) = misc.union else {
            panic!("expected media control");
        };
        let Some(udp_media_control::Union::Notice(bytes)) = control.union else {
            panic!("expected frame notice");
        };
        assert_eq!(
            serde_json::from_slice::<FrameNotice>(&bytes).unwrap(),
            FrameNotice::Abandoned(metadata)
        );
        assert!(writer.notices.pop().is_none());
    }
}
