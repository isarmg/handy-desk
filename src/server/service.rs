use super::*;
use crate::session_transport::{MediaSender, SharedVideoFrame};
use hbb_common::tokio::{sync::mpsc, time::Instant};
use std::{
    collections::HashSet,
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicUsize, Ordering},
    thread::{self, JoinHandle},
    time,
};

pub trait Service: Send + Sync {
    fn name(&self) -> String;
    fn on_subscribe(&self, sub: ConnInner);
    fn on_unsubscribe(&self, id: i32);
    fn is_subed(&self, id: i32) -> bool;
    fn join(&self);
    fn get_option(&self, opt: &str) -> Option<String>;
    fn set_option(&self, opt: &str, val: &str) -> Option<String>;
    fn ok(&self) -> bool;
}

pub trait Subscriber: Default + Send + Sync + 'static {
    fn id(&self) -> i32;
    fn send(&mut self, msg: Arc<Message>);
}

pub type Sender = mpsc::UnboundedSender<(Instant, Arc<Message>)>;
const AUDIO_QUEUE_CAPACITY: usize = 16;

#[derive(Clone, Default)]
pub struct ConnInner {
    id: i32,
    tx: Option<Sender>,
    tx_video: Option<Sender>,
    video_writer: Arc<Mutex<Option<MediaSender>>>,
    queued_audio: Arc<AtomicUsize>,
}

impl ConnInner {
    pub fn new(id: i32, tx: Option<Sender>, tx_video: Option<Sender>) -> Self {
        Self {
            id,
            tx,
            tx_video,
            video_writer: Default::default(),
            queued_audio: Default::default(),
        }
    }

    fn reserve_audio_slot(&self) -> bool {
        self.queued_audio
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < AUDIO_QUEUE_CAPACITY).then(|| count + 1)
            })
            .is_ok()
    }

    fn release_audio_slot(&self) {
        self.queued_audio.fetch_sub(1, Ordering::Relaxed);
    }

    // Return whether the legacy TCP queue requires a handoff acknowledgement.
    pub(super) fn send_video(
        &self,
        message: Arc<Message>,
        shared: Option<&SharedVideoFrame<'_>>,
    ) -> bool {
        let writer = self.video_writer.lock().unwrap();
        if let Some(writer) = writer.as_ref() {
            let _ = match shared {
                Some(frame) => writer.send_shared_video(frame),
                None => writer.send_video(message),
            };
            false
        } else {
            self.tx_video
                .as_ref()
                .is_some_and(|tx| tx.send((Instant::now(), message)).is_ok())
        }
    }
}

impl Subscriber for ConnInner {
    #[inline]
    fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    fn send(&mut self, msg: Arc<Message>) {
        // Send SwitchDisplay on the same channel as VideoFrame to avoid send order problems.
        let tx_by_video = match &msg.union {
            Some(message::Union::VideoFrame(_)) => true,
            Some(message::Union::Misc(misc)) => match &misc.union {
                Some(misc::Union::SwitchDisplay(_)) => true,
                _ => false,
            },
            _ => false,
        };
        if tx_by_video {
            self.send_video(msg, None);
        } else if let Some(tx) = self.tx.as_ref() {
            let audio = matches!(&msg.union, Some(message::Union::AudioFrame(_)));
            if audio && !self.reserve_audio_slot() {
                return;
            }
            let sent = tx.send((Instant::now(), msg));
            if audio && sent.is_err() {
                self.release_audio_slot();
            }
            allow_err!(sent);
        }
    }
}

#[derive(Default)]
pub struct ServiceInner<T: Subscriber + From<ConnInner>> {
    name: String,
    handle: Option<JoinHandle<()>>,
    subscribes: HashMap<i32, T>,
    new_subscribes: HashMap<i32, T>,
    active: bool,
    need_snapshot: bool,
    options: HashMap<String, String>,
}

pub trait Reset {
    fn reset(&mut self);
    fn init(&mut self) {}
}

pub struct ServiceTmpl<T: Subscriber + From<ConnInner>>(Arc<RwLock<ServiceInner<T>>>);
pub struct ServiceSwap<T: Subscriber + From<ConnInner>>(ServiceTmpl<T>);
pub type GenericService = ServiceTmpl<ConnInner>;
pub const HIBERNATE_TIMEOUT: u64 = 30;
pub const MAX_ERROR_TIMEOUT: u64 = 1_000;
pub const SERVICE_OPTION_VALUE_TRUE: &str = "1";
pub const SERVICE_OPTION_VALUE_FALSE: &str = "0";

