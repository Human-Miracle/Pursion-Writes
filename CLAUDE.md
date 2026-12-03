# Pursion Writes

A native macOS Markdown writing app in Rust, modeled on iA Writer's UI and
behaviour but with its own name and branding (never show iA logos or the iA
name in the UI; the font licence is shown under Help > Acknowledgements…,
and nothing else in the app names the foundry).

- App name: **Pursion Writes** · bundle id `com.pursion.writes` · minimum macOS 13
- Stack: Rust + `objc2` crates driving AppKit directly. Editor = `NSTextView`
  (TextKit 2 where feasible). No Swift, no web views except the HTML preview.
- Design: typography is the UI. One font family (iA Writer Quattro/Duo/Mono,
  SIL OFL, bundled with `OFL.txt`), ~64-character measure, generous line
  height, Markdown syntax visible but greyed, `#` marks hanging in the left
  margin, all text one size, blue caret as the only accent. Tokens live in
  `docs/ARCHITECTURE.md`; use them, don't invent new colours.

## Workspace layout

| Crate | Owns | May use `unsafe` / AppKit |
|---|---|---|
| `crates/pursion-core` | `Utf16Range` + offset helpers, `Document`, `atomic_write`, `Autosaver`, `Vault`, `VaultWatcher` | **No** |
| `crates/pursion-style` | `Highlighter` -> `StyleSpan`s, `focus_range`, `PosSpan` types, `to_html` | **No** |
| `crates/pursion-search` | `FuzzyMatcher`, `SearchIndex`, `LinkGraph`, `IndexWorker` thread | **No** |
| `crates/pursion-writes` | the app binary: AppKit UI, NLTagger, bundling | **Yes — the only one** |

Dependency direction: `writes -> {style, search} -> core`. Pure crates never
depend on `objc2*`. `unsafe_code = "deny"` is set workspace-wide and the app
crate opts out in its own `[lints]`. If a pure crate needs a platform
service, define a plain-Rust type/trait there and implement it in the app.

## Offset convention (important)

- Text is stored as UTF-8 `String`.
- **Every range that crosses into the app crate is a `pursion_core::Utf16Range`
  in UTF-16 code units** — it maps 1:1 to `NSRange`. Style spans, focus
  ranges, POS spans, search hits, fuzzy-match positions and edits from
  `NSTextStorage` all use it.
- Byte offsets are allowed only *inside* pure crates. Convert with
  `pursion_core::text::{utf16_to_byte, byte_to_utf16, utf16_range_to_bytes,
  byte_range_to_utf16, Utf16Cursor}`; never hand-roll conversions.
- Edits are `TextEdit { old: Utf16Range, new_len }`, relative to the text
  before the edit (= `NSTextStorage` `editedRange`/`changeInLength`).

## Conventions

- Edition 2021, shared versions in root `[workspace.dependencies]`; add a dep
  there first, then `dep.workspace = true` in the crate.
- Errors: each pure crate has one `thiserror` enum (`CoreError`, …) and a
  `Result<T>` alias. Return errors; don't log-and-continue in libraries.
- **No `unwrap`/`expect`/`panic!` in library code** (clippy warns). Tests may
  unwrap (`#![cfg_attr(test, allow(...))]` is set in each `lib.rs`). In the
  app crate, `expect` is acceptable only for programmer errors at startup
  (e.g. class registration), with a message.
- `todo!()` bodies mark unimplemented contracts; replace them, keep the
  signature and doc comment unless you also update every caller.
- Every `unsafe` block in the app crate gets a `// SAFETY:` comment.
- AppKit objects are touched on the main thread only (`MainThreadMarker`).
  Background work (watching, indexing, POS tagging) sends results back via
  the GCD main queue (`dispatch2`). Background results carry the
  `Document::generation()` they were computed from; drop stale ones.
- Pure crates require unit tests for every public function with real logic.
  Use `tempfile` for filesystem tests. Keep tests fast and hermetic.
- Keep it lean: no speculative traits/generics; one concrete type until a
  second implementation exists.
- Format with `cargo fmt`; keep `cargo clippy --workspace --all-targets` clean.

## Build & test

Rust is installed via rustup but is not on PATH by default:

```sh
source "$HOME/.cargo/env"
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --all
cargo run -p pursion-writes          # the app (bundle packaging comes later)
```

## Running & verifying the UI

- `cargo run -p pursion-writes -- path/to/file.md` opens a file; no argument
  shows the welcome text. `-NSRequiresAquaSystemAppearance YES` forces light.
- `screencapture` usually fails for agents (no Screen Recording permission).
  Use the app's self-snapshot instead:
  `PURSION_SNAPSHOT=/abs/out.png ./target/debug/pursion-writes &` then wait
  ~3 s, read the PNG, kill the process. It renders the window's content view
  (no titlebar, no caret).
