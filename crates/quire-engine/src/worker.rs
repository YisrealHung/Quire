use crate::document::PdfDocument;
use crate::error::{PdfError, Result};
use crate::renderer::{RenderOptions, RenderedPage, render_page};
use lru::LruCache;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct RenderKey {
    pub page_index: usize,
    pub dpi_tenths: u32,
}

impl RenderKey {
    pub fn new(page_index: usize, dpi: f32) -> Self {
        Self {
            page_index,
            dpi_tenths: (dpi.max(1.0) * 10.0).round() as u32,
        }
    }
}

enum WorkerCommand {
    Render {
        page_index: usize,
        opts: RenderOptions,
        reply: mpsc::Sender<Result<Arc<RenderedPage>>>,
    },
    CacheLen {
        reply: mpsc::Sender<usize>,
    },
    Shutdown,
}

/// Folio-Flow-inspired background render worker with an LRU page cache.
///
/// Keeps all PDF parsing and rasterization off the UI thread so future GUI
/// frontends (e.g. `iced` in Phase 5) only submit render requests and draw
/// returned bitmaps.
pub struct RenderWorker {
    tx: Mutex<mpsc::Sender<WorkerCommand>>,
    handle: Option<JoinHandle<()>>,
}

impl RenderWorker {
    pub fn spawn(doc: Arc<PdfDocument>, cache_capacity: usize) -> Self {
        let cap = NonZeroUsize::new(cache_capacity.max(1)).expect("capacity >= 1");
        let (tx, rx) = mpsc::channel::<WorkerCommand>();

        let handle = thread::Builder::new()
            .name("quire-render-worker".to_string())
            .spawn(move || {
                let mut cache: LruCache<RenderKey, Arc<RenderedPage>> = LruCache::new(cap);
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        WorkerCommand::Render {
                            page_index,
                            opts,
                            reply,
                        } => {
                            let key = RenderKey::new(page_index, opts.dpi);
                            let result = if let Some(cached) = cache.get(&key) {
                                Ok(Arc::clone(cached))
                            } else {
                                render_page(&doc, page_index, &opts).map(|page| {
                                    let arc = Arc::new(page);
                                    cache.put(key, Arc::clone(&arc));
                                    arc
                                })
                            };
                            let _ = reply.send(result);
                        }
                        WorkerCommand::CacheLen { reply } => {
                            let _ = reply.send(cache.len());
                        }
                        WorkerCommand::Shutdown => break,
                    }
                }
            })
            .expect("failed to spawn quire render worker thread");

        Self {
            tx: Mutex::new(tx),
            handle: Some(handle),
        }
    }

    pub fn request_render(
        &self,
        page_index: usize,
        opts: RenderOptions,
    ) -> Result<Arc<RenderedPage>> {
        let (reply_tx, reply_rx) = mpsc::channel();
        let tx = self
            .tx
            .lock()
            .map_err(|_| PdfError::Render("render worker mutex poisoned".to_string()))?;
        tx.send(WorkerCommand::Render {
            page_index,
            opts,
            reply: reply_tx,
        })
        .map_err(|_| PdfError::Render("render worker thread disconnected".to_string()))?;
        drop(tx);
        reply_rx
            .recv()
            .map_err(|_| PdfError::Render("render worker dropped reply".to_string()))?
    }

    pub fn cache_len(&self) -> usize {
        let (reply_tx, reply_rx) = mpsc::channel();
        let Ok(tx) = self.tx.lock() else {
            return 0;
        };
        if tx
            .send(WorkerCommand::CacheLen { reply: reply_tx })
            .is_err()
        {
            return 0;
        }
        drop(tx);
        reply_rx.recv().unwrap_or(0)
    }
}

impl Drop for RenderWorker {
    fn drop(&mut self) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(WorkerCommand::Shutdown);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
