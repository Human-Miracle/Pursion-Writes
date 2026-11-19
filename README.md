# Pursion Writes

Pursion Writes is a native macOS app for writing Markdown. It is a quiet,
distraction-free editor: one font, one size, a comfortable line length, and
Markdown syntax that stays visible but greyed out, so the page reads as
prose while you write. It is written in Rust, with an AppKit (TextKit 2)
editor and no Electron or web-based UI. The only web view is the optional
HTML preview.

Requires macOS 13 or later.

## Installing

Install Rust with [rustup](https://rustup.rs) if you do not have it, then
build the app bundle from the repository root:

```sh
source "$HOME/.cargo/env"   # only if cargo is not already on your PATH
scripts/bundle.sh
```

This builds a release binary and writes `target/bundle/Pursion Writes.app`,
with the bundled fonts and icon and an ad-hoc code signature. To install it,
drag that app into `/Applications`, or run:

```sh
cp -R "target/bundle/Pursion Writes.app" /Applications/
```

To try it without installing, use `open "target/bundle/Pursion Writes.app"`,
or `cargo run -p pursion-writes -- path/to/note.md` during development.

The bundle is not notarised, so it is meant for local use. The first time
you open it, macOS may ask you to confirm that you want to open an app from
an unidentified developer (right-click the app and choose Open).

To regenerate the app icon (`crates/pursion-writes/resources/AppIcon.icns`),
run `scripts/make-icon.sh`.

## Features

- **Writing surface.** A single body font (iA Writer Quattro, bundled), a
  64-character measure centred in the window, and generous line spacing.
  Headings keep the same size and are set in bold; `#` markers hang in the
  left margin so heading text lines up with body text.
- **Visible Markdown.** Markup such as `**`, links, code and URLs is shown,
  greyed out, so you always see what you are editing.
- **Files and folders.** Open any `.md` file, or open a folder as a library
  to get a sidebar of notes. Saving is automatic; ⌘S saves immediately.
  Changes made to the file on disk by another app are picked up, and
  conflicting edits are never silently lost (you choose which version to
  keep, and the other is saved as a conflict copy next to the file).
- **Wiki links.** `[[Note name]]` links open the matching note with ⌘-click.
- **Quick Open and search.** Jump to any note by name with ⌘O, or search the
  full text of the library with ⇧⌘F.
- **Focus Mode.** Dims everything except the current sentence or paragraph,
  so you can concentrate on one thought at a time.
- **Typewriter Mode.** Keeps the line you are typing at the vertical centre
  of the window.
- **Syntax Highlight.** Optionally colours adjectives, nouns, adverbs, verbs
  and conjunctions, using the system's language tagger. Each class is a
  separate toggle, and none are on by default.
- **Preview.** Renders the note as formatted HTML over the editor (⌘R).
  Link clicks open in your browser rather than inside the preview.
- **Stats.** Word, character and reading-time counts for the document or
  the selection (⌥⌘I).
- **Font size.** Make the text bigger or smaller; the size is remembered.
- **Full screen.** Standard macOS full-screen mode (⌃⌘F).

Your view settings (Focus, Typewriter, Syntax Highlight, Preview, Stats,
font size, the library sidebar and the last library) are remembered between
launches.

## Keyboard shortcuts

| Action | Shortcut |
|---|---|
| **File** | |
| New | ⌘N |
| Open… | ⇧⌘O |
| Open Folder as Library… | ⌥⌘O |
| Save | ⌘S |
| Close | ⌘W |
| Quit | ⌘Q |
| Hide | ⌘H |
| Hide Others | ⌥⌘H |
| **Edit** | |
| Undo | ⌘Z |
| Redo | ⇧⌘Z |
| Cut / Copy / Paste | ⌘X / ⌘C / ⌘V |
| Select All | ⌘A |
| Find… | ⌘F |
| Find Next | ⌘G |
| Find Previous | ⇧⌘G |
| Use Selection for Find | ⌘E |
| **Go** | |
| Quick Open… | ⌘O |
| Search in Library… | ⇧⌘F |
| Toggle Library Sidebar | ⇧⌘L |
| **View** | |
| Focus Mode | ⌘D |
| Focus On: Sentence / Paragraph | Menu only (the submenu of Focus Mode) |
| Typewriter Mode | ⌘T |
| Syntax Highlight: Adjectives, Nouns, Adverbs, Verbs, Conjunctions | Menu only (toggles, none on by default) |
| Preview | ⌘R |
| Bigger | ⌘= or ⌘+ |
| Smaller | ⌘− |
| Actual Size | ⌘0 |
| Show Stats | ⌥⌘I |
| Enter Full Screen | ⌃⌘F |
| **Window** | |
| Minimize | ⌘M |

## Font

The writing font is **iA Writer Quattro S** (Regular, Bold, Italic and
Bold Italic), designed by Information Architects Inc. and bundled with the
app. The fonts are licensed under the SIL Open Font License; the licence
text is in `crates/pursion-writes/resources/fonts/OFL.txt`, and the About
panel carries the credit.

Pursion Writes is an independent app. It is not made by, or affiliated
with, Information Architects.

## Known limitations

- It needs macOS 13 or later. It is not notarised, so it is for local use
  rather than distribution.
- Only Markdown is supported. There is no export (HTML, PDF or Word) and no
  printing.
- Preview is a read-only rendering. It does not run scripts.
- Syntax Highlight depends on the system's language tagger. It is
  approximate, and works best with ordinary prose.
- Untitled documents are not autosaved. Save them with ⌘S (or accept the
  prompt on close or quit) to keep the text.
- Full-text search covers the open library folder only, not files outside it.
- There is no preferences window; the few settings are changed from the menus.
