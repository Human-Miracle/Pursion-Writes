//! The main menu. Items have no explicit target, so their actions travel
//! the responder chain (first responder -> window -> app), which is how the
//! standard editing commands reach the NSTextView.

use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};
use objc2_foundation::NSString;

use crate::APP_NAME;

/// `NSTextFinderAction` values, sent as the find items' tags.
const FIND_SHOW_INTERFACE_TAG: isize = 1;
const FIND_NEXT_TAG: isize = 2;
const FIND_PREVIOUS_TAG: isize = 3;
const FIND_SET_SEARCH_STRING_TAG: isize = 7;

fn item(mtm: MainThreadMarker, title: &str, action: Sel, key: &str) -> Retained<NSMenuItem> {
    // SAFETY: `action` is a standard AppKit responder selector; with a nil
    // target AppKit only sends it to a responder that implements it.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    }
}

fn item_with_modifiers(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    key: &str,
    modifiers: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    let item = item(mtm, title, action, key);
    item.setKeyEquivalentModifierMask(modifiers);
    item
}

/// A top-level menu-bar entry holding `items`.
fn submenu(
    mtm: MainThreadMarker,
    title: &str,
    items: &[Retained<NSMenuItem>],
) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    for item in items {
        menu.addItem(item);
    }
    let top = NSMenuItem::new(mtm);
    top.setTitle(&NSString::from_str(title));
    top.setSubmenu(Some(&menu));
    (top, menu)
}

