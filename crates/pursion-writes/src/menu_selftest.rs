//! Self-check of the menu bar against the shared shortcut map: dumps every
//! item with a key equivalent, fails on duplicate key equivalents, on a
//! mapped shortcut that is missing or different, on an unmapped shortcut in
//! the File, Go or View menus, and on an action nothing in the responder
//! chain handles. Then presses a few shortcuts as synthesized key events
//! through `-[NSMenu performKeyEquivalent:]` (the path a real keystroke
//! takes) and checks they reached their feature.
//!
//! Runs under `PURSION_SELFTEST` and `PURSION_INTEGRATION_SELFTEST`; lines
//! start with `menu-selftest:` and end in `ok` or `FAIL`.

use std::collections::BTreeMap;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem,
};
use objc2_foundation::{NSPoint, NSString};

use crate::delegate::AppDelegate;

/// The shared shortcut map: (menu, item title, shortcut). Standard AppKit
/// items are listed too, so the whole menu bar is accounted for.
pub const SHORTCUTS: &[(&str, &str, &str)] = &[
    (crate::APP_NAME, "Hide Pursion Writes", "⌘H"),
    (crate::APP_NAME, "Hide Others", "⌥⌘H"),
    (crate::APP_NAME, "Quit Pursion Writes", "⌘Q"),
    ("File", "New Note", "⌘N"),
    ("File", "New Folder", "⇧⌘N"),
    ("File", "Open…", "⇧⌘O"),
    ("File", "Open Folder as Library…", "⌥⌘O"),
    ("File", "Save", "⌘S"),
    ("File", "Close", "⌘W"),
    ("Edit", "Undo", "⌘Z"),
    ("Edit", "Redo", "⇧⌘Z"),
    ("Edit", "Cut", "⌘X"),
    ("Edit", "Copy", "⌘C"),
    ("Edit", "Paste", "⌘V"),
    ("Edit", "Select All", "⌘A"),
    ("Edit > Find", "Find…", "⌘F"),
    ("Edit > Find", "Find Next", "⌘G"),
    ("Edit > Find", "Find Previous", "⇧⌘G"),
    ("Edit > Find", "Use Selection for Find", "⌘E"),
    ("Edit", "Start Dictation (Pursion)", "⇧⌘D"),
    ("Edit", "Paste as Plain Text", "⌥⇧⌘V"),
    ("Format", "Title", "⇧⌘T"),
    ("Format", "Heading", "⇧⌘H"),
    ("Format", "Subheading", "⇧⌘J"),
    ("Format", "Body", "⇧⌘B"),
    ("Format", "Monospaced", "⇧⌘M"),
    ("Format", "Bulleted List", "⇧⌘8"),
    ("Format", "Numbered List", "⇧⌘9"),
    ("Format", "Checklist", "⇧⌘7"),
    ("Format", "Block Quote", "⌘'"),
    ("Format", "Bold", "⌘B"),
    ("Format", "Italic", "⌘I"),
    ("Format", "Strikethrough", "⇧⌘X"),
    ("Format", "Code", "⇧⌘E"),
    ("Format", "Indent", "⌘]"),
    ("Format", "Outdent", "⌘["),
    ("Format", "Insert Table", "⌥⌘T"),
    ("View", "Focus Mode", "⌘D"),
    ("View", "Typewriter Mode", "⌘T"),
    ("View", "Preview", "⌘R"),
    ("View", "Bigger", "⌘="),
    ("View", "Bigger", "⇧⌘+"),
    ("View", "Smaller", "⌘-"),
    ("View", "Actual Size", "⌘0"),
    ("View", "Show Stats", "⌥⌘I"),
    ("View", "Enter Full Screen", "⌃⌘F"),
    ("Go", "Quick Open…", "⌘O"),
    ("Go", "Search in Library…", "⇧⌘F"),
    ("Go", "Toggle Library Sidebar", "⇧⌘L"),
    ("Window", "Minimize", "⌘M"),
];

/// Items that must exist without a shortcut: (menu path, title).
const SUBMENU_ITEMS: &[(&str, &str)] = &[
    ("View > Focus On", "Sentence"),
    ("View > Focus On", "Paragraph"),
    ("View > Syntax Highlight", "Adjectives"),
    ("View > Syntax Highlight", "Nouns"),
    ("View > Syntax Highlight", "Adverbs"),
    ("View > Syntax Highlight", "Verbs"),
    ("View > Syntax Highlight", "Conjunctions"),
];

/// Items AppKit adds by itself to the menus the app owns: the ⌥ alternate
/// of Close, and the globe-key (fn) twin AppKit gives Enter Full Screen on
/// macOS 15+ (it keeps ⌃⌘F working as a hidden item).
const APPKIT_ADDED: &[(&str, &str, &str)] = &[
    ("File", "Close All", "⌥⌘W"),
    ("View", "Enter Full Screen", "ƒF"),
];

/// Menus whose shortcuts must all come from the map.
const OWNED_MENUS: &[&str] = &["File", "Format", "View", "Go"];