#[derive(Clone)]
pub struct EmptyExtraFieldService {
    pub sp: GenericService,
}

impl Deref for EmptyExtraFieldService {
    type Target = ServiceTmpl<ConnInner>;

    fn deref(&self) -> &Self::Target {
        &self.sp
    }
}

impl DerefMut for EmptyExtraFieldService {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sp
    }
}

impl EmptyExtraFieldService {
    pub fn new(name: String, need_snapshot: bool) -> Self {
        Self {
            sp: GenericService::new(name, need_snapshot),
        }
    }
}

impl<T: Subscriber + From<ConnInner>> ServiceInner<T> {
    fn send_new_subscribes(&mut self, msg: Arc<Message>) {
        for s in self.new_subscribes.values_mut() {
            s.send(msg.clone());
        }
    }

    fn swap_new_subscribes(&mut self) {
        for (_, s) in self.new_subscribes.drain() {
            self.subscribes.insert(s.id(), s);
        }
        debug_assert!(self.new_subscribes.is_empty());
    }

    #[inline]
    fn has_subscribes(&self) -> bool {
        self.subscribes.len() > 0 || self.new_subscribes.len() > 0
    }
}

impl<T: Subscriber + From<ConnInner>> Service for ServiceTmpl<T> {
    #[inline]
    fn name(&self) -> String {
        self.0.read().unwrap().name.clone()
    }

    fn is_subed(&self, id: i32) -> bool {
        self.0.read().unwrap().subscribes.get(&id).is_some()
            || self.0.read().unwrap().new_subscribes.get(&id).is_some()
    }

    fn on_subscribe(&self, sub: ConnInner) {
        let mut lock = self.0.write().unwrap();
        if lock.subscribes.get(&sub.id()).is_some() {
            return;
        }
        #[cfg(all(windows, feature = "gpui-host", feature = "vram", feature = "hwcodec"))]
        if !lock.has_subscribes() {
            lock.options.remove(super::video_service::OPTION_VRAM_RUNTIME_FAILED);
        }
        if lock.need_snapshot {
            lock.new_subscribes.insert(sub.id(), sub.into());
        } else {
            lock.subscribes.insert(sub.id(), sub.into());
        }
    }

    fn on_unsubscribe(&self, id: i32) {
        let mut lock = self.0.write().unwrap();
        if let None = lock.subscribes.remove(&id) {
            lock.new_subscribes.remove(&id);
        }
    }

    fn join(&self) {
        self.0.write().unwrap().active = false;
        let handle = self.0.write().unwrap().handle.take();
        if let Some(handle) = handle {
            if let Err(e) = handle.join() {
                log::error!("Failed to join thread for service {}, {:?}", self.name(), e);
            }
        }
    }

    fn get_option(&self, opt: &str) -> Option<String> {
        self.0.read().unwrap().options.get(opt).cloned()
    }

    fn set_option(&self, opt: &str, val: &str) -> Option<String> {
        self.0
            .write()
            .unwrap()
            .options
            .insert(opt.to_string(), val.to_string())
    }

    #[inline]
    fn ok(&self) -> bool {
        let lock = self.0.read().unwrap();
        lock.active && lock.has_subscribes()
    }
}

impl<T: Subscriber + From<ConnInner>> Clone for ServiceTmpl<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Subscriber + From<ConnInner>> ServiceTmpl<T> {
    pub fn new(name: String, need_snapshot: bool) -> Self {
        Self(Arc::new(RwLock::new(ServiceInner::<T> {
            name,
            active: true,
            need_snapshot,
            ..Default::default()
        })))
    }

    #[inline]
    pub fn is_option_true(&self, opt: &str) -> bool {
        self.0
            .read()
            .unwrap()
            .options
            .get(opt)
            .map_or(false, |v| v == SERVICE_OPTION_VALUE_TRUE)
    }

    #[inline]
    pub fn set_option_bool(&self, opt: &str, val: bool) {
        if val {
            self.set_option(opt, SERVICE_OPTION_VALUE_TRUE);
        } else {
            self.set_option(opt, SERVICE_OPTION_VALUE_FALSE);
        }
    }

