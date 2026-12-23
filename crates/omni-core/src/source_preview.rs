//! Bounded source indexes for linked views. All offsets are UTF-8 bytes.
use pulldown_cmark::{Event, Options, Parser, Tag};
use std::collections::HashSet;

#[derive(Default, Debug)]
pub struct MarkdownIndex {
    pub headings: Vec<Heading>,
    pub tasks: Vec<(usize, bool, String)>,
    pub images: usize,
    pub links: usize,
    pub front_matter: Vec<String>,
    pub words: usize,
    pub truncated: bool,
}

#[derive(Debug)]
pub struct Heading {
    pub byte: usize,
    pub block: usize,
    pub level: u8,
    pub title: String,
}

fn short(s: &str) -> String {
    let mut result = s.chars().take(120).collect::<String>();
    if result.len() < s.len() {
        result.push('…');
    }
    result
}

impl MarkdownIndex {
    pub fn new(text: &str) -> Self {
        let mut index = Self {
            words: text.split_whitespace().count(),
            ..Self::default()
        };
        let (front_end, properties) = crate::markdown::scan_front_matter(text);
        index.front_matter = properties.into_iter().map(|k| short(&k)).collect();
        let body = &text[front_end..];
        let mut block = 0;
        let mut depth = 0usize;
        let mut item_task_seen: Vec<bool> = Vec::new();
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        for (event, span) in Parser::new_ext(body, options).into_offset_iter() {
            let abs_start = front_end + span.start;
            let abs_end = front_end + span.end;
            match event {
                Event::Start(tag) => {
                    if matches!(tag, Tag::Item) {
                        item_task_seen.push(false);
                    }
                    if depth == 0
                        && matches!(
                            tag,
                            Tag::Heading { .. }
                                | Tag::Paragraph
                                | Tag::List(_)
                                | Tag::BlockQuote(_)
                                | Tag::CodeBlock(_)
                                | Tag::Table(_)
                        )
                    {
                        if let Tag::Heading { level, .. } = tag {
                            let line = text[abs_start..abs_end].lines().next().unwrap_or_default();
                            index.headings.push(Heading {
                                byte: abs_start,
                                block,
                                level: level as u8,
                                title: short(line.trim().trim_matches('#').trim()),
                            });
                        }
                        block += 1;
                    }
                    match tag {
                        Tag::Image { .. } => index.images += 1,
                        Tag::Link { .. } => index.links += 1,
                        _ => {}
                    }
                    depth += 1;
                }
                Event::Rule if depth == 0 => {
                    block += 1;
                }
                Event::End(tag_end) => {
                    if matches!(tag_end, pulldown_cmark::TagEnd::Item) {
                        item_task_seen.pop();
                    }
                    depth = depth.saturating_sub(1);
                }
                Event::TaskListMarker(done) => {
                    if item_task_seen.last() == Some(&false) {
                        *item_task_seen.last_mut().unwrap() = true;
                        let title = text[abs_end..].lines().next().unwrap_or_default().trim();
                        if let Some(start) = text[abs_start..abs_end].find('[') {
                            index.tasks.push((abs_start + start, done, short(title)));
                        }
                    }
                }
                _ => {}
            }
            if block >= crate::markdown::BLOCK_BUDGET || index.tasks.len() >= 500 {
                index.truncated = true;
                break;
            }
        }
        index
    }

    pub fn current(&self, cursor: usize) -> Option<&Heading> {
        self.headings
            .partition_point(|h| h.byte <= cursor)
            .checked_sub(1)
            .map(|i| &self.headings[i])
    }
}

/// Change only the checkbox byte. The caller also checks the source revision.
pub fn toggle_task(text: &str, byte: usize) -> Option<String> {
    let next = match text.get(byte..byte.checked_add(3)?)? {
        "[ ]" => "x",
        "[x]" | "[X]" => " ",
        _ => return None,
    };
    let mut result = text.to_owned();
    result.replace_range(byte + 1..byte + 2, next);
    Some(result)
}

/// Flattened preorder rows preserve duplicate keys, source order, and exact
/// number spelling. Parent links avoid cloning long keys into every pointer.
#[derive(Default, Debug)]
pub struct JsonIndex {
    pub rows: Vec<JsonRow>,
    pub duplicates: usize,
    pub truncated: bool,
}

