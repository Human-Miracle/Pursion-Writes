//! Pasted HTML -> Markdown, so text copied from a web page, Gemini, ChatGPT,
//! Word or Apple Notes keeps its headings, lists, tables, code and links.
//!
//! A small tolerant HTML parser (no external crate) builds a tree; a
//! renderer walks it. Text colour is kept as `<span style="color:#RRGGBB">`
//! when it is a real colour; near-grey text (the default text colour of most
//! pages, light or dark) is dropped so pastes do not carry the source's theme.

// ----- Tree --------------------------------------------------------------------------

#[derive(Debug)]
enum Node {
    Text(String),
    El(El),
}

#[derive(Debug)]
struct El {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
}

impl El {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

const VOID: &[&str] = &[
    "br", "hr", "img", "meta", "link", "input", "area", "base", "col", "embed", "source", "wbr",
];
const SKIPPED: &[&str] = &[
    "head", "script", "style", "button", "svg", "noscript", "template", "select", "textarea",
    "title",
];
const BLOCKS: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "header",
    "footer",
    "main",
    "nav",
    "aside",
    "figure",
    "figcaption",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "table",
    "blockquote",
    "pre",
    "hr",
    "details",
    "summary",
    "form",
    "fieldset",
    "address",
    "dl",
    "dt",
    "dd",
    "center",
];

fn parse(html: &str) -> Vec<Node> {
    let b = html.as_bytes();
    let mut stack: Vec<El> = vec![El {
        tag: String::new(),
        attrs: Vec::new(),
        children: Vec::new(),
    }];
    let pop = |stack: &mut Vec<El>| {
        if stack.len() > 1 {
            if let Some(el) = stack.pop() {
                if let Some(top) = stack.last_mut() {
                    top.children.push(Node::El(el));
                }
            }
        }
    };
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            let next = html[i..].find('<').map_or(b.len(), |p| i + p);
            let text = decode_entities(&html[i..next]);
            if let Some(top) = stack.last_mut() {
                top.children.push(Node::Text(text));
            }
            i = next;
            continue;
        }
        let rest = &html[i..];
        if rest.starts_with("<!--") {
            i = rest.find("-->").map_or(b.len(), |p| i + p + 3);
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            i = rest.find('>').map_or(b.len(), |p| i + p + 1);
        } else if rest.starts_with("</") {
            let end = rest.find('>').map_or(b.len(), |p| i + p + 1);
            let name = rest[2..end.saturating_sub(i)]
                .trim_end_matches('>')
                .trim()
                .to_ascii_lowercase();
            if let Some(pos) = stack.iter().rposition(|e| e.tag == name) {
                if pos > 0 {
                    while stack.len() > pos {
                        pop(&mut stack);
                    }
                }
            }
            i = end;
        } else if rest.len() > 1 && rest.as_bytes()[1].is_ascii_alphabetic() {
            let (tag, attrs, len, self_closing) = parse_open_tag(rest);
            i += len;
            if matches!(tag.as_str(), "script" | "style") {
                let close = format!("</{tag}");
                let lower = html[i..].to_ascii_lowercase();
                i = lower
                    .find(&close)
                    .and_then(|p| html[i + p..].find('>').map(|q| i + p + q + 1))
                    .unwrap_or(b.len());
                continue;
            }
            close_implied(&mut stack, &tag, &pop);
            let el = El {
                tag: tag.clone(),
                attrs,
                children: Vec::new(),
            };
            if self_closing || VOID.contains(&tag.as_str()) {
                if let Some(top) = stack.last_mut() {
                    top.children.push(Node::El(el));
                }
            } else {
                stack.push(el);
            }
        } else {
            if let Some(top) = stack.last_mut() {
                top.children.push(Node::Text("<".into()));
            }
            i += 1;
        }
    }
    while stack.len() > 1 {
        pop(&mut stack);
    }
    stack.pop().map(|r| r.children).unwrap_or_default()
}

