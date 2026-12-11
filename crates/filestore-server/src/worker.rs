//! The single worker thread. It owns the catalog connection and executes
//! every database job and scan in FIFO order, so a running scan has
//! exclusive access: queries submitted meanwhile wait behind it.
//!
//! Only `Shared` is touched from other threads: scan progress, cancellation
//! flags, the stop flag, and a snapshot of catalog info. None of it reads
//! the database.
//!
//! Once the server is stopping (`Handle::stop`), the worker starts nothing
//! new: a job not yet begun is refused, and a scan not yet begun stays
//! queued in the catalog, which the next start runs.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use filestore::query::{self, CatalogInfo};
use filestore::scan::{self, Hooks, Progress, RunOutcome};
use filestore::{Catalog, Error, Result};
use serde::Serialize;

pub type Job = Box<dyn FnOnce(&mut Worker) + Send>;

#[derive(Serialize, Clone, Default)]
pub struct Status {
    /// Progress of the running scan, if any.
    pub busy: Option<Progress>,
    pub queued: Vec<i64>,
    /// Increments whenever catalog data changes; clients refetch on change.
    pub data_version: u64,
    pub info: Option<CatalogInfo>,
    pub last_scan: Option<RunOutcome>,
    pub recovered: usize,
}

#[derive(Default)]
pub struct Shared {
    pub status: Mutex<Status>,
    pub cancel_running: AtomicBool,
    pub cancel_queued: Mutex<HashSet<i64>>,
    /// The server is stopping: nothing new starts, and a running scan is
    /// cancelled.
    pub stopping: AtomicBool,
}

/// What a job that the worker had not begun when the server began to stop
/// answers.
const STOPPING: &str = "the server is stopping; nothing was done, so send the request again once it has restarted";

pub struct Worker {
    pub cat: Catalog,
    shared: Arc<Shared>,
    jobs: Sender<Job>,
}

#[derive(Clone)]
pub struct Handle {
    jobs: Sender<Job>,
    pub shared: Arc<Shared>,
}

pub fn spawn(cat: Catalog) -> Result<Handle> {
    let (tx, rx) = channel::<Job>();
    let shared = Arc::new(Shared::default());
    shared.status.lock().unwrap().recovered = cat.recovered;
    let mut worker = Worker {
        cat,
        shared: shared.clone(),
        jobs: tx.clone(),
    };
    worker.changed();
    for id in scan::queued_scans(&worker.cat.conn)? {
        worker.enqueue_scan(id);
    }
    std::thread::Builder::new()
        .name("filestore-worker".into())
        .spawn(move || {
            for job in rx {
                // A panicking job must not take the only worker down with it.
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut worker)));
                if r.is_err() {
                    worker.recover_after_panic();
                }
            }
        })
        .map_err(|e| Error::io("starting the worker thread", e))?;
    Ok(Handle { jobs: tx, shared })
}

impl Handle {
    /// Run `f` on the worker and await its result.
    pub async fn call<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Worker) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.jobs
            .send(Box::new(move |w: &mut Worker| {
                // Begun after the stop: refused, with nothing done, so a
                // retry after the restart, with the same request ID or
                // not, is the first time it runs.
                let r = if w.shared.stopping.load(Ordering::SeqCst) { Err(Error::Conflict(STOPPING.into())) } else { f(w) };
                let _ = tx.send(r);
            }))
            .map_err(|_| Error::Conflict("the worker has stopped".into()))?;
        rx.await
            .map_err(|_| Error::Conflict("the worker dropped the request".into()))?
    }

    /// `call` for a job that only reads: when its request was abandoned
    /// before the worker reached it (the client went away, and the server
    /// dropped the handler that waited for the answer), it does nothing.
    /// Reads abandoned behind a scan would otherwise all run after it,
    /// holding up every request that came after them.
    pub async fn read<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Worker) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.jobs
            .send(Box::new(move |w: &mut Worker| {
                if tx.is_closed() {
                    return;
                }
                let r = if w.shared.stopping.load(Ordering::SeqCst) { Err(Error::Conflict(STOPPING.into())) } else { f(w) };
                let _ = tx.send(r);
            }))
            .map_err(|_| Error::Conflict("the worker has stopped".into()))?;
        rx.await
            .map_err(|_| Error::Conflict("the worker dropped the request".into()))?
    }

    pub fn status(&self) -> Status {
        self.shared.status.lock().unwrap().clone()
    }

    /// Begin to stop: from now on the worker starts no job and no scan, and
    /// the scan running now, if any, is cancelled. Returns its ID.
    pub fn stop(&self) -> Option<i64> {
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.cancel_running.store(true, Ordering::SeqCst);
        self.status().busy.map(|p| p.scan_id)
    }

    /// Request cancellation of a running or queued scan. Does not touch the
    /// database, so it takes effect while a scan holds the worker.
    pub fn cancel(&self, scan_id: i64) -> &'static str {
        let st = self.shared.status.lock().unwrap();
        if st.busy.as_ref().is_some_and(|p| p.scan_id == scan_id) {
            self.shared.cancel_running.store(true, Ordering::SeqCst);
            "running"
        } else if st.queued.contains(&scan_id) {
            self.shared.cancel_queued.lock().unwrap().insert(scan_id);
            "queued"
        } else {
            "not_found"
        }
    }
}

