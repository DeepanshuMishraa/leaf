//! Background document loader and runtime hook for the PDF/EPUB backend (`leaf-pdf`).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use image::RgbaImage;

use crate::doc::{Bookmark, Doc, Look, Source};

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct PdfOpenFailed {
    pub message: String,
}

pub struct Backend {
    pub open: fn(&Path) -> Result<Doc, PdfOpenFailed>,
    pub from_bytes: fn(&[u8], &str, &str) -> Result<Doc, PdfOpenFailed>,
}

static BACKEND: OnceLock<Backend> = OnceLock::new();

pub fn register_backend(backend: Backend) {
    let _ = BACKEND.set(backend);
}

pub fn open(path: &Path) -> Result<Doc, PdfOpenFailed> {
    let backend = BACKEND.get().ok_or_else(|| PdfOpenFailed {
        message: "PDF support is not initialized in this binary".into(),
    })?;
    (backend.open)(path)
}

pub fn from_bytes(bytes: &[u8], source_label: &str, title: &str) -> Result<Doc, PdfOpenFailed> {
    let backend = BACKEND.get().ok_or_else(|| PdfOpenFailed {
        message: "PDF support is not initialized in this binary".into(),
    })?;
    (backend.from_bytes)(bytes, source_label, title)
}

type Query = Box<dyn FnOnce(&dyn Source) + Send>;

#[derive(Clone)]
struct Worker {
    tx: Sender<Query>,
}

impl Worker {
    fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&dyn Source) -> T + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Box::new(move |source| {
                let _ = tx.send(read(source));
            }))
            .ok()?;
        rx.recv().ok()
    }
}

impl Source for Worker {
    fn page(&self, index: usize) -> Rc<str> {
        self.read(move |source| source.page(index).to_string())
            .unwrap_or_default()
            .into()
    }

    fn image_size(&self, id: &str) -> Option<(u32, u32)> {
        let id = id.to_owned();
        self.read(move |source| source.image_size(&id)).flatten()
    }

    fn decode(&self, id: &str, width: u32) -> Option<RgbaImage> {
        let id = id.to_owned();
        self.read(move |source| source.decode(&id, width)).flatten()
    }

    fn is_page(&self, id: &str) -> bool {
        let id = id.to_owned();
        self.read(move |source| source.is_page(&id))
            .unwrap_or(false)
    }

    fn look(&self) -> Option<Look> {
        self.read(|source| source.look()).flatten()
    }

    fn set_look(&self, look: Look) {
        self.read(move |source| source.set_look(look));
    }
}

/// What a background loader reads of the document itself and sends back to the
/// reader: its title, page count and bookmarks. Its source stays on the
/// loader's own thread.
type Loaded = (String, Option<usize>, Vec<Bookmark>);

pub struct Loading {
    ready: Receiver<Result<Loaded, PdfOpenFailed>>,
    worker: Worker,
}

impl Loading {
    /// Loads `path` with `load` in the background, for any document whose
    /// source must stay on the thread that made it.
    pub fn with(path: PathBuf, load: fn(&Path) -> Result<Doc, String>) -> Self {
        Self::spawn(move || load(&path).map_err(|message| PdfOpenFailed { message }))
    }

    pub fn spawn(load: impl FnOnce() -> Result<Doc, PdfOpenFailed> + Send + 'static) -> Self {
        let (ready, rx) = mpsc::channel();
        let (tx, queries) = mpsc::channel::<Query>();
        std::thread::spawn(move || {
            let mut doc = match load() {
                Ok(doc) => doc,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            if ready
                .send(Ok((
                    doc.title.clone(),
                    doc.page_count,
                    std::mem::take(&mut doc.bookmarks),
                )))
                .is_err()
            {
                return;
            }
            while let Ok(query) = queries.recv() {
                query(doc.source.as_ref());
            }
        });
        Self {
            ready: rx,
            worker: Worker { tx },
        }
    }

    pub fn poll(&self) -> Option<Result<Doc, PdfOpenFailed>> {
        match self.ready.try_recv() {
            Ok(result) => Some(result.map(|(title, page_count, bookmarks)| Doc {
                title,
                page_count,
                bookmarks,
                source: Box::new(self.worker.clone()),
            })),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(PdfOpenFailed {
                message: "The document loader stopped before returning a document".into(),
            })),
        }
    }
}