/// Closes elements an opening `tag` implicitly ends (`li` after `li`, ...).
fn close_implied(stack: &mut Vec<El>, tag: &str, pop: &dyn Fn(&mut Vec<El>)) {
    let top = |s: &Vec<El>| s.last().map(|e| e.tag.clone()).unwrap_or_default();
    match tag {
        "li" => {
            // Close an open <li> (and anything inside it) up to its list.
            if let Some(p) = stack
                .iter()
                .rposition(|e| matches!(e.tag.as_str(), "li" | "ul" | "ol"))
            {
                if stack[p].tag == "li" {
                    while stack.len() > p {
                        pop(stack);
                    }
                }
            }
        }
        "p" if top(stack) == "p" => pop(stack),
        "td" | "th" => {
            if matches!(top(stack).as_str(), "td" | "th") {
                pop(stack);
            }
        }
        "tr" => {
            if matches!(top(stack).as_str(), "td" | "th") {
                pop(stack);
            }
            if top(stack) == "tr" {
                pop(stack);
            }
        }
        _ => {}
    }
}

/// Parses `<name attr="v" ...>`; returns name, attributes, byte length and
/// whether it ended with `/>`.
fn parse_open_tag(s: &str) -> (String, Vec<(String, String)>, usize, bool) {
    let b = s.as_bytes();
    let mut i = 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'-' || b[i] == b':') {
        i += 1;
    }
    let name = s[1..i].to_ascii_lowercase();
    let mut attrs = Vec::new();
    let mut self_closing = false;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        match b[i] {
            b'>' => {
                i += 1;
                break;
            }
            b'/' => {
                self_closing = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        let ks = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let key = s[ks..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vs = i + 1;
                let ve = s[vs..].find(q as char).map_or(b.len(), |p| vs + p);
                value = decode_entities(&s[vs..ve]);
                i = (ve + 1).min(b.len());
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                value = decode_entities(&s[vs..i]);
            }
        }
        if !key.is_empty() {
            attrs.push((key, value));
        } else {
            i += 1;
        }
        self_closing = false;
    }
    (name, attrs, i, self_closing)
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        let decoded = rest[1..].find(';').filter(|&e| e <= 10).and_then(|e| {
            let name = &rest[1..1 + e];
            let ch = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                "ndash" => Some('–'),
                "mdash" => Some('—'),
                "hellip" => Some('…'),
                "lsquo" => Some('‘'),
                "rsquo" => Some('’'),
                "ldquo" => Some('“'),
                "rdquo" => Some('”'),
                "copy" => Some('©'),
                "reg" => Some('®'),
                "trade" => Some('™'),
                "bull" => Some('•'),
                "middot" => Some('·'),
                _ => name.strip_prefix('#').and_then(|n| {
                    let code = match n.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok(),
                        None => n.parse().ok(),
                    };
                    code.and_then(char::from_u32)
                }),
            };
            ch.map(|c| (c, e + 2))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// ----- Colours -----------------------------------------------------------------------

/// The `color:` declaration of an inline style, as `0xRRGGBB`.
fn style_color(style: &str) -> Option<u32> {
    style.split(';').find_map(|decl| {
        let (name, value) = decl.split_once(':')?;
        (name.trim().eq_ignore_ascii_case("color")).then(|| parse_color(value.trim()))?
    })
}

fn style_value(style: &str, wanted: &str) -> Option<String> {
    style.split(';').find_map(|decl| {
        let (name, value) = decl.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case(wanted)
            .then(|| value.trim().to_ascii_lowercase())
    })
}

