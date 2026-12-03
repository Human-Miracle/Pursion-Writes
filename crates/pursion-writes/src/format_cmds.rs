//! Format menu, list keys, checkbox clicks and rich paste for the editor.
//!
//! The text logic is pure and lives in `pursion_style::format` /
//! `pursion_style::paste`; this module reads the selection from the
//! `NSTextView`, applies the returned [`Edit`] through `insertText:` (so
//! undo, the document and restyling follow the normal path) and restores the
//! selection.

use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypeHTML,
    NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF, NSSelectionGranularity,
    NSTextInputClient, NSTextView,
};
use objc2_foundation::{NSDictionary, NSRange, NSString};
use pursion_style::format::{self, BlockStyle, Edit, InlineMark};
use pursion_style::Utf16Range;

/// Menu tags of the Format items (`applyFormat:`).
pub const TAG_BODY: isize = 1;
pub const TAG_TITLE: isize = 2;
pub const TAG_HEADING: isize = 3;
pub const TAG_SUBHEADING: isize = 4;
pub const TAG_MONOSPACED: isize = 5;
pub const TAG_BULLETED: isize = 6;
pub const TAG_NUMBERED: isize = 7;
pub const TAG_CHECKLIST: isize = 8;
pub const TAG_QUOTE: isize = 9;
pub const TAG_BOLD: isize = 10;
pub const TAG_ITALIC: isize = 11;
pub const TAG_STRIKE: isize = 12;
pub const TAG_CODE: isize = 13;
pub const TAG_INDENT: isize = 14;
pub const TAG_OUTDENT: isize = 15;
pub const TAG_TABLE: isize = 16;
/// `applyColor:` tags: `COLOR_TAG_BASE + index` into [`COLORS`]; the base
/// itself clears the colour.
pub const COLOR_TAG_BASE: isize = 100;

/// Text colours of Format > Text Color: readable on both the light and the
/// dark page. (title, 0xRRGGBB)
pub const COLORS: &[(&str, u32)] = &[
    ("Red", 0xD93025),
    ("Orange", 0xE8710A),
    ("Green", 0x1E8E3E),
    ("Blue", 0x1A73E8),
    ("Purple", 0x9334E6),
    ("Pink", 0xD01884),
];

/// `insertText:replacementRange:` with a plain string.
fn insert_text(tv: &NSTextView, text: &str, range: NSRange) {
    // SAFETY: the string is an NSString (a valid `id` for this method) and
    // callers keep `range` inside the text.
    unsafe { tv.insertText_replacementRange(&NSString::from_str(text), range) };
}

fn utf16(r: NSRange) -> Utf16Range {
    Utf16Range::new(r.location, r.location + r.length)
}

/// Applies `edit` (ranges relative to `base`, the UTF-16 offset of the text
/// it was computed on) and selects `edit.selection`.
fn apply(tv: &NSTextView, edit: &Edit, base: usize, keep_selection: Option<NSRange>) {
    let replace = NSRange::new(base + edit.range.start, edit.range.len());
    let len = tv.string().length();
    if replace.location + replace.length > len {
        return;
    }
    insert_text(tv, &edit.text, replace);
    match keep_selection {
        Some(old) => tv.setSelectedRange(old),
        None => tv.setSelectedRange(NSRange::new(
            base + edit.selection.start,
            edit.selection.len(),
        )),
    }
}

fn whole(tv: &NSTextView) -> (String, NSRange) {
    (tv.string().to_string(), tv.selectedRange())
}

