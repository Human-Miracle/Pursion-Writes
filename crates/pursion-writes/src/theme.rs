//! Design-token colours (docs/ARCHITECTURE.md) as dynamic `NSColor`s that
//! resolve per appearance, so light/dark follows the system automatically.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::{NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColor};
use objc2_foundation::NSArray;

/// Light/dark token pairs as `0xRRGGBB`.
const BACKGROUND: (u32, u32) = (0xF7F7F5, 0x1B1B1B);
const TEXT: (u32, u32) = (0x1F1F1F, 0xD4D4D4);
const CARET: (u32, u32) = (0x16A0F5, 0x2AAAFF);
/// Greyed Markdown syntax, markers and URLs.
const SYNTAX: (u32, u32) = (0xB0B0AC, 0x5C5C5C);
/// Selection = caret colour at 22% (light) / 30% (dark) alpha.
const SELECTION_ALPHA: (f64, f64) = (0.22, 0.30);

/// The colours the editor needs. All are appearance-dynamic.
#[derive(Clone)]
pub struct Theme {
    pub background: Retained<NSColor>,
    pub text: Retained<NSColor>,
    pub caret: Retained<NSColor>,
    pub syntax: Retained<NSColor>,
    pub selection: Retained<NSColor>,
}

impl Theme {
    pub fn new() -> Self {
        Self {
            background: dynamic(srgb(BACKGROUND.0, 1.0), srgb(BACKGROUND.1, 1.0)),
            text: dynamic(srgb(TEXT.0, 1.0), srgb(TEXT.1, 1.0)),
            caret: dynamic(srgb(CARET.0, 1.0), srgb(CARET.1, 1.0)),
            syntax: dynamic(srgb(SYNTAX.0, 1.0), srgb(SYNTAX.1, 1.0)),
            selection: dynamic(
                srgb(CARET.0, SELECTION_ALPHA.0),
                srgb(CARET.1, SELECTION_ALPHA.1),
            ),
        }
    }
}

pub(crate) fn srgb(hex: u32, alpha: f64) -> Retained<NSColor> {
    let channel = |shift: u32| f64::from((hex >> shift) & 0xFF) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), alpha)
}

/// True when `appearance` is (a variant of) Dark Aqua.
fn is_dark(appearance: &NSAppearance) -> bool {
    // SAFETY: AppKit-exported constant NSString statics, valid for the
    // lifetime of the process.
    let (aqua, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
    let names = NSArray::from_slice(&[aqua, dark]);
    appearance
        .bestMatchFromAppearancesWithNames(&names)
        .is_some_and(|best| best.isEqualToString(dark))
}

/// A colour that AppKit re-resolves whenever the effective appearance
/// changes (`+[NSColor colorWithName:dynamicProvider:]`, macOS 10.15+).
pub(crate) fn dynamic(light: Retained<NSColor>, dark: Retained<NSColor>) -> Retained<NSColor> {
    let provider = RcBlock::new(
        move |appearance: NonNull<NSAppearance>| -> NonNull<NSColor> {
            // SAFETY: AppKit passes a valid NSAppearance that outlives the call.
            let appearance = unsafe { appearance.as_ref() };
            let chosen = if is_dark(appearance) { &dark } else { &light };
            // Returned at +0: the colour is owned by this block's captures,
            // which live as long as the block (and thus the dynamic colour).
            NonNull::from(&**chosen)
        },
    );
    // SAFETY: the provider always returns a valid, non-null NSColor that
    // stays alive while AppKit holds (a copy of) the block.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}