- `PURSION_SNAPSHOT_DELAY=<seconds>` delays the capture (default 1).
- `PURSION_SELFTEST=1` drives real edits through the text view (insert,
  delete, undo, redo), checks the `Document` stays equal to the view and
  that the applied styling matches a fresh `highlight_all`, and prints
  `selftest: ...` lines. With a file argument it then runs lifecycle
  scenarios on that file (IME composition, conflicts and conflict copies,
  delete, rename via the watcher, untitled prompts on Open/close) with
  alerts answered from a script, and finally closes the window (the app
  quits). Lines ending in `FAIL` are failures. It writes, renames and
  deletes the file, so run it on a scratch copy in its own folder.
- Writing modes (View menu) take env overrides for snapshots (not
  persisted): `PURSION_FOCUS=sentence|paragraph`, `PURSION_TYPEWRITER=1`,
  `PURSION_POS=all|noun,verb,…`, `PURSION_CARET=<utf16 offset>`;
  `PURSION_OVERLAY_TIMING=1` logs each overlay pass;
  `PURSION_MODES_SELFTEST=1` checks the overlay rule, times 40 keystrokes
  per mode (budget 8 ms; try a 1 MB scratch file) and typewriter centring
  (`modes-selftest:` lines, `FAIL` = failure; it types into the file).
- File > Open… is ⌘⇧O (⌘O is reserved for the quick switcher); File > Save
  is ⌘S.
- Library harness (`library.rs`, `switcher.rs`, `search_panel.rs`):
  `PURSION_LIBRARY=<dir>` opens a folder as the library (sidebar shown);
  `PURSION_QUICKOPEN=<query>` / `PURSION_SEARCH=<query>` open the ⌘O / ⌘⇧F
  panels at launch and `PURSION_SNAPSHOT_PANEL=<png>` renders the panel (a
  separate window `PURSION_SNAPSHOT` does not capture);
  `PURSION_LIBRARY_SELFTEST=1` drives sidebar, watcher, wiki-link ⌘-click,
  Quick Open, search and New against the library (use a scratch copy).
  Shortcuts: ⌘N New Note, ⇧⌘N New Folder, ⌥⌘O Open Folder as Library…,
  ⌘O Quick Open, ⌘⇧F Search, ⌘⇧L sidebar. The last library is stored in
  `pursion.libraryPath`.
- CRUD harness (`crud.rs`, `crud_selftest.rs`): `PURSION_CRUD_SELFTEST=1`
  with `PURSION_LIBRARY=<scratch copy holding Ideas.md, Journal/2024.md,
  Journal/Today.md>` creates, renames, moves and trashes notes and folders
  through the sidebar paths (inline title field, context menu, ⌘⌫, drops)
  and checks the open document follows (`crud selftest:` lines, `FAIL` =
  failure). It really uses the Trash and empties only what it put there;
  `PURSION_CRUD_SNAPSHOTS=<dir>` writes `crud-*.png` along the way.
- Integration harness: `PURSION_INTEGRATION_SELFTEST=1` with
  `PURSION_LIBRARY=<scratch copy>` checks the menu bar against the shared
  shortcut map (`menu_selftest.rs`: dump, duplicates, missing/unmapped
  shortcuts, handlers, synthesized ⌘=/⌘+/⌘−/⌘0/⌘D/⌘T key events), then
  switches notes via library, Quick Open and Search with Focus / Syntax
  Highlight / Preview on, changes the font size with Focus on and checks
  the Focus/Typewriter interplay (`integration:` and `menu-selftest:`
  lines, `FAIL` = failure; it writes and removes `int-*.md`, then quits).
  `PURSION_SELFTEST=1` also runs the menu dump check.
- Dictation (`dictation.rs`, `dictation/`): `PURSION_SELFTEST=dictation`
  with a scratch file runs only the dictation scenario: a fake transcript
  source on a simulated clock (>60 s session with segment restarts),
  insertion, one undo step per segment, capsule, ⇧⌘D / Esc, stops on
  deactivation, note switch (writes `dict-other.md` next to the file),
  preview and window close (`dictation-selftest:` lines, `FAIL` =
  failure; the app quits). `PURSION_DICTATION_SNAPSHOT=<png>` also renders
  the capsule (and `<name>-long.png`, two lines). Real listening needs the
  bundle (`scripts/bundle.sh`; the usage descriptions are in Info.plist)
  and a person to grant microphone + speech recognition access.
  The scenario is re-runnable on the same scratch file.
