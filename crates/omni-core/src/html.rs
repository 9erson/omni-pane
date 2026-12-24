//! Forgiving HTML tokenizing for the tools that work on HTML source: the
//! indenter and the lossy text and Markdown converters. Nothing here
//! validates, and no input is an error.

/// One source token; `start..end` is its byte range.
#[derive(Debug)]
struct Token<'a> {
    kind: Kind,
    start: usize,
    end: usize,
    raw: &'a str,
}

#[derive(Debug, PartialEq)]
enum Kind {
    Text,
    /// Comments, doctypes, CDATA and processing instructions.
    Markup,
    Open {
        name: String,
        self_closing: bool,
    },
    Close {
        name: String,
    },
}

/// Elements whose content is not markup.
const RAW_TEXT: [&str; 4] = ["script", "style", "textarea", "title"];

const VOID: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

fn find_ignore_case(haystack: &[u8], needle: &str) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// End of the tag starting at `<`, past its `>`, honoring quoted attribute
/// values.
fn tag_end(bytes: &[u8]) -> Option<usize> {
    let mut quote = None;
    let mut after_equals = false;
    for (i, &b) in bytes.iter().enumerate().skip(1) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None => match b {
                b'>' => return Some(i + 1),
                b'"' | b'\'' if after_equals => quote = Some(b),
                // A new tag starts before this one closed.
                b'<' => return None,
                _ => {}
            },
        }
        if quote.is_none() && !b.is_ascii_whitespace() {
            after_equals = b == b'=';
        }
    }
    None
}

/// The length and kind of the construct at `<`, or `None` for a literal `<`.
fn construct(rest: &str) -> Option<(usize, Kind)> {
    let bytes = rest.as_bytes();
    let closed_by = |end: &str| rest.find(end).map_or(rest.len(), |i| i + end.len());
    match bytes.get(1)? {
        b'!' if rest.starts_with("<!--") => Some((
            rest[4..].find("-->").map_or(rest.len(), |i| i + 7),
            Kind::Markup,
        )),
        b'!' if rest.starts_with("<![CDATA[") => Some((closed_by("]]>"), Kind::Markup)),
        b'!' | b'?' => Some((closed_by(">"), Kind::Markup)),
        &first => {
            let closing = first == b'/';
            let name_start = if closing { 2 } else { 1 };
            if !bytes.get(name_start)?.is_ascii_alphabetic() {
                return None;
            }
            let name: String = rest[name_start..]
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '/' | '>' | '<'))
                .collect::<String>()
                .to_ascii_lowercase();
            let end = tag_end(bytes)?;
            let kind = if closing {
                Kind::Close { name }
            } else {
                let self_closing = rest[..end].ends_with("/>");
                Kind::Open { name, self_closing }
            };
            Some((end, kind))
        }
    }
}

fn tokenize(src: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    let push = |tokens: &mut Vec<_>, kind, start: usize, end: usize| {
        if end > start {
            tokens.push(Token {
                kind,
                start,
                end,
                raw: &src[start..end],
            });
        }
    };
    let (mut text_start, mut at) = (0, 0);
    while let Some(found) = src[at..].find('<') {
        let start = at + found;
        let Some((len, kind)) = construct(&src[start..]) else {
            at = start + 1;
            continue;
        };
        push(&mut tokens, Kind::Text, text_start, start);
        let mut end = start + len;
        let raw_name = match &kind {
            Kind::Open {
                name,
                self_closing: false,
            } if RAW_TEXT.contains(&name.as_str()) => Some(name.clone()),
            _ => None,
        };
        push(&mut tokens, kind, start, end);
        if let Some(name) = raw_name {
            let close = find_ignore_case(&src.as_bytes()[end..], &format!("</{name}"))
                .map_or(src.len(), |i| end + i);
            push(&mut tokens, Kind::Text, end, close);
            end = close;
        }
        (text_start, at) = (end, end);
    }
    push(&mut tokens, Kind::Text, text_start, src.len());
    tokens
}