fn parse_color(v: &str) -> Option<u32> {
    let v = v.to_ascii_lowercase();
    if let Some(h) = v.strip_prefix('#') {
        if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        return match h.len() {
            6 => u32::from_str_radix(h, 16).ok(),
            3 => {
                let n = u32::from_str_radix(h, 16).ok()?;
                let (r, g, b) = ((n >> 8) & 0xF, (n >> 4) & 0xF, n & 0xF);
                Some((r * 17) << 16 | (g * 17) << 8 | (b * 17))
            }
            _ => None,
        };
    }
    if let Some(args) = v
        .strip_prefix("rgba(")
        .or_else(|| v.strip_prefix("rgb("))
        .and_then(|a| a.strip_suffix(')'))
    {
        let parts: Vec<f64> = args
            .split([',', ' ', '/'])
            .filter(|p| !p.is_empty())
            .take(3)
            .filter_map(|p| p.trim_end_matches('%').parse().ok())
            .collect();
        if parts.len() == 3 {
            let c = |x: f64| x.clamp(0.0, 255.0).round() as u32;
            return Some(c(parts[0]) << 16 | c(parts[1]) << 8 | c(parts[2]));
        }
        return None;
    }
    match v.as_str() {
        "red" => Some(0xFF0000),
        "blue" => Some(0x0000FF),
        "green" => Some(0x008000),
        "orange" => Some(0xFFA500),
        "purple" => Some(0x800080),
        "yellow" => Some(0xFFFF00),
        "pink" => Some(0xFFC0CB),
        "brown" => Some(0xA52A2A),
        "teal" => Some(0x008080),
        "crimson" => Some(0xDC143C),
        _ => None,
    }
}

/// True for greys (incl. black and white): the source's default text colour.
fn is_neutral(rgb: u32) -> bool {
    let ch = [(rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF];
    let (lo, hi) = (
        ch.iter().copied().min().unwrap_or(0),
        ch.iter().copied().max().unwrap_or(0),
    );
    hi - lo < 40
}

// ----- Rendering ---------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Fmt {
    bold: bool,
    italic: bool,
    strike: bool,
    color: bool,
}

struct Writer {
    out: String,
    prefix: Vec<String>,
    line_start: bool,
    /// A list marker was just written: the first block continues its line.
    at_marker: bool,
    list_depth: usize,
}

impl Writer {
    fn prefix_str(&self) -> String {
        self.prefix.concat()
    }

    fn write(&mut self, s: &str) {
        if self.line_start {
            let p = self.prefix_str();
            self.out.push_str(&p);
            self.line_start = false;
        }
        self.out.push_str(s);
        self.at_marker = false;
    }

    fn newline(&mut self) {
        if self.at_marker {
            return;
        }
        if !self.line_start {
            self.out.push('\n');
            self.line_start = true;
        }
    }

    /// Ensures a blank line before the next block (a plain break inside lists).
    fn blank(&mut self) {
        self.newline();
        if self.out.is_empty() || self.at_marker || self.list_depth > 0 {
            return;
        }
        if !self.out.ends_with("\n\n") && !self.out.ends_with(">\n") {
            let p = self.prefix_str();
            self.out.push_str(p.trim_end());
            self.out.push('\n');
        } else if self.out.ends_with(">\n") && !self.out.ends_with("\n>\n") {
            // A quote line "> x\n" needs its own separator line.
            let p = self.prefix_str();
            self.out.push_str(p.trim_end());
            self.out.push('\n');
        }
    }
}

/// Converts an HTML fragment (as found on the pasteboard) to Markdown.
/// Returns an empty string when nothing visible remains.
pub fn html_to_markdown(html: &str) -> String {
    let html = match (
        html.find("<!--StartFragment-->"),
        html.find("<!--EndFragment-->"),
    ) {
        (Some(s), Some(e)) if s < e => &html[s + "<!--StartFragment-->".len()..e],
        _ => html,
    };
    // Code editors copy styled `white-space: pre` divs (syntax colours, a
    // background): plain text is the better paste there.
    if html.contains("white-space: pre;") || html.contains("white-space:pre;") {
        return String::new();
    }
    let tree = parse(html);
    let mut w = Writer {
        out: String::new(),
        prefix: Vec::new(),
        line_start: true,
        at_marker: false,
        list_depth: 0,
    };
    blocks(&mut w, &tree);
    let mut s = w.out.trim().to_string();
    // Collapse 3+ newlines produced by nested blocks.
    while s.contains("\n\n\n") {
        s = s.replace("\n\n\n", "\n\n");
    }
    s
}

fn is_block(n: &Node) -> bool {
    matches!(n, Node::El(e) if BLOCKS.contains(&e.tag.as_str()))
}