struct WorkerHooks<'a>(&'a Shared);

impl Hooks for WorkerHooks<'_> {
    fn progress(&self, p: &Progress) {
        self.0.status.lock().unwrap().busy = Some(p.clone());
    }

    fn cancelled(&self) -> bool {
        self.0.cancel_running.load(Ordering::SeqCst) || self.0.stopping.load(Ordering::SeqCst)
    }
}

impl Worker {
    /// Queue execution of a durable scan request behind current jobs.
    pub fn enqueue_scan(&mut self, id: i64) {
        self.shared.status.lock().unwrap().queued.push(id);
        let _ = self.jobs.send(Box::new(move |w: &mut Worker| w.run_scan(id)));
    }

    /// Record that catalog data changed.
    pub fn changed(&mut self) {
        let info = query::info(&self.cat).ok();
        let mut st = self.shared.status.lock().unwrap();
        st.data_version += 1;
        if info.is_some() {
            st.info = info;
        }
    }

    fn recover_after_panic(&mut self) {
        eprintln!("worker: a job panicked; continuing");
        let running = self.shared.status.lock().unwrap().busy.take().map(|p| p.scan_id);
        if let Some(id) = running {
            scan::abort_after_panic(&self.cat.conn, id);
        } else if !self.cat.conn.is_autocommit() {
            let _ = self.cat.conn.execute_batch("ROLLBACK");
        }
        self.shared.cancel_running.store(false, Ordering::SeqCst);
        self.changed();
    }

    fn run_scan(&mut self, id: i64) {
        if self.shared.stopping.load(Ordering::SeqCst) {
            // It stays queued in the catalog; the next start runs it.
            return;
        }
        self.shared.status.lock().unwrap().queued.retain(|q| *q != id);
        if self.shared.cancel_queued.lock().unwrap().remove(&id) {
            if let Err(e) = scan::cancel_queued(&self.cat.conn, id) {
                eprintln!("cancelling scan #{id}: {e}");
            }
            self.changed();
            return;
        }
        self.shared.cancel_running.store(false, Ordering::SeqCst);
        self.shared.status.lock().unwrap().busy = Some(Progress {
            scan_id: id,
            ..Default::default()
        });
        let result = scan::run(&self.cat, id, &WorkerHooks(&self.shared));
        match &result {
            Ok(r) => eprintln!(
                "scan #{id}: {}{}",
                r.outcome,
                r.error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()
            ),
            Err(e) => eprintln!("scan #{id}: {e}"),
        }
        {
            let mut st = self.shared.status.lock().unwrap();
            st.busy = None;
            st.last_scan = result.ok();
        }
        self.shared.cancel_running.store(false, Ordering::SeqCst);
        self.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;

    /// Poll `fut` once, so that its job is queued, and leave it pending.
    async fn queue<F: std::future::Future + Unpin>(fut: &mut F) {
        tokio::select! {
            biased;
            _ = fut => panic!("the job ran while the worker was held"),
            _ = tokio::task::yield_now() => {}
        }
    }

    #[tokio::test]
    async fn a_read_whose_request_was_abandoned_does_not_run() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/test-tmp");
        std::fs::create_dir_all(&base).unwrap();
        let tmp = tempfile::Builder::new().prefix("worker").tempdir_in(&base).unwrap();
        let root = tmp.path().join("files");
        std::fs::create_dir_all(&root).unwrap();
        Catalog::init(&tmp.path().join("catalog"), &root).unwrap();
        let h = spawn(Catalog::open(&tmp.path().join("catalog")).unwrap()).unwrap();
        // Hold the worker, as a scan does.
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let mut blocker = Box::pin(h.call(move |_| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        }));
        queue(&mut blocker).await;
        started_rx.recv().unwrap();
        // Three reads queued behind it, then abandoned: their clients went away.
        let ran = Arc::new(AtomicUsize::new(0));
        for _ in 0..3 {
            let ran = ran.clone();
            let mut read = Box::pin(h.read(move |_| {
                ran.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }));
            queue(&mut read).await;
        }
        // A read still awaited, and a mutation abandoned, both run.
        let ran_kept = ran.clone();
        let mut kept = Box::pin(h.read(move |_| {
            ran_kept.fetch_add(10, Ordering::SeqCst);
            Ok(())
        }));
        queue(&mut kept).await;
        let ran_call = ran.clone();
        let mut call = Box::pin(h.call(move |_| {
            ran_call.fetch_add(100, Ordering::SeqCst);
            Ok(())
        }));
        queue(&mut call).await;
        drop(call);
        release_tx.send(()).unwrap();
        blocker.await.unwrap();
        kept.await.unwrap();
        assert_eq!(ran.load(Ordering::SeqCst), 110, "the abandoned reads did not run; the rest did");
    }
}
