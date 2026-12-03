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

## First launch

The first time it opens, Pursion Writes makes a library for you in
Documents › Pursion Writes (macOS asks once for access to Documents) with a
few starter notes: `Welcome.md`, `Getting Started/Keyboard Shortcuts.md`,
`Getting Started/Dictation.md`, and an empty `Projects` folder. Welcome
opens with the library sidebar showing. Nothing is ever overwritten: if the
folder already exists it is used as it is. Later launches reopen the last
library and the last note; if the remembered library folder is gone (say,
on an unplugged drive), the app opens Documents › Pursion Writes for that
launch and goes back to your folder once it is there again. Help › Pursion Writes Guide
opens the shortcut note (and writes it again if it was deleted).

Small monochrome buttons in the title bar show the library (left) and
start a new note, open Quick Open, start dictation and show the preview
(right); each has a tooltip with its shortcut. They fade while you type and
come back when you move the pointer; the microphone turns blue while it
listens. In full screen they hide with the title bar until you point at
the top of the screen. When no note is open (an empty library, or the open
note was moved to the Trash) the editor shows a quiet empty page with
"New Note ⌘N" instead of an untitled document.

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
- **Library notes and folders.** In a library you can create, rename, move
  and delete notes and folders from the sidebar (see below).
- **Formatting.** A Format menu and a format bar docked in the title bar
  (Format > Hide Format Bar) apply Markdown for you: headings, lists,
  checklists, block quotes, bold, italic, strikethrough, code, indent,
  tables and text colour (see below).
- **Dictation.** Speak and it writes, with spoken punctuation and
  Markdown commands (⇧⌘D, see below).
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

## Library: notes and folders

Open a folder with File > Open Folder as Library… (⌥⌘O) to get the sidebar
(⇧⌘L shows or hides it). Everything below changes real files and folders
on disk, and the open note always follows: renaming or moving it (or the
folder it is in) never loses text or leaves a missing-file warning.