fn blocks(w: &mut Writer, nodes: &[Node]) {
    let mut run: Vec<&Node> = Vec::new();
    for n in nodes {
        if is_block(n) {
            flush_run(w, &mut run);
            if let Node::El(e) = n {
                block(w, e);
            }
        } else {
            run.push(n);
        }
    }
    flush_run(w, &mut run);
}

fn flush_run(w: &mut Writer, run: &mut Vec<&Node>) {
    if run.is_empty() {
        return;
    }
    let s = inline_nodes(run.iter().copied(), Fmt::default());
    run.clear();
    let s = tidy_inline(&s);
    if s.is_empty() {
        return;
    }
    w.blank();
    write_lines(w, &s, true);
}

/// Writes `s` line by line; escapes block syntax at the start of the first.
fn write_lines(w: &mut Writer, s: &str, escape_start: bool) {
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            w.newline();
        }
        let line = line.trim_end();
        if escape_start && i == 0 {
            w.write(&escape_line_start(line));
        } else {
            w.write(line);
        }
    }
}

fn escape_line_start(line: &str) -> String {
    let t = line.trim_start();
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    let numbered = digits > 0
        && matches!(t.as_bytes().get(digits), Some(b'.' | b')'))
        && t.as_bytes().get(digits + 1).is_none_or(|c| *c == b' ');
    let bullet = matches!(t.as_bytes().first(), Some(b'-' | b'+' | b'*' | b'>' | b'#'))
        && (t.len() == 1 || t.as_bytes()[1] == b' ' || t.starts_with('#') || t.starts_with("---"));
    if numbered {
        format!(
            "{}{}\\{}",
            &line[..line.len() - t.len()],
            &t[..digits],
            &t[digits..]
        )
    } else if bullet && !t.starts_with("**") {
        format!("{}\\{}", &line[..line.len() - t.len()], t)
    } else {
        line.to_string()
    }
}

/// Collapses whitespace runs, trims every line and drops empty edges.
fn tidy_inline(s: &str) -> String {
    let lines: Vec<String> = s
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    lines.join("\n").trim_matches('\n').trim().to_string()
}

fn block(w: &mut Writer, e: &El) {
    match e.tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = usize::from(e.tag.as_bytes()[1] - b'0');
            let s =
                tidy_inline(&inline_nodes(e.children.iter(), Fmt::default())).replace('\n', " ");
            if !s.is_empty() {
                w.blank();
                w.write(&format!("{} {s}", "#".repeat(level)));
                w.newline();
            }
        }
        "ul" | "ol" => list(w, e),
        "li" => {
            // A stray <li> outside a list.
            list_item(w, e, "- ");
        }
        "blockquote" => {
            w.blank();
            w.prefix.push("> ".into());
            blocks(w, &e.children);
            w.prefix.pop();
            w.blank();
        }
        "pre" => pre(w, e),
        "hr" => {
            w.blank();
            w.write("---");
            w.newline();
            w.blank();
        }
        "table" => table(w, e),
        _ => {
            // Containers: p, div, section, ... each is its own paragraph run.
            if e.tag == "p" || e.tag == "div" {
                w.blank();
            }
            blocks(w, &e.children);
            if e.tag == "p" {
                w.newline();
            }
        }
    }
}

fn list(w: &mut Writer, e: &El) {
    w.blank();
    let ordered = e.tag == "ol";
    let mut n: usize = e.attr("start").and_then(|s| s.parse().ok()).unwrap_or(1);
    w.list_depth += 1;
    for child in &e.children {
        if let Node::El(li) = child {
            if li.tag == "li" {
                let marker = if ordered {
                    format!("{n}. ")
                } else {
                    "- ".to_string()
                };
                n += 1;
                list_item(w, li, &marker);
            } else if BLOCKS.contains(&li.tag.as_str()) {
                block(w, li);
            }
        }
    }
    w.list_depth -= 1;
    w.newline();
    w.blank();
}

fn list_item(w: &mut Writer, li: &El, marker: &str) {
    w.newline();
    w.at_marker = false;
    w.write(marker);
    w.at_marker = true;
    w.prefix.push(" ".repeat(marker.len()));
    blocks(w, &li.children);
    w.prefix.pop();
    w.at_marker = false;
    w.newline();
}

