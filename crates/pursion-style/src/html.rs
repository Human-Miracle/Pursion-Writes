//! Markdown -> HTML for the preview (⌘R).

use pulldown_cmark::{html, Options, Parser};

/// Renders `markdown` to an HTML *fragment* (no `<html>`/`<head>`). The app
/// wraps it in a page with the preview stylesheet. Enabled extensions:
/// tables, footnotes, strikethrough, task lists.
pub fn to_html(markdown: &str) -> String {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;
    let mut out = String::with_capacity(markdown.len() * 3 / 2);
    html::push_html(&mut out, Parser::new_ext(markdown, opts));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_basic_markdown() {
        assert_eq!(to_html("# Hi\n\n*x*"), "<h1>Hi</h1>\n<p><em>x</em></p>\n");
    }
}