/// Runs a Format menu command (`applyFormat:`).
pub fn run_format(tv: &NSTextView, tag: isize) {
    let (text, sel) = whole(tv);
    let sel16 = utf16(sel);
    let block = |s| format::set_block_style(&text, sel16, s);
    let mark = |m| format::toggle_inline(&text, sel16, m);
    let edit = match tag {
        TAG_BODY => block(BlockStyle::Body),
        TAG_TITLE => block(BlockStyle::Title),
        TAG_HEADING => block(BlockStyle::Heading),
        TAG_SUBHEADING => block(BlockStyle::Subheading),
        TAG_MONOSPACED => block(BlockStyle::Monospaced),
        TAG_BULLETED => block(BlockStyle::Bulleted),
        TAG_NUMBERED => block(BlockStyle::Numbered),
        TAG_CHECKLIST => block(BlockStyle::Checklist),
        TAG_QUOTE => block(BlockStyle::Quote),
        TAG_BOLD => mark(InlineMark::Bold),
        TAG_ITALIC => mark(InlineMark::Italic),
        TAG_STRIKE => mark(InlineMark::Strikethrough),
        TAG_CODE => mark(InlineMark::Code),
        TAG_INDENT => format::shift_indent(&text, sel16, false),
        TAG_OUTDENT => format::shift_indent(&text, sel16, true),
        TAG_TABLE => format::insert_table(&text, sel16, 2, 2),
        _ => None,
    };
    if let Some(edit) = edit {
        apply(tv, &edit, 0, None);
    }
}

/// Runs Format > Text Color (`applyColor:`). With only a caret, the word
/// under it is coloured.
pub fn run_color(tv: &NSTextView, tag: isize) {
    let rgb = usize::try_from(tag - COLOR_TAG_BASE - 1)
        .ok()
        .and_then(|i| COLORS.get(i))
        .map(|&(_, c)| c);
    let (text, mut sel) = whole(tv);
    if sel.length == 0 {
        sel = tv
            .selectionRangeForProposedRange_granularity(sel, NSSelectionGranularity::SelectByWord);
    }
    if let Some(edit) = format::set_color(&text, utf16(sel), rgb) {
        apply(tv, &edit, 0, None);
    }
}

/// The paragraph around the selection, its start offset and the selection
/// relative to it: a cheap window for line-local commands.
fn line_window(tv: &NSTextView) -> (String, usize, Utf16Range) {
    let ns = tv.string();
    let sel = tv.selectedRange();
    let para = ns.paragraphRangeForRange(sel);
    let text = ns.substringWithRange(para).to_string();
    let rel = Utf16Range::new(
        sel.location - para.location,
        sel.location - para.location + sel.length,
    );
    (text, para.location, rel)
}

/// Return: continues (or ends) a list, task or quote. False = default newline.
pub fn return_key(tv: &NSTextView) -> bool {
    if tv.hasMarkedText() {
        return false;
    }
    let (text, base, sel) = line_window(tv);
    match format::continue_list(&text, sel) {
        Some(edit) => {
            apply(tv, &edit, base, None);
            true
        }
        None => false,
    }
}

/// Tab / Shift-Tab on a list item or quote nests it. False = default.
pub fn tab_key(tv: &NSTextView, outdent: bool) -> bool {
    if tv.hasMarkedText() {
        return false;
    }
    let (text, sel) = whole(tv);
    match format::shift_indent(&text, utf16(sel), outdent) {
        Some(edit) => {
            apply(tv, &edit, 0, None);
            true
        }
        None => false,
    }
}

/// A click at `index` on a task's `[ ]` / `[x]` flips it and leaves the
/// caret where it was. False = not on a box.
pub fn click_checkbox(tv: &NSTextView, index: usize) -> bool {
    let ns = tv.string();
    if index > ns.length() {
        return false;
    }
    let para = ns.paragraphRangeForRange(NSRange::new(index, 0));
    let text = ns.substringWithRange(para).to_string();
    match format::toggle_task_at(&text, index - para.location) {
        Some(edit) => {
            let old = tv.selectedRange();
            apply(tv, &edit, para.location, Some(old));
            true
        }
        None => false,
    }
}