/// Elements whose edges are line boundaries, so whitespace around them never
/// shows. Anything not listed, custom elements included, may sit inside a line
/// of text, where added whitespace would.
const BLOCK: [&str; 60] = [
    "address",
    "article",
    "aside",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "legend",
    "li",
    "listing",
    "main",
    "menu",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "plaintext",
    "pre",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "ul",
    "xmp",
];

/// Elements that render nothing: on their own line where a line break is
/// already harmless, otherwise left touching the text around them.
const HIDDEN: [&str; 9] = [
    "area", "base", "link", "meta", "param", "script", "source", "style", "track",
];

fn is_block(name: &str) -> bool {
    BLOCK.contains(&name)
}

fn is_hidden(name: &str) -> bool {
    HIDDEN.contains(&name)
}

fn is_inline(name: &str) -> bool {
    !is_block(name) && !is_hidden(name)
}

/// Whether opening `next` ends a still-open `top` whose close tag HTML lets
/// authors leave out.
fn implies_close(next: &str, top: &str) -> bool {
    match top {
        "li" => next == "li",
        "p" => is_block(next),
        "dt" | "dd" => matches!(next, "dt" | "dd"),
        "option" => matches!(next, "option" | "optgroup"),
        "td" | "th" => matches!(next, "td" | "th" | "tr" | "tbody" | "tfoot"),
        "tr" => matches!(next, "tr" | "tbody" | "tfoot"),
        "thead" | "tbody" => matches!(next, "tbody" | "tfoot"),
        _ => false,
    }
}

const INDENT: &str = "  ";
/// Deeper nesting stops indenting, so pathological input stays linear.
const MAX_DEPTH: usize = 64;
/// An element with only inline content stays on one line up to this width.
const ONE_LINE: usize = 100;

/// Open elements remembered for matching close tags.
const MAX_OPEN: usize = 1024;

fn is_space(c: char) -> bool {
    c.is_ascii_whitespace()
}

struct Open {
    name: String,
    block: bool,
    /// Whether its content is indented one level.
    indent: bool,
}

#[derive(Default)]
struct Lines {
    out: String,
    line: String,
    /// Indentation of `line`, fixed when its first content arrives.
    line_depth: usize,
    stack: Vec<Open>,
    depth: usize,
    /// A source newline has been seen since the last content.
    newline: bool,
    blank: bool,
}