pub fn build_main_menu(mtm: MainThreadMarker, app: &NSApplication) -> Retained<NSMenu> {
    let sep = || NSMenuItem::separatorItem(mtm);
    let cmd = NSEventModifierFlags::Command;
    let cmd_opt = NSEventModifierFlags::Command | NSEventModifierFlags::Option;
    let cmd_shift = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;

    let (app_item, _) = submenu(
        mtm,
        APP_NAME,
        &[
            item(
                mtm,
                &format!("About {APP_NAME}"),
                // Implemented by `AppDelegate` (a one-line credit only).
                sel!(showAboutPanel:),
                "",
            ),
            sep(),
            item(mtm, &format!("Hide {APP_NAME}"), sel!(hide:), "h"),
            item_with_modifiers(
                mtm,
                "Hide Others",
                sel!(hideOtherApplications:),
                "h",
                cmd_opt,
            ),
            item(mtm, "Show All", sel!(unhideAllApplications:), ""),
            sep(),
            item(mtm, &format!("Quit {APP_NAME}"), sel!(terminate:), "q"),
        ],
    );

    // ⌘O is reserved for the quick switcher; Open… is ⌘⇧O for now.
    // `openFile:` / `saveFile:` are implemented by `AppDelegate`.
    let (file_item, _) = submenu(
        mtm,
        "File",
        &[
            crate::library::new_item(mtm),
            crate::library::new_folder_item(mtm),
            item_with_modifiers(mtm, "Open…", sel!(openFile:), "o", cmd_shift),
            crate::library::open_library_item(mtm),
            sep(),
            crate::library::rename_item(mtm),
            item(mtm, "Save", sel!(saveFile:), "s"),
            item(mtm, "Close", sel!(performClose:), "w"),
        ],
    );

    // Edit > Find: the text view's find bar drives all four through
    // `performFindPanelAction:` and the item's tag.
    let find_item = |title: &str, key: &str, shift: bool, tag: isize| {
        let i = if shift {
            item_with_modifiers(mtm, title, sel!(performFindPanelAction:), key, cmd_shift)
        } else {
            item(mtm, title, sel!(performFindPanelAction:), key)
        };
        i.setTag(tag);
        i
    };
    let (find, _) = submenu(
        mtm,
        "Find",
        &[
            find_item("Find…", "f", false, FIND_SHOW_INTERFACE_TAG),
            find_item("Find Next", "g", false, FIND_NEXT_TAG),
            find_item("Find Previous", "g", true, FIND_PREVIOUS_TAG),
            find_item(
                "Use Selection for Find",
                "e",
                false,
                FIND_SET_SEARCH_STRING_TAG,
            ),
        ],
    );
    let (edit_item, _) = submenu(
        mtm,
        "Edit",
        &[
            item(mtm, "Undo", sel!(undo:), "z"),
            item_with_modifiers(mtm, "Redo", sel!(redo:), "z", cmd_shift),
            sep(),
            item(mtm, "Cut", sel!(cut:), "x"),
            item(mtm, "Copy", sel!(copy:), "c"),
            item(mtm, "Paste", sel!(paste:), "v"),
            item_with_modifiers(
                mtm,
                "Paste as Plain Text",
                sel!(pasteAsPlainText:),
                "v",
                NSEventModifierFlags::Command
                    | NSEventModifierFlags::Option
                    | NSEventModifierFlags::Shift,
            ),
            item(mtm, "Select All", sel!(selectAll:), "a"),
            sep(),
            find,
        ]
        .into_iter()
        .chain([sep()])
        .chain(crate::dictation::menu_items(mtm))
        .collect::<Vec<_>>(),
    );

    let format_item = format_menu(mtm);

    // View: the writing modes (Focus, Typewriter, Syntax Highlight; their
    // items target the overlay controller, see overlay.rs), then preview,
    // font size, stats and full screen, which travel the responder chain to
    // `AppDelegate` (see view.rs).
    let cmd_ctrl = NSEventModifierFlags::Command | NSEventModifierFlags::Control;
    // ⌘+ is ⇧⌘= on most keyboards: a hidden item that still takes its
    // key equivalent (the way AppKit adds ⌃⌘F next to Enter Full Screen).
    let bigger_alt = item_with_modifiers(mtm, "Bigger", sel!(fontBigger:), "+", cmd_shift);
    bigger_alt.setHidden(true);
    bigger_alt.setAllowsKeyEquivalentWhenHidden(true);
    let mut view_items = crate::overlay::view_menu_items(mtm);
    view_items.extend([
        sep(),
        item(mtm, "Preview", sel!(togglePreview:), "r"),
        sep(),
        item(mtm, "Bigger", sel!(fontBigger:), "="),
        bigger_alt,
        item(mtm, "Smaller", sel!(fontSmaller:), "-"),
        item(mtm, "Actual Size", sel!(fontActual:), "0"),
        sep(),
        item_with_modifiers(mtm, "Show Stats", sel!(toggleStats:), "i", cmd_opt),
        sep(),
        item_with_modifiers(
            mtm,
            "Enter Full Screen",
            sel!(toggleFullScreen:),
            "f",
            cmd_ctrl,
        ),
    ]);
    let (view_item, _) = submenu(mtm, "View", &view_items);

    let (window_item, window_menu) = submenu(
        mtm,
        "Window",
        &[
            item_with_modifiers(mtm, "Minimize", sel!(performMiniaturize:), "m", cmd),
            item(mtm, "Zoom", sel!(performZoom:), ""),
        ],
    );
    app.setWindowsMenu(Some(&window_menu));

    // Help: the guide (the library's keyboard-shortcut note, see
    // onboarding.rs) and the font licence (Acknowledgements…, implemented
    // by `AppDelegate`).
    let (help_item, help_menu) = submenu(
        mtm,
        "Help",
        &[
            crate::library::menu_item(
                mtm,
                &format!("{APP_NAME} Guide"),
                sel!(showGuide:),
                "",
                NSEventModifierFlags::empty(),
            ),
            sep(),
            item(mtm, "Acknowledgements…", sel!(showAcknowledgements:), ""),
        ],
    );
    app.setHelpMenu(Some(&help_menu));

    let main = NSMenu::new(mtm);
    for top in [
        app_item,
        file_item,
        edit_item,
        format_item,
        view_item,
        crate::library::go_menu(mtm),
        window_item,
        help_item,
    ] {
        main.addItem(&top);
    }
    main
}

