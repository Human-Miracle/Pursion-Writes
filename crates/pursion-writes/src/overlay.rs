//! experiment
#![allow(dead_code, clippy::undocumented_unsafe_blocks)]

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_app_kit::NSTextElementProvider;
use objc2::runtime::{AnyObject, Bool};
use objc2_app_kit::{
    NSColor, NSForegroundColorAttributeName, NSTextContentManager, NSTextLayoutManager,
    NSTextRange,
};
use objc2_foundation::NSRange;

pub fn text_range(content: &NSTextContentManager, r: NSRange) -> Option<Retained<NSTextRange>> {
    let base = content.documentRange().location();
    let start = content.locationFromLocation_withOffset(&base, r.location as isize)?;
    let end = content.locationFromLocation_withOffset(&base, (r.location + r.length) as isize)?;
    NSTextRange::initWithLocation_endLocation(NSTextRange::alloc(), &start, Some(&end))
}

pub fn offset(content: &NSTextContentManager, range: &NSTextRange) -> NSRange {
    let base = content.documentRange().location();
    let s = content.offsetFromLocation_toLocation(&base, &range.location());
    let e = content.offsetFromLocation_toLocation(&base, &range.endLocation());
    NSRange::new(s as usize, (e - s) as usize)
}

pub fn add_red(tlm: &NSTextLayoutManager, r: NSRange) {
    let Some(content) = tlm.textContentManager() else { return };
    let Some(tr) = text_range(&content, r) else { return };
    let red = NSColor::redColor();
    unsafe {
        tlm.addRenderingAttribute_value_forTextRange(
            NSForegroundColorAttributeName,
            Some(&red as &AnyObject),
            &tr,
        )
    };
}

pub fn dump(tlm: &NSTextLayoutManager, what: &str) {
    let Some(content) = tlm.textContentManager() else { return };
    let base = content.documentRange().location();
    let block = RcBlock::new(
        |_m: NonNull<NSTextLayoutManager>,
         attrs: NonNull<objc2_foundation::NSDictionary<objc2_foundation::NSAttributedStringKey, AnyObject>>,
         range: NonNull<objc2_app_kit::NSTextRange>|
         -> Bool {
            let range = unsafe { range.as_ref() };
            let attrs = unsafe { attrs.as_ref() };
            let r = offset(&content, range);
            eprintln!("experiment {what}: {:?} {:?}", r, attrs.allKeys().iter().map(|k| k.to_string()).collect::<Vec<_>>());
            Bool::YES
        },
    );
    tlm.enumerateRenderingAttributesFromLocation_reverse_usingBlock(&base, false, &block);
}