impl Lines {
    fn emit_at(&mut self, depth: usize, content: &str) {
        if self.blank && !self.out.is_empty() {
            self.out.push('\n');
        }
        self.blank = false;
        self.newline = false;
        for _ in 0..depth {
            self.out.push_str(INDENT);
        }
        self.out.push_str(content);
        // Unclosed verbatim content can already end the file with a newline.
        if !content.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn emit(&mut self, content: &str) {
        self.emit_at(self.depth, content);
    }

    fn flush(&mut self) {
        let line = std::mem::take(&mut self.line);
        let line = line.trim_end_matches(is_space);
        if !line.is_empty() {
            self.emit_at(self.line_depth, line);
        }
    }

    fn inline(&mut self, raw: &str) {
        if self.line.is_empty() {
            self.line_depth = self.depth;
        }
        self.newline = false;
        self.line.push_str(raw);
    }

    /// Content that renders nothing. A line break next to it would show when
    /// it touches text, so there it stays in the line.
    fn hidden(&mut self, raw: &str) {
        if self.line.is_empty() || self.line.ends_with(is_space) {
            self.flush();
            self.emit(raw);
        } else {
            self.inline(raw);
        }
    }

    fn push(&mut self, name: &str, block: bool, indent: bool) {
        if self.stack.len() < MAX_OPEN {
            let indent = indent && self.depth < MAX_DEPTH;
            self.depth += usize::from(indent);
            self.stack.push(Open {
                name: name.to_owned(),
                block,
                indent,
            });
        }
    }

    fn pop_to(&mut self, len: usize) {
        for open in self.stack.drain(len..) {
            self.depth -= usize::from(open.indent);
        }
    }

    /// Text keeps the author's own line breaks and at most one blank line.
    fn text(&mut self, raw: &str) {
        for (i, part) in raw.split('\n').enumerate() {
            if i > 0 {
                if self.line.is_empty() {
                    // A second newline with nothing between: a blank line.
                    self.blank |= self.newline;
                } else {
                    self.flush();
                }
                self.newline = true;
            }
            let part = part.trim_end_matches('\r');
            if !self.line.is_empty() {
                self.line.push_str(part);
            } else if !part.trim_start_matches(is_space).is_empty() {
                self.inline(part.trim_start_matches(is_space));
            }
        }
    }
}

/// Whether a line break already follows an open tag, or is harmless there.
fn breaks_after(next: Option<&Token>) -> bool {
    next.is_some_and(|token| match &token.kind {
        Kind::Text => token
            .raw
            .chars()
            .take_while(|c| is_space(*c))
            .any(|c| c == '\n'),
        Kind::Open { name, .. } => is_block(name),
        _ => false,
    })
}

/// The index past the close tag matching the open tag at `open`, when
/// everything between is inline and fits on one line.
fn one_line(tokens: &[Token], open: usize) -> Option<usize> {
    let Kind::Open { name, .. } = &tokens[open].kind else {
        return None;
    };
    let mut width = 0;
    for (i, token) in tokens.iter().enumerate().skip(open) {
        width += token.raw.len();
        if width > ONE_LINE || token.raw.contains('\n') {
            return None;
        }
        match &token.kind {
            Kind::Close { name: close } if close == name => return Some(i + 1),
            Kind::Close { name } if !is_inline(name) => return None,
            Kind::Open { name, .. } if i > open && !is_inline(name) => return None,
            _ => {}
        }
    }
    None
}

/// Index past the element opened at `open`, or past the end when unclosed.
fn element_end(tokens: &[Token], open: usize, element: &str) -> usize {
    tokens[open..]
        .iter()
        .position(|t| matches!(&t.kind, Kind::Close { name } if name == element))
        .map_or(tokens.len(), |i| open + i + 1)
}

/// Re-indent HTML: block elements on their own lines, two spaces per level.
/// Whitespace is only added where a page does not show it, going by the
/// elements' default styles.
/// `pre`, `textarea`, `script`, `style` content and comments are copied
/// exactly. Malformed input is indented as far as it can be understood.
pub fn format(text: &str) -> String {
    let crlf = text.contains("\r\n");
    let src = if crlf {
        text.replace("\r\n", "\n")
    } else {
        text.to_owned()
    };
    let tokens = tokenize(&src);
    let mut lines = Lines::default();
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        i += 1;
        match &token.kind {
            Kind::Text => lines.text(token.raw),
            Kind::Markup => {
                if lines.line.is_empty() {
                    lines.emit(token.raw);
                } else {
                    lines.inline(token.raw);
                }
            }
            Kind::Open { name, self_closing } => {
                if matches!(name.as_str(), "pre" | "script" | "style" | "textarea") && !self_closing
                {
                    let end = element_end(&tokens, i - 1, name);
                    let verbatim = &src[token.start..tokens[end - 1].end];
                    let closed = matches!(tokens[end - 1].kind, Kind::Close { .. });
                    if !closed {
                        // The rest of the file: nothing after it to protect.
                        lines.inline(verbatim);
                        let line = std::mem::take(&mut lines.line);
                        lines.emit_at(lines.line_depth, &line);
                    } else if name == "textarea" {
                        lines.inline(verbatim);
                    } else if name == "pre" {
                        lines.flush();
                        lines.emit(verbatim);
                    } else {
                        lines.hidden(verbatim);
                    }
                    i = end;
                    continue;
                }
                if is_hidden(name) {
                    lines.hidden(token.raw);
                    continue;
                }
                let empty = *self_closing || VOID.contains(&name.as_str());
                if !is_block(name) {
                    let own_line = !empty && lines.line.is_empty() && breaks_after(tokens.get(i));
                    lines.inline(token.raw);
                    if own_line {
                        lines.flush();
                    }
                    if !empty {
                        lines.push(name, false, own_line);
                    }
                    continue;
                }
                lines.flush();
                while let Some(at) = lines.stack.iter().rposition(|open| open.block)
                    && implies_close(name, &lines.stack[at].name)
                {
                    lines.pop_to(at);
                }
                if empty {
                    lines.emit(token.raw);
                } else if let Some(end) = one_line(&tokens, i - 1) {
                    lines.emit(&src[token.start..tokens[end - 1].end]);
                    i = end;
                } else {
                    lines.emit(token.raw);
                    lines.push(name, true, true);
                }
            }
            Kind::Close { name } if is_block(name) => {
                lines.flush();
                if let Some(at) = lines.stack.iter().rposition(|open| open.name == *name) {
                    lines.pop_to(at);
                }
                lines.emit(token.raw);
            }
            Kind::Close { name } => {
                let found = lines
                    .stack
                    .iter()
                    .enumerate()
                    .rev()
                    .take_while(|(_, open)| !open.block)
                    .find(|(_, open)| open.name == *name)
                    .map(|(at, _)| at);
                if let Some(at) = found {
                    lines.pop_to(at);
                }
                lines.inline(token.raw);
            }
        }
    }
    lines.flush();
    let mut out = lines.out;
    if !src.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    if out.is_empty() {
        return text.to_owned();
    }
    if crlf { out.replace('\n', "\r\n") } else { out }
}