- **New Note (⌘N).** Creates `Untitled.md` in the selected folder (or the
  open note's folder), opens it and puts its title in edit mode in the
  sidebar. Type a name and press Return; the file is renamed and the
  keyboard goes to the editor. Without a library, ⌘N opens an untitled
  document as before.
- **New Folder (⇧⌘N).** Creates "Untitled Folder" in the same way, ready
  to be named. The "+" button at the top of the sidebar offers both.
- **Rename.** Press Return on a selected row, choose Rename from the
  context menu, or use File > Rename… for the open note. Esc cancels. A
  name cannot be empty, start with a dot, contain `/` or `:`, or match an
  item already there; you get a short message in the sidebar and the old
  name stays. The sidebar shows titles without `.md`; type just the title.
- **Move to Trash (⌘⌫).** With the sidebar focused, ⌘⌫ (or Move to Trash
  in the context menu) moves the selected note or folder to the Trash, so
  it can be put back from Finder. Folders that contain anything ask for
  confirmation first. If the open note is trashed, unsaved edits are saved
  first and the next note in its folder opens (or an empty page). A plain
  ⌫ in the sidebar does nothing; it never edits the note.
- **Drag to move.** Drag a note or folder onto a folder to move it there,
  or onto empty space below the rows to move it to the top level. A folder
  cannot go into itself, and nothing is overwritten: a name already taken
  in the target folder refuses the drop. Dropping on another app copies
  the file rather than moving it.
- **Context menu.** Right-click a row for New Note, New Folder, Rename,
  Move to Trash and Reveal in Finder; right-click empty space for New Note,
  New Folder and Reveal in Finder.
- **Keys in the sidebar.** Arrow keys move and fold folders (→ opens, ←
  closes or goes up), Return renames, Tab or Esc return to the editor, and
  typing a character goes back to the editor.

## Formatting

Everything in the Format menu writes plain Markdown into the note; there
is no hidden rich text. The same commands are on the format bar at the
bottom of the window, which stays visible (hide it with Format > Hide
Format Bar).

- **Block styles:** Title, Heading, Subheading, Body, Monospaced, Bulleted,
  Numbered, Checklist and Block Quote.
- **Inline styles:** Bold, Italic, Strikethrough and Code. With a selection
  they wrap it; without one they insert the markers around the caret.
- **Lists.** Return continues a bulleted, numbered or checklist item (and
  ends the list on an empty item). Tab and ⌘] nest an item, ⇧Tab and ⌘[
  outdent it. Clicking a `[ ]` box ticks it.
- **Tables.** Insert Table (⌥⌘T) adds a Markdown table at the caret.
- **Text colour.** The Text Color submenu stores colour as
  `<span style="color:#RRGGBB">…</span>`, which the preview renders.
- **Paste.** ⌘V turns copied web or rich text into Markdown (headings,
  links, lists, emphasis). Text copied from the editor itself stays plain.
  Paste as Plain Text (⌥⇧⌘V) skips the conversion.
- **Pinned notes.** Pin a note from the sidebar's context menu to list it
  first in the sidebar.

## Dictation

Edit > Start Dictation (Pursion), or ⇧⌘D, listens through the microphone
and writes what you say at the caret. A small capsule at the bottom of the
editor shows the words heard so far while you speak; they are written into
the note when each phrase is complete, so Undo (⌘Z) removes one phrase at a
time ("Undo Dictation"). Press ⇧⌘D again or Esc to stop. Dictation also
stops when you switch notes, close the window, show the preview, or switch
to another app, so speech never ends up in the wrong place.

Spoken commands (English, whole words, any capitalisation):

| Say | You get |
|---|---|
| "comma", "period" or "full stop", "question mark", "exclamation mark" or "exclamation point", "colon", "semicolon" | `,` `.` `?` `!` `:` `;`, attached to the previous word |
| "dash" | an em dash `—` |
| "open quote" … "close quote" (also "end quote", "unquote") | a straight `"` pair around the words |
| "new line", "new paragraph" | a line break, a blank line |
| "heading one" / "two" / "three" and the heading text | `#`, `##`, `###` heading on a new line |
| "bullet" and the text, "new bullet" | a `- ` list item on a new line |
| "numbered item" | `1. `, `2. `… continuing a list above the caret |
| "bold" … "end bold" | `**…**` |
| "italic" … "end italic" | `*…*` |

Spacing and capitalisation are handled for you, and filler words ("um",
"uh", "erm") are dropped. Other languages are written as heard, without
commands or filler removal. Choose the language under Edit > Dictation
Language (the default is the system language).

Privacy and permissions: the first time you dictate, macOS asks for
Microphone and Speech Recognition access. The microphone is used only while
dictation is on (the capsule is showing). Recognition runs on your Mac
whenever the language supports it. For a language that cannot be recognized
on the Mac, the app asks once before sending your speech (never your
notes) to Apple's servers, and does not dictate in that language if you
say no. If you decline a permission, turn Pursion Writes on in System
Settings > Privacy & Security > Microphone / Speech Recognition. Dictation
needs the app bundle from `scripts/bundle.sh` to ask for these permissions;
the plain `cargo run` binary has no usage descriptions.

## Keyboard shortcuts

| Action | Shortcut |
|---|---|
| **File** | |
| New Note | ⌘N |
| New Folder | ⇧⌘N |
| Open… | ⇧⌘O |
| Open Folder as Library… | ⌥⌘O |
| Rename… (the open note) | Menu only |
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
| Start Dictation (Pursion) | ⇧⌘D |
| Dictation Language | Menu only |
| Paste as Plain Text | ⌥⇧⌘V |
| **Sidebar (when it has the keyboard)** | |
| Rename the selected row | Return |
| Move the selected row to the Trash | ⌘⌫ |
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
| **Format** | |
| Title / Heading / Subheading / Body | ⇧⌘T / ⇧⌘H / ⇧⌘J / ⇧⌘B |
| Monospaced | ⇧⌘M |
| Bulleted / Numbered / Checklist | ⇧⌘8 / ⇧⌘9 / ⇧⌘7 |
| Block Quote | ⌘' |
| Bold / Italic | ⌘B / ⌘I |
| Strikethrough | ⇧⌘X |
| Code | ⇧⌘E |
| Indent / Outdent | ⌘] / ⌘[ |
| Insert Table | ⌥⌘T |
| Text Color | Menu only |
| Hide Format Bar | Menu only |
| **Window** | |
| Minimize | ⌘M |
| **Help** | |
| Pursion Writes Guide | Menu only |
| Acknowledgements… | Menu only |

## Font

The writing font is **iA Writer Quattro S** (Regular, Bold, Italic and
Bold Italic), designed by Information Architects Inc. and bundled with the
app. The fonts are licensed under the SIL Open Font License; the licence
text is in `crates/pursion-writes/resources/fonts/OFL.txt`, and it is also shown in the app
under Help > Acknowledgements….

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
- Dictation is tuned for English. It needs a microphone and, for most
  languages, works offline; a phrase is only written once recognition
  finishes it. If a phrase gets no final result in a few seconds, the
  words heard so far are written as they are.
- Library changes are limited to notes (`.md`) and folders: other files in
  a library are not listed, but a folder holding them still asks before it
  goes to the Trash.
- Untitled documents are not autosaved. Save them with ⌘S (or accept the
  prompt on close or quit) to keep the text.
- Full-text search covers the open library folder only, not files outside it.
- There is no preferences window; the few settings are changed from the menus.

## Sharing a build

`scripts/package.sh` builds a universal (Apple Silicon + Intel) app and wraps it in
`target/dist/Pursion-Writes-<version>.dmg`, ready to send to other Mac users (macOS 13+).

Without a Developer ID the app is ad-hoc signed, so recipients approve it once
(the DMG includes "How to open.txt"). To ship a build that opens without warnings,
join the Apple Developer Program, create a "Developer ID Application" certificate and run:

    xcrun notarytool store-credentials pursion-notary --apple-id <you> --team-id <TEAM>
    SIGN_IDENTITY="Developer ID Application: <Name> (<TEAM>)" NOTARY_PROFILE=pursion-notary scripts/package.sh

## Development

The project is a Cargo workspace. Only the app crate uses `unsafe` code or
AppKit; the other crates are pure Rust with unit tests.

| Crate | Role |
|---|---|
| `crates/pursion-core` | UTF-16 range and offset helpers, `Document`, atomic writes, autosave, vault and file watcher |
| `crates/pursion-style` | Markdown highlighter, focus ranges, part-of-speech spans, formatting, paste conversion, HTML export |
| `crates/pursion-search` | Fuzzy matcher, search index, link graph, background indexer |
| `crates/pursion-writes` | The app binary: AppKit UI, TextKit 2 editor, dictation, bundling |

Dependencies point one way: `writes -> {style, search} -> core`.

```sh
source "$HOME/.cargo/env"
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --all
cargo run -p pursion-writes -- path/to/note.md
```

The app has built-in self-tests that drive the real UI (set
`PURSION_SELFTEST=1`, `PURSION_LIBRARY_SELFTEST=1` and others, always with
`PURSION_DEFAULTS_SUITE` and `PURSION_DOCUMENTS_DIR` pointing at scratch
locations so your real preferences and notes are untouched). They are
listed in [CLAUDE.md](CLAUDE.md). Design tokens, data flow and the
threading model are in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md);
AppKit/`objc2` pitfalls are in [docs/OBJC2_NOTES.md](docs/OBJC2_NOTES.md).

## Licence

The source code is released under the MIT licence (see [LICENSE](LICENSE)).
The bundled fonts are under the SIL Open Font License (see Font above).
