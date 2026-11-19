//! Search in Library (⌘⇧F): the same floating panel as Quick Open, with
//! two-line rows (note title and path, then the matching line with the match
//! in bold). Queries go to the library's `IndexWorker`; its reply arrives on
//! the worker thread and is hopped to the main queue, where a sequence
//! number drops answers to queries the user has already typed past.
//! Return opens the note with the match selected.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use dispatch2::DispatchQueue;
use pursion_search::{IndexRequest, SearchHit};

use objc2::MainThreadOnly;

use crate::delegate::{with_app, AppDelegate};
use crate::library;
use crate::palette::{styled, Faces, Handlers, Key, Palette, Row, RowStyle};

const ROW_HEIGHT: f64 = 54.0;
const MAX_VISIBLE_ROWS: usize = 6;
const MAX_HITS: usize = 200;
const FONT_SIZE: f64 = 14.0;

/// Env var: open the search panel at launch with this query (dev harness).
pub const ENV_QUERY: &str = "PURSION_SEARCH";

struct Panel {
    palette: Palette,
    faces: Faces,
    /// Increments per query; replies carry the number they were sent with.
    seq: Cell<u64>,
    hits: RefCell<Vec<SearchHit>>,
    /// Query the current rows answer (for "no results" text).
    answered: RefCell<String>,
}

thread_local! {
    static PANEL: RefCell<Option<Rc<Panel>>> = const { RefCell::new(None) };
}

fn panel() -> Option<Rc<Panel>> {
    PANEL.with(|p| p.borrow().clone())
}

/// ⌘⇧F. `query` pre-fills the field (and searches at once).
pub fn show(app: &AppDelegate, query: Option<&str>) {
    if !library::require_library(app) {
        return;
    }
    let Some(panel) = ensure(app) else { return };
    let query = query
        .map(str::to_owned)
        .unwrap_or_else(|| panel.palette.query());
    panel.palette.show(app.window(), &query);
    panel.run(&query);
}

fn ensure(app: &AppDelegate) -> Option<Rc<Panel>> {
    if let Some(existing) = panel() {
        return Some(existing);
    }
    let colors = library::palette_colors()?;
    let handlers = Handlers {
        on_change: Box::new(|query| {
            if let Some(p) = panel() {
                p.run(&query);
            }
        }),
        on_key: Box::new(|key| with_app(|app| on_key(app, key))),
        on_resign: Box::new(|| {
            if let Some(p) = panel() {
                if !p.palette.keep_open() {
                    p.palette.hide();
                }
            }
        }),
    };
    let palette = Palette::new(
        app.mtm(),
        "Search all notes…",
        RowStyle::TwoLine,
        ROW_HEIGHT,
        MAX_VISIBLE_ROWS,
        colors,
        handlers,
    );
    let rc = Rc::new(Panel {
        palette,
        faces: Faces::new(FONT_SIZE),
        seq: Cell::new(0),
        hits: RefCell::new(Vec::new()),
        answered: RefCell::new(String::new()),
    });
    rc.palette.list().set_on_click(|index, _| {
        if let Some(p) = panel() {
            p.palette.list().select(Some(index));
        }
        with_app(open_selected);
    });
    PANEL.with(|p| *p.borrow_mut() = Some(Rc::clone(&rc)));
    Some(rc)
}

fn on_key(app: &AppDelegate, key: Key) {
    let Some(p) = panel() else { return };
    match key {
        Key::Up => p.palette.list().move_selection(-1),
        Key::Down => p.palette.list().move_selection(1),
        Key::PageUp => p
            .palette
            .list()
            .move_selection(-(MAX_VISIBLE_ROWS as isize)),
        Key::PageDown => p.palette.list().move_selection(MAX_VISIBLE_ROWS as isize),
        Key::Return => open_selected(app),
        Key::Escape => {
            p.palette.hide();
            focus_editor(app);
        }
    }
}

fn focus_editor(app: &AppDelegate) {
    if let (Some(editor), Some(window)) = (app.editor(), app.window()) {
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(&editor.text_view));
    }
}

fn open_selected(app: &AppDelegate) {
    let Some(p) = panel() else { return };
    let hit = p
        .palette
        .list()
        .selected()
        .and_then(|row| p.hits.borrow().get(row).cloned());
    p.palette.hide();
    match hit {
        Some(hit) => {
            if let Some(window) = app.window() {
                window.makeKeyAndOrderFront(None);
            }
            library::open_note(app, &hit.path, Some(hit.range));
        }
        None => focus_editor(app),
    }
}

