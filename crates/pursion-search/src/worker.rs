//! Background indexing thread.
//!
//! The worker owns the [`SearchIndex`] and [`LinkGraph`]; nothing else touches
//! them. The app sends [`IndexRequest`]s; queries carry a reply callback that
//! runs **on the worker thread** — the app's callback must hop to the main
//! queue (`dispatch2`) before touching AppKit. A reply callback that panics
//! is contained (`catch_unwind`): the worker and its index keep running.
//!
//! Lifecycle: create with [`IndexWorker::spawn`]; dropping the handle closes
//! the channel and the thread exits after draining pending requests.

use std::panic::{self, AssertUnwindSafe};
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
                            links.rename(&from, &to);
                        }
                        IndexRequest::Search {
                            query,
                            limit,
                            reply,
                        } => {
                            run_reply(reply, index.search(&query, limit));
                        }
                        IndexRequest::Backlinks { path, reply } => {
                            run_reply(reply, links.backlinks(&path));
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

/// Runs an app-supplied reply callback without letting a panic in it kill
/// the worker thread (which would silently stop all indexing).
fn run_reply<T>(reply: Reply<T>, value: T) {
    // AssertUnwindSafe: the callback owns everything it captured and the
    // worker's own state is not touched by it.
    if panic::catch_unwind(AssertUnwindSafe(move || reply(value))).is_err() {
        eprintln!("pursion-index: a reply callback panicked; continuing");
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::mpsc;

    fn search(w: &IndexWorker, q: &str) -> Vec<SearchHit> {
        let (tx, rx) = mpsc::channel();
        assert!(w.send(IndexRequest::Search {
            query: q.into(),
            limit: 50,
            reply: Box::new(move |h| {
                let _ = tx.send(h);
            }),
        }));
        rx.recv().unwrap()
    }

    fn backlinks(w: &IndexWorker, p: &str) -> Vec<Backlink> {
        let (tx, rx) = mpsc::channel();
        assert!(w.send(IndexRequest::Backlinks {
            path: p.into(),
            reply: Box::new(move |h| {
                let _ = tx.send(h);
            }),
        }));
        rx.recv().unwrap()
    }

    fn upsert(w: &IndexWorker, p: &str, t: &str) {
        assert!(w.send(IndexRequest::Upsert {
            path: p.into(),
            text: t.into(),
        }));
    }

    #[test]
    fn handles_every_request_without_panicking() {
        let w = IndexWorker::spawn().unwrap();
        upsert(&w, "/v/a.md", "hello [[b]]");
        upsert(&w, "/v/b.md", "world");
        assert_eq!(search(&w, "hello").len(), 1);
        assert_eq!(backlinks(&w, "/v/b.md").len(), 1);

        assert!(w.send(IndexRequest::Rename {
            from: "/v/a.md".into(),
            to: "/v/c.md".into(),
        }));
        // Search and links follow the rename.
        assert_eq!(search(&w, "hello")[0].path, Path::new("/v/c.md"));
        let bl = backlinks(&w, "/v/b.md");
        assert_eq!(bl.len(), 1);
        assert_eq!(bl[0].from, Path::new("/v/c.md"));

        assert!(w.send(IndexRequest::Remove {
            path: "/v/c.md".into(),
        }));
        assert!(search(&w, "hello").is_empty());
        assert!(backlinks(&w, "/v/b.md").is_empty());

        // Unknown paths are no-ops.
        assert!(w.send(IndexRequest::Remove {
            path: "/nope.md".into(),
        }));
        assert!(w.send(IndexRequest::Rename {
            from: "/nope.md".into(),
            to: "/nope2.md".into(),
        }));
        assert_eq!(search(&w, "world").len(), 1);
    }

    #[test]
    fn panicking_reply_does_not_kill_the_worker() {
        let w = IndexWorker::spawn().unwrap();
        upsert(&w, "/v/a.md", "hello [[b]]");
        assert!(w.send(IndexRequest::Search {
            query: "hello".into(),
            limit: 5,
            reply: Box::new(|_| panic!("callback bug")),
        }));
        assert!(w.send(IndexRequest::Backlinks {
            path: "/v/b.md".into(),
            reply: Box::new(|_| panic!("callback bug")),
        }));
        // The worker is still alive and answers.
        assert_eq!(search(&w, "hello").len(), 1);
        assert_eq!(backlinks(&w, "/v/b.md").len(), 1);
    }

    #[test]
    fn drop_joins_thread() {
        let w = IndexWorker::spawn().unwrap();
        upsert(&w, "/v/a.md", "x");
        drop(w);
    }
}