/// Decode one `name;` or `#123;` reference body (the text after `&`),
/// returning its value and the bytes consumed. Names follow HTML's full
/// table, borrowed from the CommonMark parser.
pub(crate) fn decode_reference(body: &str) -> Option<(String, usize)> {
    let semicolon = body
        .bytes()
        .take(40)
        .position(|b| !(b.is_ascii_alphanumeric() || b == b'#'))?;
    if body.as_bytes()[semicolon] != b';' || semicolon == 0 {
        return None;
    }
    let name = &body[..semicolon];
    let value = if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None if number.bytes().all(|b| b.is_ascii_digit()) => number.parse().ok()?,
            None => return None,
        };
        char::from_u32(code).filter(|c| *c != '\0')?.to_string()
    } else {
        use pulldown_cmark::{Event, Parser};
        if !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let source = format!("&{name};");
        let decoded: String = Parser::new(&source)
            .filter_map(|event| match event {
                Event::Text(text) => Some(text.into_string()),
                _ => None,
            })
            .collect();
        if decoded == source {
            return None;
        }
        decoded
    };
    Some((value, semicolon + 1))
}

/// Decode what decodes and keep the rest as written.
fn decode_lossy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        match decode_reference(rest) {
            Some((value, used)) => {
                out.push_str(&value);
                rest = &rest[used..];
            }
            None => out.push('&'),
        }
    }
    out.push_str(rest);
    out
}

/// The decoded value of `attr` in an open tag.
fn attribute(tag: &str, attr: &str) -> Option<String> {
    let mut rest = tag.trim_start_matches('<').trim_end_matches('>');
    // Skip the element name.
    rest = &rest[rest.find(|c: char| c.is_whitespace())?..];
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if rest.is_empty() {
            return None;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '=' || c == '/')
            .unwrap_or(rest.len())
            .max(rest.chars().next().map_or(1, char::len_utf8));
        let name = &rest[..end];
        rest = rest[end..].trim_start();
        let mut value = "";
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            (value, rest) = match after.chars().next() {
                Some(q @ ('"' | '\'')) => after[1..].split_once(q).unwrap_or((&after[1..], "")),
                _ => after.split_at(after.find(char::is_whitespace).unwrap_or(after.len())),
            };
        }
        if name.eq_ignore_ascii_case(attr) {
            return Some(decode_lossy(value));
        }
    }
}

