# Pursion Writes — Architecture

## Data flow

```
 disk (.md, UTF-8)
   │  Document::open / reload               (pursion-core)
   ▼
 Document { text: String, path, dirty, generation, disk hash }
   │  text  ──────────────────────────────►  NSTextStorage (initial string)
   │  Highlighter::highlight_all(text)      (pursion-style)
   ▼
 Restyle { range: Utf16Range, spans: Vec<StyleSpan> }
   │  app: reset `range` to body attributes, then apply each span in order
   ▼
 NSTextStorage attributes  ──►  NSTextView (TextKit 2) draws
```

Editing loop (main thread; `crates/pursion-writes/src/delegate.rs`):

1. User types; `NSTextStorage` changes.
2. `NSTextStorageDelegate textStorage:didProcessEditing:` (characters edited)
   gives `editedRange` + `changeInLength`. The app derives the replaced range
   in the old text (`editedRange.length - changeInLength`) and the inserted
   string, and calls `Document::replace_range(old_range, &inserted)` ->
   `TextEdit`. If that ever fails, the document is resynced from the view
   and fully re-highlighted.
3. `Highlighter::apply_edit(doc.text(), edit)` -> `Restyle` for the touched
   lines only; `styling::Styler::apply` sets the attributes directly in the
   delegate callback (AppKit allows attribute-only changes there). No nested
   `beginEditing/endEditing` inside the callback: a nested `endEditing`
   would run `processEditing` re-entrantly and reset the outer edit's
   range/delta. An `applying` flag makes the delegate ignore edits the app
   makes itself. Load/reload replace the whole text and restyle it inside
   one `beginEditing/endEditing` batch, outside the delegate.
4. `Autosaver::note_edit(now)`; a repeating `NSTimer` (250 ms) checks
   `should_save` and calls `Document::save()` (atomic write). Also saved on
   ⌘S, window close (`windowShouldClose:`, so Cancel keeps the window),
   app deactivation (quietly: never an alert) and quit. `CoreError::Conflict`
   (disk changed since we last read/wrote) shows an alert: "Keep Mine"
   (`save_overwriting`), "Reload from Disk" (`reload`) or "Cancel" (the
   Return-key default, since the alert can appear mid-typing). Before either
   destructive choice the losing text is written next to the file as
   `<name> (conflict YYYY-MM-DD HHMM).<ext>` (`Document::save_conflict_copy`).
   A cancelled conflict is latched (`Session::conflict`): autosave and the
   watcher do not ask again; ⌘S, close and quit do. Untitled documents are
   not autosaved; ⌘S, File > Open…, window close and quit ask
   (Save… / Don't Save / Cancel) before user edits could be lost.
   Every edit also compares `Document::utf16_len()` (O(1), maintained
   incrementally) with `NSTextStorage.length` and resyncs on a mismatch.
5. Writing modes (`overlay.rs`): one overlay pass owns every foreground
   override, applied as TextKit 2 rendering attributes
   (`NSTextLayoutManager add/removeRenderingAttribute`), never storage
   attributes, so modes never touch the document, its styling or undo.
   Rule: dimmed outside the focus range (Focus Mode), else the POS colour
   (enabled class), else no override. The pass runs synchronously on every
   selection change (so before the frame is drawn), plus a queued pass
   after each storage edit and on scroll.
   * Focus (⌘D): `focus_range` on the caret's paragraph only (`focus.rs`;
     long paragraphs windowed) -> dim `[0, focus)` and `[focus, len)`.
     Focus Mode also turns on typewriter centring while active.
   * Typewriter (⌘T, `typewriter.rs`): the caret line (TextKit 2 segment
     rect) is scrolled to the vertical centre with a 0.12 s ease-out clip
     view animation; the shell's typewriter insets let the first/last lines
     get there.
6. POS highlighting (`pos.rs`): `NLTagger` (lexical class) on the **main
   thread, on demand**: the edited paragraph, the focus range, and
   paragraphs scrolling into view (a set of tagged ranges moves with
   edits). A paragraph tags in well under 1 ms, so there is no snapshot /
   generation round trip and no stale-result flash while typing. Code
   spans, code blocks and URLs are marked by the styler's restyle with a
   `PursionSkipPartsOfSpeech` storage attribute and skipped.

