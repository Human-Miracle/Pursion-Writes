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

Editing loop (main thread):

1. User types; `NSTextStorage` changes.
2. `NSTextStorageDelegate textStorage:didProcessEditing:` (characters edited)
   gives `editedRange` + `changeInLength`. The app derives the replaced range
   in the old text and the inserted string, and calls
   `Document::replace_range(old_range, &inserted)` -> `TextEdit`.
3. `Highlighter::apply_edit(doc.text(), edit)` -> `Restyle` for the touched
   lines only. The app applies attributes inside `beginEditing/endEditing`
   (attribute-only changes do not re-enter step 2's character path).
4. `Autosaver::note_edit(now)`; a repeating `NSTimer` (250 ms) checks
   `should_save` and calls `Document::save()` (atomic write).
5. Focus mode: on selection change, `focus_range(text, caret, unit)` gives
   the undimmed range; everything else gets the dimmed foreground colour
   (applied as temporary layout attributes / rendering attributes so it never
   touches the document's styling).
6. POS highlighting: app runs `NLTagger` (lexical class) off the main
   thread on a text snapshot tagged with `generation`; converts tags with
   `PartOfSpeech::from_nl_tag`; applies `PosSpan`s as rendering attributes if
   the generation still matches.

Preview (⌘R): `pursion_style::to_html(text)` -> fragment wrapped in a page
with the preview CSS -> `WKWebView` (the only web view in the app).

Library: `Vault::list()` -> sidebar (`NSOutlineView` built from `rel_path`).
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
| GCD background queue | NLTagger POS pass on a text snapshot | main-queue async, `generation`-checked |

Rules:

- AppKit only on main (`MainThreadMarker` required in the app crate).
- Never share a `Document` across threads; send `String` snapshots.
- Background results carry the `Document::generation()` they used; the main
  thread drops them if the document has moved on.
- External change: watcher event -> main thread ->
  `Document::check_external_change()`. `Unchanged` (incl. our own saves) is
  ignored; `Modified` reloads silently when clean, otherwise asks; `Deleted`
  marks the window's document as missing and keeps the text.
- Vault events also feed `IndexRequest::{Upsert, Remove, Rename}` (the app
  reads the file once and sends the text).

## Design tokens

One font family, one size. Weight is the only typographic variation.

| Token | Value | Notes |
|---|---|---|
| Font family | iA Writer Quattro S (default), Duo S, Mono S | Bundled in `Resources/Fonts` with `OFL.txt`; registered via `ATSApplicationFontsPath` in the bundle, else at runtime with `CTFontManagerRegisterFontsForURL` (process scope) from `Resources/Fonts` or `crates/pursion-writes/resources/fonts` (dev); system monospaced font is the fallback. Credit: "iA Writer fonts by Information Architects Inc., SIL OFL 1.1". |
| Font size | 17 pt (⌘+ / ⌘- step 1 pt, range 12–28) | Headings same size, bold. |
| Measure | 64 characters | Text column width = 64 × advance of `0` in the body font; centered; min side margin 32 pt. |
| Line height | 1.5 × font size | `NSParagraphStyle.lineHeightMultiple = 1.5`; paragraph spacing 0. |
| Heading marker | hangs in left margin | Negative `firstLineHeadIndent` = width of `## ` so heading text aligns with body. Same for list markers. |
| Typewriter scroll | caret line at 50% of visible height | Toggle; off by default. |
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