/// Text output with whitespace collapsed the way a page renders it.
#[derive(Default)]
struct Writer {
    out: String,
    breaks: usize,
    space: bool,
    /// Opening markers waiting for content, so they hug the first word.
    pending: Vec<&'static str>,
    quote: usize,
}

impl Writer {
    fn break_line(&mut self, count: usize) {
        self.breaks = self.breaks.max(count);
        self.space = false;
    }

    fn start(&mut self) {
        if self.breaks > 0 || self.out.is_empty() {
            if !self.out.is_empty() {
                for _ in 0..self.breaks {
                    self.out.push('\n');
                }
            }
            for _ in 0..self.quote.min(8) {
                self.out.push_str("> ");
            }
        } else if self.space && !self.out.ends_with([' ', '\n', '\t']) {
            self.out.push(' ');
        }
        self.breaks = 0;
        self.space = false;
    }

    fn word(&mut self, word: &str) {
        self.start();
        for marker in self.pending.drain(..) {
            self.out.push_str(marker);
        }
        self.out.push_str(word);
    }

    fn text(&mut self, text: &str) {
        let space = |c: char| c.is_ascii_whitespace();
        if text.starts_with(space) {
            self.space = true;
        }
        for (i, word) in text.split(space).filter(|w| !w.is_empty()).enumerate() {
            self.space |= i > 0;
            self.word(word);
        }
        if text.ends_with(space) {
            self.space = true;
        }
    }

    fn open(&mut self, marker: &'static str) {
        // Deeper runs of empty elements carry nothing worth marking.
        if self.pending.len() < 64 {
            self.pending.push(marker);
        }
    }

    /// Close a marker; an element with no content leaves nothing behind.
    fn close(&mut self, marker: &'static str, closing: &str) {
        match self.pending.iter().rposition(|m| *m == marker) {
            Some(at) => {
                self.pending.remove(at);
            }
            None => self.out.push_str(closing),
        }
    }
}

fn heading_level(name: &str) -> Option<usize> {
    match name.as_bytes() {
        [b'h', level @ b'1'..=b'6'] => Some(usize::from(level - b'0')),
        _ => None,
    }
}

const HASHES: [&str; 6] = ["# ", "## ", "### ", "#### ", "##### ", "###### "];

