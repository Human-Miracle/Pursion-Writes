//! Background indexing thread.
//!
//! The worker owns the [`SearchIndex`] and [`LinkGraph`]; nothing else touches
//! them. The app sends [`IndexRequest`]s; queries carry a reply callback that
//! runs **on the worker thread** — the app's callback must hop to the main
//! queue (`dispatch2`) before touching AppKit.
//!
//! Lifecycle: create with [`IndexWorker::spawn`]; dropping the handle closes
//! the channel and the thread exits after draining pending requests.

use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;

use crate::index::{SearchHit, SearchIndex};
use crate::links::{Backlink, LinkGraph};

type Reply<T> = Box<dyn FnOnce(T) + Send + 'static>;

/// Messages to the index worker.
pub enum IndexRequest {
    /// Index (or re-index) a note's text.
    Upsert { path: PathBuf, text: String },
    /// A note was deleted.
    Remove { path: PathBuf },
    /// A note was renamed.
    Rename { from: PathBuf, to: PathBuf },
    /// Full-text search.
    Search {
        query: String,
        limit: usize,
        reply: Reply<Vec<SearchHit>>,
    },
    /// Backlinks of a note.
    Backlinks {
        path: PathBuf,
        reply: Reply<Vec<Backlink>>,
    },
}

impl std::fmt::Debug for IndexRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Upsert { path, .. } => write!(f, "Upsert({})", path.display()),
            Self::Remove { path } => write!(f, "Remove({})", path.display()),
            Self::Rename { from, to } => {
                write!(f, "Rename({} -> {})", from.display(), to.display())
            }
            Self::Search { query, .. } => write!(f, "Search({query:?})"),
            Self::Backlinks { path, .. } => write!(f, "Backlinks({})", path.display()),
        }
    }
}

/// Handle to the background index thread.
#[derive(Debug)]
pub struct IndexWorker {
    tx: Option<Sender<IndexRequest>>,
    thread: Option<JoinHandle<()>>,
}

impl IndexWorker {
    /// Spawns the worker thread with an empty index.
    pub fn spawn() -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<IndexRequest>();
        let thread = std::thread::Builder::new()
            .name("pursion-index".into())
            .spawn(move || {
                let mut index = SearchIndex::new();
                let mut links = LinkGraph::new();
                for req in rx {
                    match req {
                        IndexRequest::Upsert { path, text } => {
                            index.upsert(&path, &text);
                            links.update(&path, &text);
                        }
                        IndexRequest::Remove { path } => {
                            index.remove(&path);
                            links.remove(&path);
                        }
                        IndexRequest::Rename { from, to } => {
                            index.rename(&from, &to);
                            links.remove(&from);
                            // Link graph re-learns `to` on its next Upsert.
                        }
                        IndexRequest::Search {
                            query,
                            limit,
                            reply,
                        } => {
                            reply(index.search(&query, limit));
                        }
                        IndexRequest::Backlinks { path, reply } => {
                            reply(links.backlinks(&path));
                        }
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    /// Queues a request. Returns `false` if the worker has died (e.g. panicked).
    pub fn send(&self, req: IndexRequest) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(req).is_ok())
    }
}

impl Drop for IndexWorker {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