    #[cfg(feature = "gpui-host")]
    pub(super) fn subscriber_ids(&self) -> Vec<i32> {
        let state = self.0.read().unwrap();
        state
            .subscribes
            .keys()
            .chain(state.new_subscribes.keys())
            .copied()
            .collect()
    }

    #[inline]
    pub fn has_subscribes(&self) -> bool {
        self.0.read().unwrap().has_subscribes()
    }

    pub fn snapshot<F>(&self, callback: F) -> ResultType<()>
    where
        F: FnMut(ServiceSwap<T>) -> ResultType<()>,
    {
        if self.0.read().unwrap().new_subscribes.len() > 0 {
            log::info!("Call snapshot of {} service", self.name());
            let mut callback = callback;
            callback(ServiceSwap::<T>(self.clone()))?;
        }
        Ok(())
    }

    #[inline]
    pub fn send(&self, msg: Message) {
        self.send_shared(Arc::new(msg));
    }

    pub fn send_to(&self, msg: Message, id: i32) {
        if let Some(s) = self.0.write().unwrap().subscribes.get_mut(&id) {
            s.send(Arc::new(msg));
        }
    }

    pub fn send_to_others(&self, msg: Message, id: i32) {
        let msg = Arc::new(msg);
        let mut lock = self.0.write().unwrap();
        for (sid, s) in lock.subscribes.iter_mut() {
            if *sid != id {
                s.send(msg.clone());
            }
        }
    }

    pub fn send_shared(&self, msg: Arc<Message>) {
        let mut lock = self.0.write().unwrap();
        for s in lock.subscribes.values_mut() {
            s.send(msg.clone());
        }
    }

    pub fn send_without(&self, msg: Message, sub: i32) {
        let mut lock = self.0.write().unwrap();
        let msg = Arc::new(msg);
        for s in lock.subscribes.values_mut() {
            if sub != s.id() {
                s.send(msg.clone());
            }
        }
    }

    pub fn repeat<S, F, Svc>(svc: &Svc, interval_ms: u64, callback: F)
    where
        F: 'static + FnMut(Svc, &mut S) -> ResultType<()> + Send,
        S: 'static + Default + Reset,
        Svc: 'static + Clone + Send + DerefMut<Target = ServiceTmpl<T>>,
    {
        let interval = time::Duration::from_millis(interval_ms);
        let mut callback = callback;
        let sp = svc.clone();
        let thread = thread::spawn(move || {
            let mut state = S::default();
            let mut may_reset = false;
            while sp.active() {
                let now = time::Instant::now();
                if sp.has_subscribes() {
                    if !may_reset {
                        may_reset = true;
                        state.init();
                    }
                    if let Err(err) = callback(sp.clone(), &mut state) {
                        log::error!("Error of {} service: {}", sp.name(), err);
                        thread::sleep(time::Duration::from_millis(MAX_ERROR_TIMEOUT));
                        #[cfg(windows)]
                        crate::platform::windows::try_change_desktop();
                    }
                } else if may_reset {
                    state.reset();
                    may_reset = false;
                }
                let elapsed = now.elapsed();
                if elapsed < interval {
                    thread::sleep(interval - elapsed);
                }
            }
            log::info!("Service {} exit", sp.name());
        });
        svc.0.write().unwrap().handle = Some(thread);
    }