impl Panel {
    /// Sends `query` to the index worker; the answer re-enters through
    /// [`deliver`] on the main queue.
    fn run(&self, query: &str) {
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        if query.trim().is_empty() {
            self.show_hits(query, Vec::new());
            return;
        }
        let Some(worker) = library::index_worker() else {
            self.show_hits(query, Vec::new());
            return;
        };
        let asked = query.to_owned();
        let sent = worker.send(IndexRequest::Search {
            query: query.to_owned(),
            limit: MAX_HITS,
            reply: Box::new(move |hits| {
                DispatchQueue::main().exec_async(move || deliver(seq, asked, hits));
            }),
        });
        if !sent {
            self.show_hits(query, Vec::new());
        }
    }

    fn show_hits(&self, query: &str, hits: Vec<SearchHit>) {
        let root = library::library_root();
        let colors = self.palette.colors();
        let mut rows: Vec<Row> = hits
            .iter()
            .map(|hit| {
                let (title, location) = describe(&hit.path, root.as_deref());
                let secondary = styled(
                    &hit.snippet,
                    &self.faces,
                    &colors.dim,
                    &colors.text,
                    &[(hit.snippet_range.start, hit.snippet_range.len())],
                );
                Row {
                    indent: 0.0,
                    glyph: None,
                    primary: styled(
                        &format!("{title}{location}  ·  line {}", hit.line + 1),
                        &self.faces,
                        &colors.dim,
                        &colors.text,
                        &[(0, title.encode_utf16().count())],
                    ),
                    secondary: Some(secondary),
                }
            })
            .collect();
        if rows.is_empty() && !query.trim().is_empty() {
            rows.push(Row {
                indent: 0.0,
                glyph: None,
                primary: styled("No matches", &self.faces, &colors.dim, &colors.dim, &[]),
                secondary: None,
            });
        }
        let selected = (!hits.is_empty()).then_some(0);
        *self.answered.borrow_mut() = query.to_owned();
        *self.hits.borrow_mut() = hits;
        self.palette.set_rows(rows, selected);
    }
}

/// A reply arrived (main thread); ignored when a newer query was sent.
fn deliver(seq: u64, query: String, hits: Vec<SearchHit>) {
    let Some(p) = panel() else { return };
    if p.seq.get() != seq {
        return;
    }
    p.show_hits(&query, hits);
}

/// `(title, location)` for a hit's note: the file stem and `"  ·  folder"`
/// relative to the library root (empty for notes at the root).
fn describe(path: &Path, root: Option<&Path>) -> (String, String) {
    let title = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = path
        .parent()
        .and_then(|d| root.and_then(|r| d.strip_prefix(r).ok()))
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    (
        title,
        if dir.is_empty() {
            String::new()
        } else {
            format!("  ·  {dir}")
        },
    )
}

/// Hit count of the current results (self-checks).
pub fn hit_count() -> usize {
    panel().map_or(0, |p| p.hits.borrow().len())
}

/// Presses Return on the highlighted hit (self-checks).
pub fn press_return(app: &AppDelegate) {
    open_selected(app);
}

/// Opens the panel and runs `query` (self-checks and harness).
pub fn show_for_harness(app: &AppDelegate, query: &str, keep_open: bool) {
    show(app, Some(query));
    if let Some(p) = panel() {
        p.palette.set_keep_open(keep_open);
    }
}

/// `PURSION_SEARCH=<query>` opens the search panel shortly after launch and
/// keeps it up for the snapshot harness (`PURSION_SNAPSHOT_PANEL`).
pub fn schedule_from_env() {
    let Some(query) = std::env::var(ENV_QUERY).ok() else {
        return;
    };
    crate::library_selftest::after_closure(0.5, move || {
        with_app(|app| show_for_harness(app, &query, true));
    });
    crate::library_selftest::snapshot_view_later("PURSION_SNAPSHOT_PANEL", 1.4, || {
        panel().and_then(|p| p.palette.panel.contentView())
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn describe_gives_title_and_relative_folder() {
        let root = Path::new("/lib");
        assert_eq!(
            describe(Path::new("/lib/Projects/old/Plan.md"), Some(root)),
            ("Plan".to_owned(), "  ·  Projects/old".to_owned())
        );
        assert_eq!(
            describe(Path::new("/lib/Plan.md"), Some(root)),
            ("Plan".to_owned(), String::new())
        );
    }
}