/// Paste: rich HTML becomes Markdown; an image with no text is saved next
/// to the note and linked. False = let AppKit paste plain text.
pub fn paste(tv: &NSTextView) -> bool {
    let pb = NSPasteboard::generalPasteboard();
    // SAFETY: AppKit-exported pasteboard type constants.
    let (html_type, string_type, png_type, tiff_type) = unsafe {
        (
            NSPasteboardTypeHTML,
            NSPasteboardTypeString,
            NSPasteboardTypePNG,
            NSPasteboardTypeTIFF,
        )
    };
    if let Some(html) = pb.stringForType(html_type) {
        let md = pursion_style::html_to_markdown(&html.to_string());
        if !md.trim().is_empty() {
            insert(tv, &md);
            return true;
        }
        return false;
    }
    if pb.stringForType(string_type).is_some() {
        return false;
    }
    let png = pb.dataForType(png_type).map(|d| d.to_vec());
    let png = png.or_else(|| {
        let tiff = pb.dataForType(tiff_type)?;
        let rep = NSBitmapImageRep::imageRepWithData(&tiff)?;
        let empty = NSDictionary::new();
        // SAFETY: an empty properties dictionary is valid for PNG output.
        let data =
            unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &empty) }?;
        Some(data.to_vec())
    });
    let Some(bytes) = png else {
        return false;
    };
    match save_image(&bytes, "png") {
        Some(rel) => {
            insert(tv, &format!("![]({rel})"));
            true
        }
        None => false,
    }
}

fn insert(tv: &NSTextView, md: &str) {
    let sel = tv.selectedRange();
    insert_text(tv, md, sel);
}

/// Format > Insert Image… (and the format bar's button): choose an image
/// file, copy it into `<note folder>/attachments/` and link it at the caret.
pub fn insert_image_dialog(app: &crate::delegate::AppDelegate) {
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::NSArray;
    let Some(editor) = app.editor() else { return };
    if app.document_path().is_none() {
        app.alert(
            "Save the note first.",
            "Images are kept in a folder next to the note, so the note needs a place on disk.",
            &["OK"],
            0,
        );
        return;
    }
    let panel = NSOpenPanel::openPanel(app.mtm());
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setMessage(Some(&NSString::from_str("Choose an image to insert.")));
    panel.setPrompt(Some(&NSString::from_str("Insert")));
    let types = NSArray::from_retained_slice(
        &IMAGE_EXTENSIONS
            .iter()
            .map(|e| NSString::from_str(e))
            .collect::<Vec<_>>(),
    );
    #[allow(deprecated)] // the UTType replacement needs macOS 11 bindings we do not link
    panel.setAllowedFileTypes(Some(&types));
    let path = app.run_modal(|| {
        (panel.runModal() == NSModalResponseOK)
            .then(|| panel.URLs().firstObject().and_then(|url| url.path()))
            .flatten()
    });
    let Some(path) = path else { return };
    let path = std::path::PathBuf::from(path.to_string());
    let (Ok(bytes), Some(ext)) = (
        std::fs::read(&path),
        path.extension().map(|e| e.to_string_lossy().to_lowercase()),
    ) else {
        return;
    };
    let alt = path
        .file_stem()
        .map(|s| s.to_string_lossy().replace(['[', ']'], ""))
        .unwrap_or_default();
    if let Some(rel) = save_image(&bytes, &ext) {
        insert(&editor.text_view, &format!("![{alt}]({rel})"));
    }
}

/// File types the Insert Image panel offers.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "heic", "tiff", "webp", "svg"];

/// Writes the image bytes to `<note folder>/attachments/` and returns the
/// relative link target. `None` for an unsaved note or on a write error.
fn save_image(bytes: &[u8], ext: &str) -> Option<String> {
    let mut note = None;
    crate::delegate::with_app(|app| note = app.document_path());
    let dir = note?.parent()?.join("attachments");
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let mut name = format!("image-{stamp}.{ext}");
    let mut n = 1;
    while dir.join(&name).exists() {
        n += 1;
        name = format!("image-{stamp}-{n}.{ext}");
    }
    std::fs::write(dir.join(&name), bytes).ok()?;
    Some(format!("attachments/{name}"))
}