- Formatting (`format_cmds.rs`, `format_selftest.rs`; pure logic in
  `pursion-style` `format.rs` / `paste.rs`): the Format menu acts through
  the text view (`applyFormat:` / `applyColor:`, item tags), Return / Tab
  continue and nest lists, a click on `[ ]` ticks it, ⌘V turns pasted HTML
  into Markdown (`html_to_markdown`; editor copies with `white-space: pre`
  stay plain), Paste as Plain Text ⌥⇧⌘V. Text colour is stored as
  `<span style="color:#RRGGBB">` (`SpanKind::Colored`). `formatbar.rs`
  docks the tools as a bottom title-bar accessory (never fades; Format >
  Hide Format Bar, `pursion.formatBar`). Pinned notes
  (`pursion.pinnedNotes`) are listed first in the sidebar.
  `PURSION_FORMAT_SELFTEST=1 <scratch file>` drives these through the real
  view (`format selftest:` lines, `FAIL` = failure; the app quits).
- Shortcut map (keep it in sync with `menu_selftest::SHORTCUTS`): File: New
  Note ⌘N, New Folder ⇧⌘N, Open… ⇧⌘O, Open Folder as Library… ⌥⌘O,
  Rename… (none), Save ⌘S, Close ⌘W. Sidebar (when it has the keyboard):
  Return renames, ⌘⌫ moves to the Trash, arrows move / fold. Edit: Start
  Dictation (Pursion) ⇧⌘D. Edit >
  Find: Find… ⌘F, Find Next ⌘G, Find Previous ⇧⌘G, Use Selection for Find
  ⌘E. View: Focus Mode ⌘D (Focus On: Sentence / Paragraph),
  Typewriter Mode ⌘T, Syntax Highlight submenu, Preview ⌘R, Bigger ⌘= / ⌘+,
  Smaller ⌘−, Actual Size ⌘0, Show Stats ⌥⌘I, Enter Full Screen ⌃⌘F. Format:
  Title ⇧⌘T, Heading ⇧⌘H, Subheading ⇧⌘J, Body ⇧⌘B, Monospaced ⇧⌘M, Bulleted
  ⇧⌘8, Numbered ⇧⌘9, Checklist ⇧⌘7, Block Quote ⌘', Bold ⌘B, Italic ⌘I,
  Strikethrough ⇧⌘X, Code ⇧⌘E, Indent ⌘], Outdent ⌘[, Insert Table ⌥⌘T, Text
  Color submenu. Go:
  Quick Open ⌘O, Search in Library ⇧⌘F, Toggle Library Sidebar ⇧⌘L.
  Help: Pursion Writes Guide (no shortcut; opens the library's
  `Getting Started/Keyboard Shortcuts.md`, rewriting it if deleted),
  Acknowledgements… (no shortcut; the bundled OFL licence).
- First run (`onboarding.rs`, `prefs.rs`, `titlebar.rs`, `empty_page.rs`):
  without a remembered library (or when it is gone; it stays
  remembered) the app opens `~/Documents/Pursion Writes`, creating it with the starter notes in
  `src/starter/` (never overwriting); it opens Welcome (first run) or the
  last note (`pursion.lastNote`), sidebar visible. Any `PURSION_*` harness
  variable disables that unless `PURSION_DOCUMENTS_DIR` is set, so
  harnesses never touch a real library. Test overrides:
  `PURSION_DEFAULTS_SUITE=<name or /abs/path>` (all settings go to that
  `NSUserDefaults` suite; an absolute path is a plist file) and
  `PURSION_DOCUMENTS_DIR=<dir>` (instead of `~/Documents`). **Always set
  both when running any harness**, so the real preferences
  (`com.pursion.writes`) and Documents stay untouched.
  `PURSION_ONBOARDING_SELFTEST=fresh` (empty scratch dirs) checks the
  starter library, Welcome, sidebar, title-bar buttons (fade, mic tint),
  Help › Guide and the empty states; `=again` (same dirs, second launch)
  checks nothing was duplicated or overwritten and the last note reopened
  (`onboarding selftest:` lines, `FAIL` = failure; it quits).
  `PURSION_ONBOARDING_SNAPSHOTS=<dir>` writes `fresh.png` / `again.png` /
  `empty.png`; `PURSION_SNAPSHOT_FRAME=1` makes `PURSION_SNAPSHOT` include
  the title bar.
- `PURSION_ACKNOWLEDGEMENTS_SNAPSHOT=<png>` opens Help > Acknowledgements…
  at launch and writes that window to the PNG.
- Startup logs on stderr report the body font and `TextKit 2`. Never call
  `-[NSTextView layoutManager]`: it silently drops the view to TextKit 1.

## Commits

- Subject: `<scope>: <imperative summary>` (≤ 72 chars), scope is `core`,
  `style`, `search`, `app`, `docs`, `build` or `workspace`.
  e.g. `style: hang heading markers in left margin`.
- Body (optional): why, not what. Wrap at 72.
- End with the trailer the session tells you to use, e.g.
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Never commit with a failing build, tests or clippy errors.

## Docs

- `docs/ARCHITECTURE.md` — data flow, threading model, design tokens.

- AppKit/objc2 pitfalls: see docs/OBJC2_NOTES.md before editing pursion-writes.