fn convert(text: &str, markdown: bool) -> String {
    let tokens = tokenize(text);
    let mut w = Writer::default();
    // `None` for bullets, the next number for ordered lists.
    let mut lists: Vec<Option<u32>> = Vec::new();
    let mut links: Vec<String> = Vec::new();
    let mut pre = false;
    // Cells written in the current row, and rows in the current table.
    let (mut cells, mut rows) = (0usize, 0usize);
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        i += 1;
        match &token.kind {
            Kind::Markup => {}
            Kind::Text if pre => {
                if !token.raw.is_empty() {
                    w.start();
                    w.out.push_str(&decode_lossy(token.raw));
                }
            }
            Kind::Text => w.text(&decode_lossy(token.raw)),
            Kind::Open { name, self_closing } => match name.as_str() {
                "script" | "style" | "template" | "title" if !self_closing => {
                    i = element_end(&tokens, i - 1, name);
                }
                "br" => w.break_line(1),
                "hr" => {
                    w.break_line(2);
                    if markdown {
                        w.word("---");
                    }
                    w.break_line(2);
                }
                "img" => {
                    let alt = attribute(token.raw, "alt").unwrap_or_default();
                    match attribute(token.raw, "src") {
                        Some(src) if markdown => w.word(&std::format!("![{alt}]({src})")),
                        _ => w.text(&alt),
                    }
                }
                "a" if markdown && !self_closing => {
                    let href = attribute(token.raw, "href");
                    if href.is_some() {
                        w.open("[");
                    }
                    links.push(href.unwrap_or_default());
                }
                "em" | "i" if markdown => w.open("*"),
                "strong" | "b" if markdown => w.open("**"),
                "code" if markdown && !pre => w.open("`"),
                "pre" => {
                    w.break_line(2);
                    if markdown {
                        w.word("```");
                        w.break_line(1);
                    }
                    w.start();
                    pre = true;
                }
                "blockquote" => {
                    w.break_line(2);
                    if markdown {
                        w.quote += 1;
                    }
                }
                "ul" | "ol" => {
                    w.break_line(if lists.is_empty() { 2 } else { 1 });
                    lists.push((name == "ol").then_some(1));
                }
                "li" => {
                    w.break_line(1);
                    let indent = INDENT.repeat(lists.len().saturating_sub(1).min(16));
                    let marker = match lists.last_mut() {
                        Some(Some(n)) => {
                            let marker = std::format!("{n}.");
                            *n += 1;
                            marker
                        }
                        _ => "-".to_owned(),
                    };
                    w.word(&std::format!("{indent}{marker}"));
                    w.space = true;
                }
                "table" => {
                    w.break_line(2);
                    rows = 0;
                }
                "tr" => {
                    w.break_line(1);
                    cells = 0;
                }
                "td" | "th" => {
                    if markdown {
                        w.word(if cells == 0 { "|" } else { " |" });
                        w.space = true;
                    } else if cells > 0 {
                        w.out.push('\t');
                        w.space = false;
                    }
                    cells += 1;
                }
                name => {
                    if let Some(level) = heading_level(name) {
                        w.break_line(2);
                        if markdown {
                            w.open(HASHES[level - 1]);
                        }
                    } else if is_block(name) {
                        w.break_line(if name == "p" { 2 } else { 1 });
                    }
                }
            },
            Kind::Close { name } => match name.as_str() {
                "a" if markdown => {
                    if let Some(href) = links.pop()
                        && !href.is_empty()
                    {
                        w.close("[", &std::format!("]({href})"));
                    }
                }
                "em" | "i" if markdown => w.close("*", "*"),
                "strong" | "b" if markdown => w.close("**", "**"),
                "code" if markdown && !pre => w.close("`", "`"),
                "pre" => {
                    pre = false;
                    if markdown {
                        if !w.out.ends_with('\n') {
                            w.out.push('\n');
                        }
                        w.out.push_str("```");
                    }
                    w.break_line(2);
                }
                "blockquote" => {
                    w.quote = w.quote.saturating_sub(1);
                    w.break_line(2);
                }
                "ul" | "ol" => {
                    lists.pop();
                    w.break_line(if lists.is_empty() { 2 } else { 1 });
                }
                "tr" if markdown && cells > 0 => {
                    w.out.push_str(" |");
                    if rows == 0 {
                        w.out.push('\n');
                        w.out.push_str(&"| --- ".repeat(cells.min(64)));
                        w.out.push('|');
                    }
                    rows += 1;
                    cells = 0;
                }
                "table" | "p" => w.break_line(2),
                name => {
                    if let Some(level) = heading_level(name) {
                        w.pending.retain(|m| *m != HASHES[level - 1]);
                        w.break_line(2);
                    } else if is_block(name) && !matches!(name, "td" | "th") {
                        w.break_line(1);
                    }
                }
            },
        }
    }
    let mut out = w.out;
    out.truncate(out.trim_end().len());
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// The outline's row budget, matching the editor outline.
pub const HEADING_BUDGET: usize = 40;

#[derive(Debug, PartialEq, Eq)]
pub struct Heading {
    /// Byte offset of the heading's `<`.
    pub byte: usize,
    pub level: u8,
    pub title: String,
}

#[derive(Debug, Default)]
pub struct HeadingIndex {
    pub headings: Vec<Heading>,
    pub truncated: bool,
}