Stats (⌥⌘I, `stats.rs`): a trailing debounce (0.15 s after the last edit
or selection change); a document over 64 KB is counted on a background
thread from a `String` snapshot and results are applied in request order.

Dictation (Edit › Start Dictation (Pursion), ⇧⌘D; `dictation.rs`,
`dictation/engine.rs`, `dictation/capsule.rs`): `SFSpeechRecognizer`
(on-device whenever the locale supports it, else Apple's servers after a
one-time question, `pursion.dictationAllowServer`; locale from Edit ›
Dictation Language, `pursion.dictationLocale`) fed by an `AVAudioEngine`
input tap through `SFSpeechAudioBufferRecognitionRequest`s
(`addsPunctuation`). The recognizer sits behind the `TranscriptSource`
trait; the self-test uses a fake. A session is a chain of *segments* (one
recognition task each, tasks stop at ~60 s): a segment ends after a 2 s
pause with words, at the first short pause after 45 s, or at 50 s; the
next request takes over the running tap *before* the old one gets
`endAudio`, so each buffer reaches exactly one request. A final result
(or an error) starts the next segment too. Finals are committed in
segment order, one per controller tick (0.25 s): `process_segment(≈200
UTF-16 units before the caret, raw, VoiceOptions)` (both options off for
non-English locales) -> `insertText:replacementRange:` at the end of the
selection, inside an explicit top-level undo group ("Undo Dictation"), so
it takes the normal edit path (storage delegate -> `Document` ->
highlighter -> autosave). Partial results show in the capsule and are
committed only as a fallback (a rotated segment with no final after 5 s,
the 2 s graceful-stop timeout, or a forced stop), so no words are lost;
only `Transcript::began` creates segments, and late events for committed
ones are ignored. The capsule sits at the
bottom centre of the editor (body font, greyed, two lines, pulsing caret-
blue dot). ⇧⌘D again, Esc and app deactivation stop gracefully (wait up to
2 s for the last final); note switch (`confirm_replace`), window close /
quit (`prepare_to_close`) and showing the preview (`Preview::show`) stop at
once, committing the words heard so far *before* the save. Deactivation
stops on purpose: speech in another app must not land in the note (as with
macOS dictation).

Preview (⌘R): `pursion_style::to_html(text)` -> fragment wrapped in a page
with the preview CSS -> `WKWebView` (the only web view in the app).

Switching notes (`AppDelegate::load`: library sidebar, Quick Open, Search,
⌘-click on a wiki link, New, Open…): caret to the start and scroll to the
top, text swapped and restyled, then `overlay::reset(true)` repaints the
Focus / Syntax Highlight overlay from scratch (language guessed again) and
re-centres the caret line; an open preview re-renders the new note from
the top. Opening a search match closes the preview so the selected match
shows in the editor. A font-size change (`set_font_size`) calls
`overlay::reset(false)` after the restyle (new line height: repaint and
re-centre).

Vault CRUD (pursion-core, no deletion: the app trashes via NSFileManager):
`create_note`, `rename_note`, `create_folder`, `rename_folder`, `move_item`
(notes and folders), `list()` (notes), `list_folders()` (all visible folders,
including empty ones), `notes_under(dir)` (re-index set). All names pass
`validate_name` (trim, NFC, no `/` `:` NUL leading `.`, <= 255 bytes) and all
paths are checked to stay inside the root, lexically and through symlinks.

Library: `Vault::list()` + `list_folders()` -> sidebar (a `RowList` built from `rel_path`; it
draws only the rows in the dirty rect). Watcher re-listings are numbered and
an older one landing late is dropped; the sidebar is rebuilt only when notes
are added, removed or renamed (a save only changes a modified time, which
just re-indexes), not while it is hidden (marked stale, rebuilt on show),
and a note switch only moves the highlight. Row titles are styled once per
name. Expanded folders and the selected row live in the library state, so
they survive re-listings.