    pub fn run<F, Svc>(svc: &Svc, callback: F)
    where
        F: 'static + FnMut(Svc) -> ResultType<()> + Send,
        Svc: 'static + Clone + Send + DerefMut<Target = ServiceTmpl<T>>,
    {
        let sp = svc.clone();
        let mut callback = callback;
        let thread = thread::spawn(move || {
            let mut error_timeout = HIBERNATE_TIMEOUT;
            while sp.active() {
                if sp.has_subscribes() {
                    log::debug!("Enter {} service inner loop", sp.name());
                    let tm = time::Instant::now();
                    if let Err(err) = callback(sp.clone()) {
                        if let Some(reason) =
                            err.downcast_ref::<super::video_lifecycle::VideoRestart>()
                        {
                            #[cfg(windows)]
                            let ready = {
                                crate::platform::windows::try_change_desktop();
                                reason.retry_after_platform_update(
                                    crate::platform::windows::desktop_changed,
                                )
                            };
                            #[cfg(not(windows))]
                            let ready = {
                                let _ = reason;
                                true
                            };
                            if ready {
                                log::debug!("Reconfigure {} service: {}", sp.name(), err);
                                error_timeout = HIBERNATE_TIMEOUT;
                                continue;
                            }
                        }
                        log::error!("Error of {} service: {}", sp.name(), err);
                        if tm.elapsed() > time::Duration::from_millis(MAX_ERROR_TIMEOUT) {
                            error_timeout = HIBERNATE_TIMEOUT;
                        } else {
                            error_timeout *= 2;
                        }
                        if error_timeout > MAX_ERROR_TIMEOUT {
                            error_timeout = MAX_ERROR_TIMEOUT;
                        }
                        thread::sleep(time::Duration::from_millis(error_timeout));
                        #[cfg(windows)]
                        crate::platform::windows::try_change_desktop();
                    } else {
                        log::debug!("Exit {} service inner loop", sp.name());
                    }
                }
                thread::sleep(time::Duration::from_millis(HIBERNATE_TIMEOUT));
            }
            log::info!("Service {} exit", sp.name());
        });
        svc.0.write().unwrap().handle = Some(thread);
    }

    #[inline]
    pub fn active(&self) -> bool {
        self.0.read().unwrap().active
    }
}

impl<T: Subscriber + From<ConnInner>> ServiceSwap<T> {
    #[inline]
    pub fn send(&self, msg: Message) {
        self.send_shared(Arc::new(msg));
    }

    #[inline]
    pub fn send_shared(&self, msg: Arc<Message>) {
        (self.0).0.write().unwrap().send_new_subscribes(msg);
    }

    #[inline]
    pub fn has_subscribes(&self) -> bool {
        (self.0).0.read().unwrap().subscribes.len() > 0
    }
}

impl<T: Subscriber + From<ConnInner>> Drop for ServiceSwap<T> {
    fn drop(&mut self) {
        (self.0).0.write().unwrap().swap_new_subscribes();
    }
}

impl ServiceTmpl<ConnInner> {
    pub(super) fn publish_audio_format(&self, format: &Arc<Message>, refresh: bool) {
        if !refresh && self.0.read().unwrap().new_subscribes.is_empty() {
            return;
        }
        let mut state = self.0.write().unwrap();
        if refresh {
            for subscriber in state.subscribes.values_mut() {
                subscriber.send(format.clone());
            }
        }
        state.send_new_subscribes(format.clone());
        state.swap_new_subscribes();
    }

    pub fn send_video_frame(&self, msg: Message) -> HashSet<i32> {
        self.send_video_frame_shared(Arc::new(msg))
    }

    pub fn send_video_frame_shared(&self, msg: Arc<Message>) -> HashSet<i32> {
        let mut conn_ids = HashSet::new();
        let shared = SharedVideoFrame::new(&msg);
        let lock = self.0.read().unwrap();
        for s in lock.subscribes.values() {
            if s.send_video(msg.clone(), Some(&shared)) {
                conn_ids.insert(s.id());
            }
        }
        conn_ids
    }
}

#[cfg(test)]
mod subscriber_tests {
    use super::*;

    #[test]
    fn congested_peer_bounds_queued_audio_and_keeps_the_format_ordered() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut peer = ConnInner::new(1, Some(tx), None);
        let mut audio = Message::new();
        audio.set_audio_frame(AudioFrame::new());
        let audio = Arc::new(audio);
        let mut misc = Misc::new();
        misc.set_audio_format(AudioFormat::new());
        let mut format = Message::new();
        format.set_misc(misc);
        let format = Arc::new(format);

        for _ in 0..=AUDIO_QUEUE_CAPACITY {
            peer.send(audio.clone());
        }
        peer.send(format.clone());
        for _ in 0..AUDIO_QUEUE_CAPACITY {
            let (_, queued) = rx.try_recv().unwrap();
            assert!(Arc::ptr_eq(&queued, &audio));
            peer.release_audio_slot();
        }
        assert!(Arc::ptr_eq(&rx.try_recv().unwrap().1, &format));
        assert!(rx.try_recv().is_err());

        peer.send(audio.clone());
        assert!(Arc::ptr_eq(&rx.try_recv().unwrap().1, &audio));
        peer.release_audio_slot();
    }
}