impl HeadingIndex {
    /// The first [`HEADING_BUDGET`] `h1`–`h6` elements in source order.
    pub fn new(text: &str) -> Self {
        let tokens = tokenize(text);
        let mut index = Self::default();
        let mut i = 0;
        while i < tokens.len() {
            let token = &tokens[i];
            i += 1;
            let Kind::Open { name, .. } = &token.kind else {
                continue;
            };
            let Some(level) = heading_level(name) else {
                continue;
            };
            if index.headings.len() == HEADING_BUDGET {
                index.truncated = true;
                break;
            }
            // The title ends at any heading tag, so an unclosed one cannot
            // swallow the page.
            let mut title = Writer::default();
            while let Some(next) = tokens.get(i) {
                match &next.kind {
                    Kind::Open { name, .. } | Kind::Close { name }
                        if heading_level(name).is_some() =>
                    {
                        break;
                    }
                    Kind::Text if title.out.len() < 120 => title.text(&decode_lossy(next.raw)),
                    _ => {}
                }
                i += 1;
            }
            let mut title = title.out;
            if let Some((end, _)) = title.char_indices().nth(120) {
                title.truncate(end);
                title.push('…');
            }
            index.headings.push(Heading {
                byte: token.start,
                level: level as u8,
                title,
            });
        }
        index
    }
}

/// The readable text of a page. Lossy by design.
pub fn to_plain_text(text: &str) -> String {
    convert(text, false)
}