fn check(ok: bool, what: &str) {
    eprintln!("menu-selftest: {what}: {}", if ok { "ok" } else { "FAIL" });
}

/// One menu item as seen by the check.
struct Entry {
    path: String,
    title: String,
    shortcut: String,
    item: Retained<NSMenuItem>,
}

/// `⌃⌥⇧⌘` + key, in Apple's order; an upper-case letter implies Shift.
pub fn shortcut(key: &str, mask: NSEventModifierFlags) -> String {
    if key.is_empty() {
        return String::new();
    }
    let shifted = key.chars().count() == 1 && key.chars().all(char::is_uppercase);
    let mut s = String::new();
    for (flag, glyph) in [
        (NSEventModifierFlags::Control, "⌃"),
        (NSEventModifierFlags::Option, "⌥"),
        (NSEventModifierFlags::Shift, "⇧"),
        (NSEventModifierFlags::Command, "⌘"),
    ] {
        if mask.contains(flag) || (shifted && flag == NSEventModifierFlags::Shift) {
            s.push_str(glyph);
        }
    }
    if mask.contains(NSEventModifierFlags::Function) {
        s.insert(0, 'ƒ');
    }
    s.push_str(&key.to_uppercase());
    s
}

fn walk(menu: &NSMenu, path: &str, out: &mut Vec<Entry>) {
    for item in menu.itemArray().iter() {
        if item.isSeparatorItem() {
            continue;
        }
        let title = item.title().to_string();
        if let Some(sub) = item.submenu() {
            let sub_title = if title.is_empty() {
                sub.title().to_string()
            } else {
                title.clone()
            };
            let sub_path = if path.is_empty() {
                sub_title
            } else {
                format!("{path} > {sub_title}")
            };
            walk(&sub, &sub_path, out);
            continue;
        }
        let shortcut = shortcut(
            &item.keyEquivalent().to_string(),
            item.keyEquivalentModifierMask(),
        );
        out.push(Entry {
            path: path.to_owned(),
            title,
            shortcut,
            item: item.clone(),
        });
    }
}

/// Dumps the menu bar and checks it against [`SHORTCUTS`].
pub fn check_menu(app: &AppDelegate) {
    let mtm = app.mtm();
    let ns_app = NSApplication::sharedApplication(mtm);
    let Some(main) = ns_app.mainMenu() else {
        check(false, "main menu exists");
        return;
    };
    let mut entries = Vec::new();
    walk(&main, "", &mut entries);
    let tops: Vec<String> = main
        .itemArray()
        .iter()
        .filter_map(|i| i.submenu().map(|m| m.title().to_string()))
        .collect();
    eprintln!("menu-selftest: menu bar {tops:?}");
    check(
        tops.iter().map(String::as_str).collect::<Vec<_>>()
            == [
                crate::APP_NAME,
                "File",
                "Edit",
                "Format",
                "View",
                "Go",
                "Window",
                "Help",
            ],
        "menu bar order",
    );
    for e in &entries {
        let action = e
            .item
            .action()
            .map(|s| s.name().to_string_lossy().into_owned());
        eprintln!(
            "menu-selftest: item {} > {}  {}  {}{}{}",
            e.path,
            e.title,
            if e.shortcut.is_empty() {
                "-"
            } else {
                &e.shortcut
            },
            action.as_deref().unwrap_or("(no action)"),
            if e.item.isAlternate() {
                " (alternate)"
            } else {
                ""
            },
            if e.item.isHidden() { " (hidden)" } else { "" },
        );
    }

    // Duplicates: one shortcut, several items.
    let mut by_shortcut: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for e in entries.iter().filter(|e| !e.shortcut.is_empty()) {
        by_shortcut
            .entry(&e.shortcut)
            .or_default()
            .push(format!("{} > {}", e.path, e.title));
    }
    let dups: Vec<_> = by_shortcut.iter().filter(|(_, v)| v.len() > 1).collect();
    for (s, v) in &dups {
        eprintln!("menu-selftest: duplicate {s}: {v:?}");
    }
    check(dups.is_empty(), "no duplicate key equivalents");

    // Every mapped shortcut is on the right item.
    let mut all_mapped = true;
    for (menu, title, want) in SHORTCUTS {
        let found = entries
            .iter()
            .any(|e| e.path == *menu && e.title == *title && e.shortcut == *want);
        if !found {
            eprintln!("menu-selftest: missing {menu} > {title} {want}");
            all_mapped = false;
        }
    }
    check(all_mapped, "every shortcut of the map is in the menu");
    let mut subs_ok = true;
    for (path, title) in SUBMENU_ITEMS {
        if !entries.iter().any(|e| e.path == *path && e.title == *title) {
            eprintln!("menu-selftest: missing {path} > {title}");
            subs_ok = false;
        }
    }
    check(subs_ok, "Focus On and Syntax Highlight submenus");

    // No shortcut outside the map in the menus the app owns.
    let mut extras = Vec::new();
    for e in entries.iter().filter(|e| !e.shortcut.is_empty()) {
        let top = e.path.split(" > ").next().unwrap_or_default();
        let mapped = SHORTCUTS
            .iter()
            .chain(APPKIT_ADDED)
            .any(|(m, t, s)| *m == e.path && *t == e.title && *s == e.shortcut);
        if !mapped {
            let owned = OWNED_MENUS.contains(&top);
            eprintln!(
                "menu-selftest: {} shortcut {} > {} {}",
                if owned { "unmapped" } else { "system" },
                e.path,
                e.title,
                e.shortcut
            );
            if owned {
                extras.push(e.title.clone());
            }
        }
    }
    check(extras.is_empty(), "no unmapped shortcuts in File, View, Go");

    // Every app action has a handler in the responder chain.
    let mut unhandled = Vec::new();
    for e in &entries {
        let Some(action) = e.item.action() else {
            continue;
        };
        let target = e.item.target();
        // SAFETY: `action` is the item's own selector, `target` its own
        // target (or nil) and `sender` the item, as AppKit itself passes.
        let handler = unsafe {
            ns_app.targetForAction_to_from(action, target.as_deref(), Some(&e.item as &AnyObject))
        };
        let system = matches!(e.path.as_str(), "Window") || e.path == crate::APP_NAME;
        if handler.is_none() && !system {
            unhandled.push(format!(
                "{} > {} ({})",
                e.path,
                e.title,
                action.name().to_string_lossy()
            ));
        }
    }
    for u in &unhandled {
        eprintln!("menu-selftest: no handler for {u}");
    }
    check(unhandled.is_empty(), "every item has a handler");
}