#[derive(Debug)]
pub struct JsonRow {
    pub key: String,
    pub parent: Option<usize>,
    pub start: usize,
    pub end: usize,
    pub depth: usize,
    pub kind: &'static str,
    pub label: String,
    pub value: String,
}

pub struct RecordGrid {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<usize>>>,
}

impl JsonIndex {
    pub fn is_records(&self) -> bool {
        self.duplicates == 0
            && self.rows.len() > 1
            && self.rows[0].kind == "array"
            && self
                .rows
                .iter()
                .filter(|r| r.depth == 1)
                .all(|r| r.kind == "object")
    }

    /// Cells retain the index of the actual source value, even when a later
    /// record changes column order or omits a field.
    pub fn records(&self) -> RecordGrid {
        let mut grid = RecordGrid {
            columns: Vec::new(),
            rows: Vec::new(),
        };
        if !self.is_records() {
            return grid;
        }
        let mut keys = Vec::new();
        for (i, r) in self.rows.iter().enumerate() {
            if r.depth == 1 {
                if grid.rows.len() == 100 {
                    break;
                }
                grid.rows.push(vec![None; 20]);
            } else if r.depth == 2 {
                let column = keys
                    .iter()
                    .position(|k| *k == r.key.as_str())
                    .unwrap_or(keys.len());
                if column >= 20 {
                    continue;
                }
                if column == keys.len() {
                    keys.push(r.key.as_str());
                    grid.columns.push(short(&r.key));
                }
                grid.rows.last_mut().unwrap()[column] = Some(i);
            }
        }
        for row in &mut grid.rows {
            row.truncate(keys.len());
        }
        grid
    }

    pub fn new(text: &str) -> Result<Self, String> {
        // Validate the entire document, including the undisplayed tail.
        serde_json::from_str::<serde::de::IgnoredAny>(text).map_err(|e| e.to_string())?;
        let mut index = Self::default();
        let mut pos = 0;
        index.visit(text, &mut pos, None, String::new(), 0);
        Ok(index)
    }

    fn visit(
        &mut self,
        text: &str,
        pos: &mut usize,
        parent: Option<usize>,
        key: String,
        depth: usize,
    ) {
        if self.rows.len() >= crate::json::MAX_TREE_NODES || depth >= 128 {
            self.truncated = true;
            return;
        }
        skip_space(text, pos);
        let start = *pos;
        let token = text.as_bytes()[start];
        let kind = match token {
            b'[' => "array",
            b'{' => "object",
            b'"' => "string",
            b'n' => "null",
            b't' | b'f' => "boolean",
            _ => "number",
        };
        let i = self.rows.len();
        self.rows.push(JsonRow {
            key,
            parent,
            start,
            end: start,
            depth,
            kind,
            label: String::new(),
            value: String::new(),
        });
        let value =
            if matches!(token, b'[' | b'{') {
                *pos += 1;
                let mut count = 0;
                let mut keys = HashSet::new();
                loop {
                    skip_space(text, pos);
                    match text.as_bytes()[*pos] {
                        b']' | b'}' => {
                            *pos += 1;
                            break;
                        }
                        b',' => {
                            *pos += 1;
                            skip_space(text, pos);
                        }
                        _ => {}
                    }
                    let child = if token == b'{' {
                        let from = *pos;
                        skip_string(text, pos);
                        let key = serde_json::from_str::<String>(&text[from..*pos])
                            .unwrap_or_else(|_| text[from..*pos].to_owned());
                        if !keys.insert(key.clone()) {
                            self.duplicates += 1;
                        }
                        skip_space(text, pos);
                        *pos += 1; // colon
                        key
                    } else {
                        count.to_string()
                    };
                    self.visit(text, pos, Some(i), child, depth + 1);
                    if self.truncated {
                        break;
                    }
                    count += 1;
                }
                if self.truncated {
                    format!("{kind} …")
                } else {
                    format!("{kind} ({count})")
                }
            } else {
                if token == b'"' {
                    skip_string(text, pos);
                } else {
                    while text.as_bytes().get(*pos).is_some_and(|c| {
                        !matches!(c, b',' | b'}' | b']') && !c.is_ascii_whitespace()
                    }) {
                        *pos += 1;
                    }
                }
                short(&text[start..*pos])
            };
        let row = &mut self.rows[i];
        row.end = *pos;
        row.value = value.clone();
        row.label = if parent.is_none() {
            value
        } else {
            format!(
                "{}  {value}",
                short(&row.key.escape_debug().take(120).collect::<String>())
            )
        };
    }