/// A Format item: `applyFormat:` with `tag`, travelling the responder chain
/// to the text view.
fn format_entry(
    mtm: MainThreadMarker,
    title: &str,
    key: &str,
    mask: NSEventModifierFlags,
    tag: isize,
) -> Retained<NSMenuItem> {
    let i = item_with_modifiers(mtm, title, sel!(applyFormat:), key, mask);
    i.setTag(tag);
    i
}

/// Paragraph styles (Title ... Block Quote). Fresh items on every call: an
/// item belongs to one menu only (the Format menu and the format bar's
/// "Aa" pop-up each build their own).
pub(crate) fn style_menu_items(mtm: MainThreadMarker) -> Vec<Retained<NSMenuItem>> {
    use crate::format_cmds::*;
    let cmd = NSEventModifierFlags::Command;
    // Shifted letters are upper-case keys with ⌘ only (see menu_selftest).
    vec![
        format_entry(mtm, "Title", "T", cmd, TAG_TITLE),
        format_entry(mtm, "Heading", "H", cmd, TAG_HEADING),
        format_entry(mtm, "Subheading", "J", cmd, TAG_SUBHEADING),
        format_entry(mtm, "Body", "B", cmd, TAG_BODY),
        format_entry(mtm, "Monospaced", "M", cmd, TAG_MONOSPACED),
        format_entry(mtm, "Block Quote", "'", cmd, TAG_QUOTE),
    ]
}

/// Text colours: Default, then the swatches (`applyColor:`).
pub(crate) fn color_menu_items(mtm: MainThreadMarker) -> Vec<Retained<NSMenuItem>> {
    use crate::format_cmds::{COLORS, COLOR_TAG_BASE};
    let mut colors = vec![{
        let i = item(mtm, "Default", sel!(applyColor:), "");
        i.setTag(COLOR_TAG_BASE);
        i
    }];
    for (n, (title, _)) in COLORS.iter().enumerate() {
        let i = item(mtm, title, sel!(applyColor:), "");
        i.setTag(COLOR_TAG_BASE + 1 + n as isize);
        colors.push(i);
    }
    colors
}

/// The Format menu: paragraph styles, inline marks, lists, table and colour.
/// Its items travel the responder chain to the text view
/// (`applyFormat:` / `applyColor:`, told apart by the item's tag).
fn format_menu(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    use crate::format_cmds::*;
    let cmd = NSEventModifierFlags::Command;
    let cmd_shift = cmd | NSEventModifierFlags::Shift;
    let cmd_opt = cmd | NSEventModifierFlags::Option;
    let entry = |title: &str, key: &str, mask: NSEventModifierFlags, tag: isize| {
        format_entry(mtm, title, key, mask, tag)
    };
    let sep = || NSMenuItem::separatorItem(mtm);
    let (color_item, _) = submenu(mtm, "Text Color", &color_menu_items(mtm));
    let mut items = style_menu_items(mtm);
    // Block Quote sits with the lists in the menu.
    let quote = items.pop();
    items.push(sep());
    items.extend([
        entry("Bulleted List", "8", cmd_shift, TAG_BULLETED),
        entry("Numbered List", "9", cmd_shift, TAG_NUMBERED),
        entry("Checklist", "7", cmd_shift, TAG_CHECKLIST),
    ]);
    items.extend(quote);
    items.extend([
        sep(),
        entry("Bold", "b", cmd, TAG_BOLD),
        entry("Italic", "i", cmd, TAG_ITALIC),
        entry("Strikethrough", "X", cmd, TAG_STRIKE),
        entry("Code", "E", cmd, TAG_CODE),
        color_item,
        sep(),
        entry("Indent", "]", cmd, TAG_INDENT),
        entry("Outdent", "[", cmd, TAG_OUTDENT),
        sep(),
        entry("Insert Table", "t", cmd_opt, TAG_TABLE),
        crate::formatbar::image_item(mtm),
        sep(),
        crate::formatbar::toggle_item(mtm),
    ]);
    let (top, _) = submenu(mtm, "Format", &items);
    top
}