fn text_of(nodes: &[Node], out: &mut String) {
    for n in nodes {
        match n {
            Node::Text(t) => out.push_str(t),
            Node::El(e) if e.tag == "br" => out.push('\n'),
            Node::El(e) if !SKIPPED.contains(&e.tag.as_str()) => text_of(&e.children, out),
            Node::El(_) => {}
        }
    }
}

fn fence_for(text: &str, min: usize) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(min))
}

fn pre(w: &mut Writer, e: &El) {
    let mut text = String::new();
    text_of(&e.children, &mut text);
    let text = text.replace('\u{a0}', " ");
    let text = text.trim_matches('\n');
    if text.trim().is_empty() {
        return;
    }
    let lang = e
        .children
        .iter()
        .find_map(|n| match n {
            Node::El(c) if c.tag == "code" => c.attr("class").and_then(|cl| {
                cl.split_whitespace()
                    .find_map(|c| c.strip_prefix("language-"))
            }),
            _ => None,
        })
        .unwrap_or("");
    let fence = fence_for(text, 3);
    w.blank();
    w.write(&format!("{fence}{lang}"));
    for line in text.split('\n') {
        w.newline();
        w.write(line.trim_end());
    }
    w.newline();
    w.write(&fence);
    w.newline();
    w.blank();
}

fn collect_rows<'a>(nodes: &'a [Node], rows: &mut Vec<&'a El>) {
    for n in nodes {
        if let Node::El(e) = n {
            match e.tag.as_str() {
                "tr" => rows.push(e),
                "thead" | "tbody" | "tfoot" => collect_rows(&e.children, rows),
                _ => {}
            }
        }
    }
}

fn table(w: &mut Writer, e: &El) {
    let mut rows = Vec::new();
    collect_rows(&e.children, &mut rows);
    let grid: Vec<Vec<String>> = rows
        .iter()
        .map(|tr| {
            tr.children
                .iter()
                .filter_map(|c| match c {
                    Node::El(cell) if matches!(cell.tag.as_str(), "td" | "th") => {
                        let s = tidy_inline(&inline_nodes(cell.children.iter(), Fmt::default()));
                        Some(s.replace('\n', " ").replace('|', "\\|"))
                    }
                    _ => None,
                })
                .collect()
        })
        .filter(|r: &Vec<String>| !r.is_empty())
        .collect();
    let cols = grid.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    w.blank();
    for (i, row) in grid.iter().enumerate() {
        let cells: Vec<&str> = (0..cols)
            .map(|c| row.get(c).map_or("", String::as_str))
            .collect();
        w.write(&format!("| {} |", cells.join(" | ")));
        w.newline();
        if i == 0 {
            w.write(&format!("|{}", " --- |".repeat(cols)));
            w.newline();
        }
    }
    w.blank();
}

// ----- Inline ------------------------------------------------------------------------

fn inline_nodes<'a>(nodes: impl Iterator<Item = &'a Node>, f: Fmt) -> String {
    let mut out = String::new();
    for n in nodes {
        match n {
            Node::Text(t) => out.push_str(&escape_text(&t.replace('\u{a0}', " "))),
            Node::El(e) => inline_el(e, f, &mut out),
        }
    }
    out
}

fn escape_text(t: &str) -> String {
    let mut s = String::with_capacity(t.len());
    for c in t.chars() {
        if matches!(c, '\\' | '*' | '`' | '<') {
            s.push('\\');
        }
        s.push(c);
    }
    s
}

/// Wraps `inner` in `marker`, keeping edge whitespace outside it.
fn wrap(marker: &str, inner: String) -> String {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return inner;
    }
    let lead = &inner[..inner.len() - inner.trim_start().len()];
    let trail = &inner[inner.trim_end().len()..];
    format!("{lead}{marker}{trimmed}{marker}{trail}")
}

