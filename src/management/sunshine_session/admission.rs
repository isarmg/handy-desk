use hbb_common::tokio::sync::Notify;
use std::{
    net::IpAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

pub(super) const TOTAL_LIMIT: usize = 64;
pub(super) const ADDRESS_LIMIT: usize = 16;

pub(super) struct Admission {
    pending: Mutex<Vec<(IpAddr, Arc<Entry>)>>,
}

struct Entry {
    evicted: AtomicBool,
    notify: Notify,
}

pub(super) struct Pending<'a> {
    admission: &'a Admission,
    entry: Arc<Entry>,
}

impl Admission {
    pub(super) const fn new() -> Self {
        Self {
            pending: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn admit(&self, ip: IpAddr) -> Option<Pending<'_>> {
        let mut pending = self.pending.lock().unwrap();
        if pending.iter().filter(|(address, _)| *address == ip).count() >= ADDRESS_LIMIT {
            return None;
        }
        if pending.len() >= TOTAL_LIMIT {
            // The oldest connection keeps its slot until it exits. New arrivals cannot each
            // evict another connection while that slot is still occupied.
            if let Some((_, oldest)) = pending.first() {
                if !oldest.evicted.swap(true, Ordering::AcqRel) {
                    oldest.notify.notify_one();
                }
            }
            return None;
        }
        let entry = Arc::new(Entry {
            evicted: AtomicBool::new(false),
            notify: Notify::new(),
        });
        pending.push((ip, entry.clone()));
        Some(Pending {
            admission: self,
            entry,
        })
    }

    #[cfg(test)]
    pub(super) fn count(&self) -> usize {
        self.pending.lock().unwrap().len()
    }
}

impl Pending<'_> {
    pub(super) async fn evicted(&self) {
        if !self.entry.evicted.load(Ordering::Acquire) {
            self.entry.notify.notified().await;
        }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.admission
            .pending
            .lock()
            .unwrap()
            .retain(|(_, entry)| !Arc::ptr_eq(entry, &self.entry));
    }
}