    pub fn visible_rows(&self, collapsed: &HashSet<usize>) -> Vec<usize> {
        let mut hidden_below = None;
        let mut visible = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            if hidden_below.is_some_and(|level| row.depth > level) {
                continue;
            }
            visible.push(i);
            hidden_below = collapsed.contains(&i).then_some(row.depth);
        }
        visible
    }

    pub fn selected(&self, cursor: usize) -> usize {
        let mut i = self
            .rows
            .partition_point(|r| r.start <= cursor)
            .saturating_sub(1);
        while let Some(parent) = self.rows[i].parent {
            if cursor < self.rows[i].end {
                break;
            }
            i = parent;
        }
        i
    }

    pub fn pointer(&self, mut i: usize) -> String {
        let mut path = Vec::new();
        while let Some(parent) = self.rows[i].parent {
            path.push(self.rows[i].key.replace('~', "~0").replace('/', "~1"));
            i = parent;
        }
        path.reverse();
        if path.is_empty() {
            String::new()
        } else {
            format!("/{}", path.join("/"))
        }
    }
}

// Called on validated JSON only.
fn skip_space(text: &str, pos: &mut usize) {
    while text
        .as_bytes()
        .get(*pos)
        .is_some_and(u8::is_ascii_whitespace)
    {
        *pos += 1;
    }
}
fn skip_string(text: &str, pos: &mut usize) {
    *pos += 1;
    while let Some(&c) = text.as_bytes().get(*pos) {
        *pos += 1;
        match c {
            b'\\' => *pos += 1,
            b'"' => break,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_indexes_only_real_headings_and_tasks() {
        let text = "---\ntitle: Hi\n---\n# One\n\n```\n# Ignored\n```\n- [ ] Café\n\nTwo\n===\n![alt](x.png) [link](https://example.com)";
        let index = MarkdownIndex::new(text);
        assert_eq!(index.front_matter, ["title"]);
        assert_eq!(index.headings.len(), 2);
        assert_eq!(index.current(text.len()).unwrap().title, "Two");
        assert_eq!((index.images, index.links), (1, 1));
        let edited = toggle_task(text, index.tasks[0].0).unwrap();
        assert_eq!(edited, text.replace("[ ]", "[x]"));
        assert_eq!(toggle_task(&edited, index.tasks[0].0).unwrap(), text);
        assert!(toggle_task("short", 8).is_none());
    }

    #[test]
    fn pointers_follow_source_tokens_even_with_duplicate_keys_and_escapes() {
        let text = r#" {"a/b~": [1e+99, "a\"b"], "a\/b~": 1234567890123456789012345 } "#;
        let index = JsonIndex::new(text).unwrap();
        assert_eq!(index.duplicates, 1);
        assert_eq!(index.visible_rows(&HashSet::from([1])), [0, 1, 4]);
        assert_eq!(
            index.pointer(index.selected(text.find("99").unwrap())),
            "/a~1b~0/0"
        );
        assert!(index.rows[4].label.ends_with("1234567890123456789012345"));
        assert_eq!(index.selected(text.find(']').unwrap()), 1);
        assert_eq!(index.selected(text.len()), 0);
    }

    #[test]
    fn records_reorder_and_distinguish_missing_from_null() {
        let index = JsonIndex::new(r#"[{"x":null,"y":2},{"y":3}]"#).unwrap();
        let grid = index.records();
        assert_eq!(grid.columns, ["x", "y"]);
        assert_eq!(grid.rows, [vec![Some(2), Some(3)], vec![None, Some(5)]]);
        assert_eq!(index.rows[2].value, "null");
        assert!(!JsonIndex::new(r#"[{"x":1,"x":2}]"#).unwrap().is_records());
    }

    #[test]
    fn tree_budget_does_not_hide_tail_errors_or_deep_input() {
        let mut text = format!("[{}0]", "true,".repeat(crate::json::MAX_TREE_NODES));
        let index = JsonIndex::new(&text).unwrap();
        assert!(index.truncated);
        assert_eq!(index.rows.len(), crate::json::MAX_TREE_NODES);
        text.push('!');
        assert!(JsonIndex::new(&text).is_err());
        let deep = format!("{}0{}", "[".repeat(256), "]".repeat(256));
        assert!(JsonIndex::new(&deep).unwrap().truncated);
    }
}