fn inline_el(e: &El, f: Fmt, out: &mut String) {
    let tag = e.tag.as_str();
    if SKIPPED.contains(&tag) {
        return;
    }
    let kids = |f: Fmt| inline_nodes(e.children.iter(), f);
    let style = e.attr("style").unwrap_or("");
    match tag {
        "br" => out.push('\n'),
        "strong" | "b" if !f.bold => out.push_str(&wrap("**", kids(Fmt { bold: true, ..f }))),
        "em" | "i" | "cite" if !f.italic => {
            out.push_str(&wrap("*", kids(Fmt { italic: true, ..f })));
        }
        "del" | "s" | "strike" if !f.strike => {
            out.push_str(&wrap("~~", kids(Fmt { strike: true, ..f })));
        }
        "code" | "kbd" | "samp" | "tt" => {
            let mut t = String::new();
            text_of(&e.children, &mut t);
            let t = t.replace(['\u{a0}', '\n'], " ");
            let t = t.trim();
            if !t.is_empty() {
                let fence = fence_for(t, 1);
                let pad = if t.starts_with('`') || t.ends_with('`') {
                    " "
                } else {
                    ""
                };
                out.push_str(&format!("{fence}{pad}{t}{pad}{fence}"));
            }
        }
        "a" => {
            let text = kids(f);
            let href = e.attr("href").unwrap_or("").trim();
            let t = text.trim();
            if href.is_empty()
                || href.starts_with('#')
                || href.to_ascii_lowercase().starts_with("javascript:")
                || t.is_empty()
            {
                out.push_str(&text);
            } else {
                let dest = href
                    .replace(' ', "%20")
                    .replace('(', "%28")
                    .replace(')', "%29");
                out.push_str(&format!("[{}]({dest})", t.replace('\n', " ")));
            }
        }
        "img" => {
            let src = e.attr("src").unwrap_or("");
            if !src.is_empty() && !src.starts_with("data:") {
                let alt = e.attr("alt").unwrap_or("").replace(['[', ']'], "");
                let dest = src
                    .replace(' ', "%20")
                    .replace('(', "%28")
                    .replace(')', "%29");
                out.push_str(&format!("![{alt}]({dest})"));
            }
        }
        "input" => {
            if e.attr("type") == Some("checkbox") {
                out.push_str(if e.attr("checked").is_some() {
                    "[x] "
                } else {
                    "[ ] "
                });
            }
        }
        _ => {
            // span / font / u / mark / unknown: honour colour and weight.
            let mut inner_f = f;
            let mut open = String::new();
            let mut close = String::new();
            let color = if f.color {
                None
            } else if tag == "font" {
                e.attr("color").and_then(parse_color)
            } else {
                style_color(style)
            };
            let bold = !f.bold
                && style_value(style, "font-weight")
                    .is_some_and(|v| v == "bold" || v.parse::<u32>().is_ok_and(|n| n >= 600));
            let italic = !f.italic && style_value(style, "font-style").as_deref() == Some("italic");
            let mono = style_value(style, "font-family").is_some_and(|v| {
                ["monospace", "courier", "menlo", "consolas", "monaco"]
                    .iter()
                    .any(|m| v.contains(m))
            });
            if bold {
                inner_f.bold = true;
            }
            if italic {
                inner_f.italic = true;
            }
            let mut inner = inline_nodes(e.children.iter(), {
                let mut g = inner_f;
                if color.is_some_and(|c| !is_neutral(c)) {
                    g.color = true;
                }
                g
            });
            if mono {
                let t = inner.replace('\\', "");
                let t = t.trim();
                if !t.is_empty() && !t.contains('`') && !t.contains('\n') {
                    inner = format!("`{t}`");
                }
            }
            if bold {
                inner = wrap("**", inner);
            }
            if italic {
                inner = wrap("*", inner);
            }
            if let Some(c) = color.filter(|&c| !is_neutral(c)) {
                if !inner.trim().is_empty() && !inner.contains('\n') {
                    open = format!("<span style=\"color:#{c:06X}\">");
                    close = "</span>".to_string();
                    let lead = inner.len() - inner.trim_start().len();
                    let trail = inner.len() - inner.trim_end().len();
                    let (a, rest) = inner.split_at(lead);
                    let (mid, z) = rest.split_at(rest.len() - trail);
                    out.push_str(&format!("{a}{open}{mid}{close}{z}"));
                    return;
                }
            }
            out.push_str(&open);
            out.push_str(&inner);
            out.push_str(&close);
            if BLOCKS.contains(&tag) {
                out.push(' ');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md(html: &str) -> String {
        html_to_markdown(html)
    }

    #[test]
    fn headings_paragraphs_and_inline_marks() {
        let s = md("<h2>Title</h2><p>Some <strong>bold</strong> and <em>it</em> and <code>x</code>.</p><p>Next</p>");
        assert_eq!(s, "## Title\n\nSome **bold** and *it* and `x`.\n\nNext");
    }

    #[test]
    fn nested_lists() {
        let s = md("<ul><li>a<ul><li>b</li><li>c</li></ul></li><li>d</li></ul><ol><li>x</li><li>y</li></ol>");
        assert_eq!(s, "- a\n  - b\n  - c\n- d\n\n1. x\n2. y");
    }

    #[test]
    fn list_items_wrapping_paragraphs_stay_tight() {
        let s = md("<ul><li><p>one</p></li><li><p>two</p></li></ul>");
        assert_eq!(s, "- one\n- two");
    }

    #[test]
    fn tables() {
        let s = md("<table><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>1</td><td>x | y</td></tr><tr><td>2</td></tr></tbody></table>");
        assert_eq!(s, "| A | B |\n| --- | --- |\n| 1 | x \\| y |\n| 2 |  |");
    }

    #[test]
    fn code_blocks_keep_language_and_text() {
        let s = md(
            "<p>Run:</p><pre><code class=\"language-rust\">fn a() {\n    1 &lt; 2\n}</code></pre>",
        );
        assert_eq!(s, "Run:\n\n```rust\nfn a() {\n    1 < 2\n}\n```");
    }

    #[test]
    fn links_images_and_entities() {
        let s = md("<p>See <a href=\"https://x.com/a b\">this &amp; that</a> <img src=\"https://x.com/i.png\" alt=\"pic\"></p>");
        assert_eq!(
            s,
            "See [this & that](https://x.com/a%20b) ![pic](https://x.com/i.png)"
        );
    }

    #[test]
    fn blockquote_and_rule() {
        assert_eq!(
            md("<blockquote><p>q</p></blockquote><hr><p>z</p>"),
            "> q\n\n---\n\nz"
        );
    }

    #[test]
    fn real_colours_survive_greys_do_not() {
        let s = md("<p><span style=\"color: rgb(31, 31, 31)\">plain</span> <span style=\"color:#d93025\">red</span></p>");
        assert_eq!(s, "plain <span style=\"color:#D93025\">red</span>");
    }

    #[test]
    fn task_lists_and_chrome_fragment_markers() {
        let s = md("<html><body><!--StartFragment--><ul><li><input type=\"checkbox\" checked> done</li><li><input type=\"checkbox\"> todo</li></ul><!--EndFragment--></body></html>");
        assert_eq!(s, "- [x] done\n- [ ] todo");
    }

    #[test]
    fn style_and_script_are_dropped_and_specials_escaped() {
        let s =
            md("<style>p{}</style><script>x()</script><p>2 * 3 &lt;b&gt;</p><p>- not a list</p>");
        assert_eq!(s, "2 \\* 3 \\<b>\n\n\\- not a list");
    }

    #[test]
    fn google_docs_style_spans() {
        let s = md("<p><span style=\"font-weight:700\">bold</span> <span style=\"font-style:italic\">it</span></p>");
        assert_eq!(s, "**bold** *it*");
    }

    #[test]
    fn editor_copies_fall_back_to_plain_text() {
        assert_eq!(
            md("<div style=\"color:#d4d4d4;white-space: pre;\"><span style=\"color:#569cd6\">let</span> x</div>"),
            ""
        );
    }

    #[test]
    fn plain_garbage_is_not_lost() {
        assert_eq!(md("just text"), "just text");
        assert_eq!(md("a < b"), "a \\< b");
        assert_eq!(md(""), "");
    }
}