Sidebar CRUD (`crud.rs`): ⌘N creates `Untitled.md` (`Untitled N.md`) on disk
in the selected folder (else the open note's), opens it and puts an inline
title field over its row; ⇧⌘N does the same for "Untitled Folder". Return
commits, Esc cancels, an invalid or taken name reverts with a note at the
foot of the sidebar. Field callbacks are deferred to the main queue and
numbered, so a late end-editing never commits a newer edit. Renames and
drag-and-drop moves go through `Vault::{rename_note, rename_folder,
move_item}`; when the open note is the item or inside it, its edits are
flushed first and `AppDelegate::document_relocated` follows the new path
(relocate + re-watch + window title), so the watcher never sees a deletion.
Move to Trash (context menu, ⌘⌫) uses `NSFileManager trashItemAtURL:`; a
folder holding notes asks first. Trashing the open note saves it, then
replaces the session with the next note of the same folder (or an empty
untitled page), so the missing-file path cannot recreate it. Every change
sends `IndexRequest::Rename` / `Remove` per affected note and re-lists the
library at once (a numbered listing, so an older watcher one is dropped).
Replacing the library drops the old index worker on a background thread
(its `Drop` joins after draining). Wiki links and search compare names
NFC-normalized (`pursion_search::links::fold_name`), so NFD file names
match.
First run (`onboarding.rs`): at launch, `PURSION_LIBRARY` (harnesses)
wins; else the remembered library if it is still a folder; else
`<Documents>/Pursion Writes` (a missing remembered library is not
overwritten in `pursion.libraryPath`, so it returns when it is back), created when missing by writing the starter
notes (`src/starter/*.md`, `create_new` writes) into a hidden sibling
folder and renaming it into place, so a first run is all or nothing and
never overwrites. When no file argument was opened, the launch note is
Welcome (first run), else `pursion.lastNote`, else Welcome, else the first
note, else the empty page (`empty_page.rs`: a non-editable cover over the
editor; any `load` removes it). Every `NSUserDefaults` access goes through
`prefs::defaults()` (`PURSION_DEFAULTS_SUITE` for tests). Title-bar
buttons (`titlebar.rs`): two `NSTitlebarAccessoryViewController`s (left:
sidebar; right: new note, Quick Open, dictation, preview); a local event
monitor fades them on keys typed into the editor and wakes them on mouse
moves; `Dictation::set_state` tints the microphone while listening.

Quick switcher (⌘O): `FuzzyMatcher::match_list(query, rel_paths)` on the
main thread (fast enough for thousands of paths). Full-text search (⌘⇧F):
`IndexWorker` request with reply callback.

## Offsets

All ranges crossing into the app are `Utf16Range` (UTF-16 code units, maps
1:1 to `NSRange`). Byte offsets stay inside pure crates. See
`pursion_core::text`.

## Threading model

| Thread | Owns | Talks to main via |
|---|---|---|
| Main (AppKit) | all `NS*` objects, `Document`, `Highlighter`, `Autosaver`, `FuzzyMatcher` | — |
| `notify` watcher thread | `VaultWatcher` callback | `dispatch2` main-queue async |
| `pursion-index` thread | `SearchIndex`, `LinkGraph` (`IndexWorker`) | reply callback -> main-queue async |
| AVFoundation audio thread | the dictation tap block (appends buffers to the current request behind a mutex; no AppKit) | — |
| Speech result queue (private serial `NSOperationQueue`) | recognition result handler (reduces results to `String`s) | `dictation::deliver` -> main-queue async |
| arbitrary (TCC replies) | speech / microphone permission callbacks | main-queue async |

Rules:

- AppKit only on main (`MainThreadMarker` required in the app crate).
- Never share a `Document` across threads; send `String` snapshots.
- Background results carry the `Document::generation()` they used; the main
  thread drops them if the document has moved on.
- External change: the open file's folder is watched non-recursively
  (`VaultWatcher::start_file`, which matches the file's own path whatever
  its extension and reports `Rescan` only on event overflow); events for the
  file are coalesced and hopped to the main queue ->
  `Document::check_external_change()`. `Unchanged` (incl. our own saves) is
  ignored; `Modified` reloads silently when clean, otherwise asks; `Deleted`
  first looks for the file among siblings that appeared meanwhile, by
  device + inode (`Document::locate_moved`: a Finder rename), and follows it
  (`relocate` + re-watch); otherwise it marks the text unsaved
  (`Session::missing`, edited dot) so close/quit recreate the file.
- Vault events also feed `IndexRequest::{Upsert, Remove, Rename}` (the app
  reads the file once and sends the text).

## Design tokens

One font family, one size. Weight is the only typographic variation.

| Token | Value | Notes |
|---|---|---|
| Font family | iA Writer Quattro S (default), Duo S, Mono S | Bundled in `Contents/Resources/fonts` (lowercase everywhere: `crates/pursion-writes/resources/fonts`, `bundle.sh` copies `resources/` verbatim) with `OFL.txt`; registered via `ATSApplicationFontsPath = fonts` in the bundle, else at runtime with `CTFontManagerRegisterFontsForURL` (process scope) from `Resources/fonts`, `<exe dir>/resources/fonts`, or (debug builds only) the crate's `resources/fonts`; system monospaced font is the fallback. The licence is shown read-only under Help › Acknowledgements… (acknowledgements.rs); the About panel carries no credit. |
| Font size | 17 pt (⌘= or ⌘+ / ⌘− / ⌘0, step 1 pt, range 13–28) | Headings same size, bold. |
| Measure | 64 characters | Body column width = 64 × advance of `0` in the body font; body column centered in the view. |
| Gutter | width of `###### ` in the body font (≈ 69 pt at 17 pt) | Reserved left of the body column for hanging markers. Text container width = measure + gutter (fixed, not tracking the view); `textContainerInset.width` = side − gutter where side = centred margin, side ≥ gutter + 24 pt (the column shrinks below that). See `crates/pursion-writes/src/layout.rs`. |
| Line height | 1.5 × font size | `NSParagraphStyle.lineHeightMultiple = 1.5`; paragraph spacing 0. |
| Body paragraph | indented by the gutter | `firstLineHeadIndent = headIndent = gutter` (`TextLayout::body_paragraph_style`, also the default/typing style). |
| Heading marker | hangs in the gutter | AppKit clamps negative indents to 0, so instead: heading level N gets `firstLineHeadIndent = gutter − width("#"×N + " ")`, `headIndent = gutter` (`TextLayout::heading_paragraph_style(N)`), so heading text aligns with body text. Other markers (list bullets, non-canonical `##  `) use `TextLayout::hanging_paragraph_style(marker, font)`. Apply to the whole paragraph. |
| Typewriter scroll | caret line at 50% of visible height | Toggle; off by default. `Editor::set_typewriter` sets vertical inset = visible height / 2 − line height / 2 (else 48 pt). Insets are recomputed on the clip view's `NSViewFrameDidChangeNotification` (resize, full screen, sidebar). |
| Sidebar width | 260 pt, slides over 200 ms ease-out | Hidden by default when window < 900 pt wide. |

Colours (light / dark follow `NSApp.effectiveAppearance`):

| Token | Light | Dark |
|---|---|---|
| Background | `#F7F7F5` | `#1B1B1B` |
| Text | `#1F1F1F` | `#D4D4D4` |
| Syntax (greyed markup, URLs, markers) | `#B0B0AC` | `#5C5C5C` |
| Focus-mode dimmed text | `#C8C8C4` | `#464646` |
| Caret (the only accent) | `#16A0F5` | `#2AAAFF` |
| Selection background | caret @ 22% alpha | caret @ 30% alpha |
| Code / quote background | none (same background) | none |
| POS adjective | `#B47B0D` | `#D9A441` |
| POS noun | `#C74A2A` | `#E87054` |
| POS adverb | `#B23CA4` | `#D772CA` |
| POS verb | `#1F7FBF` | `#55A9E6` |
| POS conjunction | `#14905A` | `#4CC28A` |

Caret width: 2 pt (iA-style thick caret), blinking per system setting.
`PursionTextView` (`text_view.rs`) widens and colours the macOS 14+
`NSTextInsertionIndicator` subviews after each caret update, and widens the
legacy `drawInsertionPointInRect:color:turnedOn:` rect (macOS 13 fallback).