/// A synthesized key-down for the menu's key-equivalent matching.
fn key_event(
    mtm: MainThreadMarker,
    chars: &str,
    unmodified: &str,
    flags: NSEventModifierFlags,
    code: u16,
) -> Option<Retained<NSEvent>> {
    let window = NSApplication::sharedApplication(mtm)
        .keyWindow()
        .map_or(0, |w| w.windowNumber());
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        flags,
        0.0,
        window,
        None,
        &NSString::from_str(chars),
        &NSString::from_str(unmodified),
        false,
        code,
    )
}

/// Presses a shortcut through the main menu; returns whether an item took it.
pub fn press(mtm: MainThreadMarker, chars: &str, flags: NSEventModifierFlags, code: u16) -> bool {
    let Some(main) = NSApplication::sharedApplication(mtm).mainMenu() else {
        return false;
    };
    key_event(mtm, chars, chars, flags, code).is_some_and(|event| main.performKeyEquivalent(&event))
}

/// Presses ⌘=, ⌘+ (⇧⌘=), ⌘− and ⌘0, and ⌘D / ⌘T twice each, checking each
/// reached its feature. Everything is put back as it was (font size and
/// mode settings are persisted by the real actions, so the previous values
/// are written back).
pub fn check_key_equivalents(app: &AppDelegate) {
    let mtm = app.mtm();
    let cmd = NSEventModifierFlags::Command;
    let shift = NSEventModifierFlags::Shift;
    let stored_size = crate::fontsize::stored();
    let start = app.font_size();

    let taken = press(mtm, "=", cmd, 24);
    check(
        taken && app.font_size() == start + 1.0,
        "⌘= makes the text bigger",
    );
    let taken = press(mtm, "+", cmd | shift, 24);
    check(
        taken && app.font_size() == start + 2.0,
        "⌘+ (⇧⌘=) makes the text bigger",
    );
    let taken = press(mtm, "-", cmd, 27);
    check(
        taken && app.font_size() == start + 1.0,
        "⌘- makes the text smaller",
    );
    let taken = press(mtm, "0", cmd, 29);
    check(
        taken && app.font_size() == crate::fonts::BODY_FONT_SIZE,
        "⌘0 restores the actual size",
    );
    app.set_font_size(start, false);
    crate::fontsize::store(stored_size);

    if let Some(before) = crate::overlay::current_settings() {
        let taken = press(mtm, "d", cmd, 2);
        let on = crate::overlay::current_settings().is_some_and(|s| s.focus != before.focus);
        press(mtm, "d", cmd, 2);
        check(taken && on, "⌘D toggles Focus Mode");
        let taken = press(mtm, "t", cmd, 17);
        let on =
            crate::overlay::current_settings().is_some_and(|s| s.typewriter != before.typewriter);
        press(mtm, "t", cmd, 17);
        check(taken && on, "⌘T toggles Typewriter Mode");
        check(
            crate::overlay::current_settings() == Some(before),
            "modes back as they were",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_names_follow_apple_order() {
        let cmd = NSEventModifierFlags::Command;
        assert_eq!(shortcut("o", cmd | NSEventModifierFlags::Shift), "⇧⌘O");
        assert_eq!(shortcut("O", cmd), "⇧⌘O");
        assert_eq!(shortcut("f", cmd | NSEventModifierFlags::Control), "⌃⌘F");
        assert_eq!(shortcut("", cmd), "");
    }

    #[test]
    fn map_has_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        for (_, _, s) in SHORTCUTS {
            assert!(seen.insert(*s), "{s} twice in the map");
        }
    }
}