/// A page's structure as Markdown: headings, lists, emphasis, links, code and
/// tables, best effort. Lossy by design.
pub fn to_markdown(text: &str) -> String {
    convert(text, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(input: &str, expected: &str) {
        assert_eq!(format(input), expected);
        assert_eq!(format(expected), expected, "idempotent");
    }

    #[test]
    fn minified_markup_is_indented() {
        check(
            "<!DOCTYPE html><html><head><meta charset=utf-8><title>T</title></head><body><div class=\"a>b\"><p>Hi <b>there</b></p><br></div></body></html>",
            "<!DOCTYPE html>\n<html>\n  <head>\n    <meta charset=utf-8>\n    <title>T</title>\n  </head>\n  <body>\n    <div class=\"a>b\">\n      <p>Hi <b>there</b></p>\n      <br>\n    </div>\n  </body>\n</html>",
        );
    }

    #[test]
    fn author_line_breaks_and_one_blank_line_survive() {
        check(
            "<div>\n\n\n      one\n two\n\n</div>\n",
            "<div>\n\n  one\n  two\n\n</div>\n",
        );
        check(
            "<div>\r\n<hr/>\r\n</div>\r\n",
            "<div>\r\n  <hr/>\r\n</div>\r\n",
        );
    }

    #[test]
    fn verbatim_content_and_comments_are_untouched() {
        check(
            "<div><pre>  a\n    b </pre><script>if (a<b) { x=\"</div>\" }\n</script><style> p{}\n</style><!-- <p>\n  c --><textarea>\n x </textarea></div>",
            "<div>\n  <pre>  a\n    b </pre>\n  <script>if (a<b) { x=\"</div>\" }\n</script>\n  <style> p{}\n</style>\n  <!-- <p>\n  c -->\n  <textarea>\n x </textarea>\n</div>",
        );
    }

    #[test]
    fn omitted_close_tags_do_not_drift() {
        check(
            "<ul><li>a<li>b</ul><p>x<p>y",
            "<ul>\n  <li>\n    a\n  <li>\n    b\n</ul>\n<p>\n  x\n<p>\n  y",
        );
    }

    #[test]
    fn no_whitespace_is_added_where_a_page_would_show_it() {
        for same in [
            "<p>a<my-icon></my-icon>b<output>5</output>€</p>",
            "<span>$<meta itemprop=x content=USD>9</span>",
            "a<script>x()</script>b",
            "a<style>p{}</style>b<svg><path/></svg>c",
        ] {
            assert_eq!(to_plain_text(&format(same)), to_plain_text(same), "{same}");
            assert_eq!(format(&format(same)), format(same), "{same}");
        }
        check(
            "a<my-x></my-x>b<script>x()</script>c",
            "a<my-x></my-x>b<script>x()</script>c",
        );
        check(
            "a<select><option>x</option></select>b",
            "a<select>\n<option>x</option>\n</select>b",
        );
        // A literal no-break space is content.
        check(
            "<div>\u{a0}\n<p>x</p></div>",
            "<div>\n  \u{a0}\n  <p>x</p>\n</div>",
        );
    }

    #[test]
    fn multi_line_inline_and_custom_elements_indent() {
        check(
            "<my-app>\n<span>\n<b>x</b> <span>y</span>\n</span>\n</my-app>\n",
            "<my-app>\n  <span>\n    <b>x</b> <span>y</span>\n  </span>\n</my-app>\n",
        );
        check(
            "<select><option>a</option><option>b</option></select>",
            "<select>\n  <option>a</option>\n  <option>b</option>\n</select>",
        );
    }

    #[test]
    fn malformed_input_never_fails_and_settles() {
        for input in [
            "</div></p>",
            "<div><span></div>",
            "<p",
            "a < b > c",
            "<!-- never closed",
            "<script>never closed",
            "<script>never closed\n",
            "<!-- never closed\n",
            "<b>x<textarea> never closed  \n",
            "<b>\n<div></b>\n</div>",
            "<a href=\"x>y</a>",
            "<<<>>>",
            "<é><日本>",
            "   \n\n  ",
            "",
        ] {
            let once = format(input);
            assert_eq!(format(&once), once, "{input:?}");
        }
        assert!(format(&"<div>".repeat(5000)).len() < 5000 * 200);
    }

    const PAGE: &str = "<html><head><title>Skip</title><style>p{}</style></head><body>\n<h1>Title &amp; more</h1>\n<p>Some <em> soft </em><strong>bold</strong> text with a\n<a href=\"https://example.com/?a=1&amp;b=2\">link</a>.</p><script>evil()</script><!-- no -->\n<ul><li>one</li><li>two<ol><li>deep</li></ol></li></ul>\n<table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td></td></tr></table><pre>x  y\n z</pre></body></html>";

    #[test]
    fn plain_text_keeps_readable_content() {
        assert_eq!(
            to_plain_text(PAGE),
            "Title & more\n\nSome soft bold text with a link.\n\n- one\n- two\n  1. deep\n\nA\tB\n1\t\n\nx  y\n z\n"
        );
    }

    #[test]
    fn markdown_keeps_structure() {
        assert_eq!(
            to_markdown(PAGE),
            "# Title & more\n\nSome *soft* **bold** text with a [link](https://example.com/?a=1&b=2).\n\n- one\n- two\n  1. deep\n\n| A | B |\n| --- | --- |\n| 1 | |\n\n```\nx  y\n z\n```\n"
        );
        assert_eq!(to_markdown("<blockquote><p>q</p></blockquote>"), "> q\n");
        assert_eq!(to_markdown("<b></b><h2></h2>ok"), "ok\n");
    }

    #[test]
    fn heading_index_has_levels_offsets_and_titles() {
        let src = "<h1>One &amp; <em>two</em></h1>\n<!-- <h2>no</h2> --><script>'<h3>'</script><H6 id=x>\n Six\n</H6><h2>open<h3>next</h3><hr>";
        let index = HeadingIndex::new(src);
        let rows: Vec<_> = index
            .headings
            .iter()
            .map(|h| (h.level, h.title.as_str()))
            .collect();
        assert_eq!(
            rows,
            [(1, "One & two"), (6, "Six"), (2, "open"), (3, "next")]
        );
        for heading in &index.headings {
            assert!(src[heading.byte..].to_ascii_lowercase().starts_with("<h"));
        }
        assert!(!index.truncated);

        let many = HeadingIndex::new(&"<h2>x</h2>".repeat(HEADING_BUDGET + 1));
        assert_eq!(many.headings.len(), HEADING_BUDGET);
        assert!(many.truncated);
    }

    #[test]
    fn references_decode_by_name_and_number() {
        assert_eq!(
            decode_lossy("&amp;&lt;&nbsp;&#65;&#x42;&lbrace;&nope;&amp x & y"),
            "&<\u{a0}AB{&nope;&amp x & y"
        );
    }
}
