//! Hardened DocLang 0.11 XML parser (`roxmltree`, DTD/entity expansion forbidden by construction).

use crate::archive::normalize_archive_path;
use crate::limits::Limits;
use crate::otsl::{CellKind, OtslToken, TableGrid, build_grid};
use roxmltree::{Document, Node};

/// Parsed DocLang document AST.
#[derive(Clone, Debug)]
pub struct DocLangDoc {
    pub version: Option<String>,
    pub title: Option<String>,
    pub blocks: Vec<Block>,
}

/// Normalized bounding box on DocLang's coordinate grid (default 512×512).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BBox {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

/// Top-level document block in reading order.
#[derive(Clone, Debug)]
pub enum Block {
    Heading {
        level: u8,
        content: Vec<Inline>,
        bbox: Option<BBox>,
    },
    Paragraph {
        content: Vec<Inline>,
    },
    List {
        ordered: bool,
        items: Vec<ListItem>,
    },
    Table {
        caption: Vec<Inline>,
        grid: TableGrid,
    },
    Formula {
        latex: String,
        caption: Vec<Inline>,
    },
    Code {
        language: Option<String>,
        text: String,
        caption: Vec<Inline>,
    },
    Picture {
        label: Option<String>,
        src: Option<String>,
        bbox: Option<BBox>,
        caption: Vec<Inline>,
        description: Option<String>,
        tabular: Option<TableGrid>,
    },
    Footnote {
        content: Vec<Inline>,
    },
    PageHeader {
        content: Vec<Inline>,
    },
    PageFooter {
        content: Vec<Inline>,
    },
    PageBreak,
}

/// One item in a `<list>`.
#[derive(Clone, Debug)]
pub struct ListItem {
    pub marker: Option<String>,
    pub content: Vec<Inline>,
    pub nested: Vec<Block>,
}

/// Inline content run inside text, headings, table cells, captions, or list items.
#[derive(Clone, Debug)]
pub enum Inline {
    Text(String),
    Bold(Vec<Inline>),
    Italic(Vec<Inline>),
    Underline(Vec<Inline>),
    Strikethrough(Vec<Inline>),
    Superscript(Vec<Inline>),
    Subscript(Vec<Inline>),
    Handwriting(Vec<Inline>),
    Rtl(Vec<Inline>),
    Code(String),
    Formula(String),
    Checkbox { selected: bool },
    LineBreak,
}

/// Why XML parsing failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XmlError {
    TooLarge,
    Malformed,
    NotDocLangRoot,
    TooDeep,
    TooManyElements,
}

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "DocLang XML exceeds byte limit"),
            Self::Malformed => write!(f, "DocLang XML is malformed"),
            Self::NotDocLangRoot => write!(f, "XML root element is not <doclang>"),
            Self::TooDeep => write!(f, "DocLang XML exceeds nesting depth limit"),
            Self::TooManyElements => write!(f, "DocLang XML exceeds element count limit"),
        }
    }
}

impl std::error::Error for XmlError {}

/// Parses DocLang XML string under `limits`.
pub fn parse_doclang(xml: &str, limits: &Limits) -> Result<DocLangDoc, XmlError> {
    if xml.len() > limits.max_xml_bytes {
        return Err(XmlError::TooLarge);
    }
    let opts = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: limits.max_xml_elements.try_into().unwrap_or(u32::MAX),
        ..roxmltree::ParsingOptions::default()
    };
    let doc = Document::parse_with_options(xml, opts).map_err(|_| XmlError::Malformed)?;
    let root = doc.root_element();
    if root.tag_name().name() != "doclang" {
        return Err(XmlError::NotDocLangRoot);
    }

    let mut ctx = ParseCtx { limits, elements: 0 };
    let version = root.attribute("version").map(str::to_owned);
    let mut blocks = Vec::new();
    let mut title: Option<String> = None;

    for child in root.children() {
        if child.is_element() {
            if child.tag_name().name() == "head" {
                continue;
            }
            ctx.parse_block(child, 1, &mut blocks)?;
        }
    }

    // Derive document title from the first heading if present.
    for b in &blocks {
        if let Block::Heading { content, .. } = b {
            let plain = inlines_to_plain(content);
            let trimmed = plain.trim();
            if !trimmed.is_empty() {
                title = Some(trimmed.chars().take(200).collect());
                break;
            }
        }
    }

    Ok(DocLangDoc { version, title, blocks })
}

struct ParseCtx<'a> {
    limits: &'a Limits,
    elements: usize,
}

impl ParseCtx<'_> {
    fn enter(&mut self, depth: usize) -> Result<(), XmlError> {
        if depth > self.limits.max_xml_depth {
            return Err(XmlError::TooDeep);
        }
        self.elements += 1;
        if self.elements > self.limits.max_xml_elements {
            return Err(XmlError::TooManyElements);
        }
        Ok(())
    }

    fn parse_block(&mut self, node: Node<'_, '_>, depth: usize, out: &mut Vec<Block>) -> Result<(), XmlError> {
        self.enter(depth)?;
        match node.tag_name().name() {
            "heading" | "field_heading" => {
                let level = node.attribute("level").and_then(|s| s.parse::<u8>().ok()).unwrap_or(1).clamp(1, 6);
                let bbox = extract_bbox(node);
                let content = self.collect_inlines(node, depth + 1)?;
                if !inlines_empty(&content) {
                    out.push(Block::Heading { level, content, bbox });
                }
            }
            "text" | "key" | "value" => {
                let content = self.collect_inlines(node, depth + 1)?;
                if !inlines_empty(&content) {
                    out.push(Block::Paragraph { content });
                }
            }
            "page_header" => {
                let content = self.collect_inlines(node, depth + 1)?;
                if !inlines_empty(&content) {
                    out.push(Block::PageHeader { content });
                }
            }
            "page_footer" => {
                let content = self.collect_inlines(node, depth + 1)?;
                if !inlines_empty(&content) {
                    out.push(Block::PageFooter { content });
                }
            }
            "footnote" => {
                let content = self.collect_inlines(node, depth + 1)?;
                if !inlines_empty(&content) {
                    out.push(Block::Footnote { content });
                }
            }
            "formula" => {
                let caption = self.collect_captions(node, depth + 1)?;
                let latex = collect_body_text(node);
                if !latex.trim().is_empty() {
                    out.push(Block::Formula { latex, caption });
                }
            }
            "code" => {
                let caption = self.collect_captions(node, depth + 1)?;
                let language = find_child_attr(node, "label", "value");
                let text = collect_body_text(node);
                if !text.trim().is_empty() {
                    out.push(Block::Code { language, text, caption });
                }
            }
            "list" => {
                let ordered = node.attribute("class") == Some("ordered");
                let items = self.parse_list_items(node, depth + 1)?;
                if !items.is_empty() {
                    out.push(Block::List { ordered, items });
                }
            }
            "table" | "index" => {
                let caption = self.collect_captions(node, depth + 1)?;
                let grid = self.parse_table_node(node, depth + 1)?;
                if grid.rows > 0 && grid.cols > 0 {
                    out.push(Block::Table { caption, grid });
                }
            }
            "picture" | "frame" => {
                let label = find_child_attr(node, "label", "value");
                let src = find_child_attr(node, "src", "uri").and_then(|u| normalize_archive_path(&u).ok());
                let bbox = extract_bbox(node);
                let caption = self.collect_captions(node, depth + 1)?;
                let description = node
                    .children()
                    .find(|c| c.is_element() && c.tag_name().name() == "description")
                    .map(collect_raw_text)
                    .filter(|s| !s.trim().is_empty());
                let tabular = node
                    .children()
                    .find(|c| c.is_element() && c.tag_name().name() == "tabular")
                    .map(|t| self.parse_table_node(t, depth + 1))
                    .transpose()?
                    .filter(|g| g.rows > 0 && g.cols > 0);
                out.push(Block::Picture {
                    label,
                    src,
                    bbox,
                    caption,
                    description,
                    tabular,
                });
            }
            "page_break" => {
                out.push(Block::PageBreak);
            }
            "group" | "field_region" | "field_item" => {
                for child in node.children() {
                    if child.is_element() && !is_head_element(child.tag_name().name()) {
                        self.parse_block(child, depth + 1, out)?;
                    }
                }
            }
            // Ignore unknown or non-visual metadata tags gracefully.
            _ => {}
        }
        Ok(())
    }

    fn collect_captions(&mut self, node: Node<'_, '_>, depth: usize) -> Result<Vec<Inline>, XmlError> {
        let mut all = Vec::new();
        for child in node.children() {
            if child.is_element() && child.tag_name().name() == "caption" {
                let mut part = self.collect_inlines(child, depth + 1)?;
                if !all.is_empty() && !part.is_empty() {
                    all.push(Inline::Text(" ".to_owned()));
                }
                all.append(&mut part);
            }
        }
        Ok(all)
    }

    fn parse_list_items(&mut self, node: Node<'_, '_>, depth: usize) -> Result<Vec<ListItem>, XmlError> {
        let mut items: Vec<ListItem> = Vec::new();
        let mut current: Option<ListItem> = None;

        for child in node.children() {
            if child.is_element() {
                let tag = child.tag_name().name();
                if is_head_element(tag) {
                    continue;
                }
                if tag == "ldiv" {
                    self.enter(depth)?;
                    if let Some(prev) = current.take() {
                        items.push(prev);
                    }
                    let marker = child
                        .children()
                        .find(|c| c.is_element() && c.tag_name().name() == "marker")
                        .map(collect_body_text)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    current = Some(ListItem {
                        marker,
                        content: Vec::new(),
                        nested: Vec::new(),
                    });
                } else if let Some(ref mut item) = current {
                    match tag {
                        "list" | "table" | "picture" => {
                            self.parse_block(child, depth + 1, &mut item.nested)?;
                        }
                        "code" if is_block_code(child) => {
                            self.parse_block(child, depth + 1, &mut item.nested)?;
                        }
                        "text" => {
                            let mut inl = self.collect_inlines(child, depth + 1)?;
                            item.content.append(&mut inl);
                        }
                        _ => {
                            self.collect_inline_node(child, depth + 1, &mut item.content)?;
                        }
                    }
                }
            } else if child.is_text()
                && let Some(ref mut item) = current
                && let Some(t) = child.text()
            {
                push_text(&mut item.content, t);
            }
        }
        if let Some(last) = current {
            items.push(last);
        }
        Ok(items)
    }

    fn parse_table_node(&mut self, node: Node<'_, '_>, depth: usize) -> Result<TableGrid, XmlError> {
        let mut tokens: Vec<OtslToken> = Vec::new();
        let mut cur_cell: Option<(CellKind, Vec<Inline>)> = None;

        let flush_cell = |cur: &mut Option<(CellKind, Vec<Inline>)>, toks: &mut Vec<OtslToken>| {
            if let Some((kind, content)) = cur.take() {
                toks.push(OtslToken::Cell { kind, content });
            }
        };

        for child in node.children() {
            if child.is_element() {
                let tag = child.tag_name().name();
                if is_head_element(tag) {
                    continue;
                }
                match tag {
                    "ched" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        cur_cell = Some((CellKind::ColumnHeader, Vec::new()));
                    }
                    "rhed" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        cur_cell = Some((CellKind::RowHeader, Vec::new()));
                    }
                    "corn" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        cur_cell = Some((CellKind::CornerHeader, Vec::new()));
                    }
                    "srow" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        cur_cell = Some((CellKind::SectionRow, Vec::new()));
                    }
                    "fcel" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        cur_cell = Some((CellKind::Filled, Vec::new()));
                    }
                    "ecel" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        cur_cell = Some((CellKind::Empty, Vec::new()));
                    }
                    "lcel" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        tokens.push(OtslToken::MergeLeft);
                    }
                    "ucel" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        tokens.push(OtslToken::MergeUp);
                    }
                    "xcel" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        tokens.push(OtslToken::MergeBoth);
                    }
                    "nl" => {
                        self.enter(depth)?;
                        flush_cell(&mut cur_cell, &mut tokens);
                        tokens.push(OtslToken::NewLine);
                    }
                    "otsl" => {
                        // Compatibility with older DocTags/DocLang examples wrapping tokens in <otsl>.
                        self.enter(depth)?;
                        return self.parse_table_node(child, depth + 1);
                    }
                    _ => {
                        if let Some((_, ref mut content)) = cur_cell {
                            self.collect_inline_node(child, depth + 1, content)?;
                        }
                    }
                }
            } else if child.is_text()
                && let Some((_, ref mut content)) = cur_cell
                && let Some(t) = child.text()
            {
                push_text(content, t);
            }
        }
        flush_cell(&mut cur_cell, &mut tokens);
        Ok(build_grid(&tokens, self.limits))
    }

    fn collect_inlines(&mut self, node: Node<'_, '_>, depth: usize) -> Result<Vec<Inline>, XmlError> {
        let mut out = Vec::new();
        for child in node.children() {
            if child.is_text() {
                if let Some(t) = child.text() {
                    push_text(&mut out, t);
                }
            } else if child.is_element() {
                let tag = child.tag_name().name();
                if is_head_element(tag) {
                    continue;
                }
                self.collect_inline_node(child, depth, &mut out)?;
            }
        }
        Ok(out)
    }

    fn collect_inline_node(&mut self, node: Node<'_, '_>, depth: usize, out: &mut Vec<Inline>) -> Result<(), XmlError> {
        self.enter(depth)?;
        match node.tag_name().name() {
            "content" => {
                if let Some(t) = node.text() {
                    push_text(out, t);
                }
            }
            "bold" => out.push(Inline::Bold(self.collect_inlines(node, depth + 1)?)),
            "italic" => out.push(Inline::Italic(self.collect_inlines(node, depth + 1)?)),
            "underline" => out.push(Inline::Underline(self.collect_inlines(node, depth + 1)?)),
            "strikethrough" => out.push(Inline::Strikethrough(self.collect_inlines(node, depth + 1)?)),
            "superscript" => out.push(Inline::Superscript(self.collect_inlines(node, depth + 1)?)),
            "subscript" => out.push(Inline::Subscript(self.collect_inlines(node, depth + 1)?)),
            "handwriting" => out.push(Inline::Handwriting(self.collect_inlines(node, depth + 1)?)),
            "rtl" => out.push(Inline::Rtl(self.collect_inlines(node, depth + 1)?)),
            "code" => {
                let s = collect_body_text(node);
                if !s.is_empty() {
                    out.push(Inline::Code(s));
                }
            }
            "formula" => {
                let s = collect_body_text(node);
                if !s.trim().is_empty() {
                    out.push(Inline::Formula(s));
                }
            }
            "checkbox" => {
                let selected = node.attribute("class") == Some("selected");
                out.push(Inline::Checkbox { selected });
            }
            "br" => out.push(Inline::LineBreak),
            tag if is_head_element(tag) => {}
            _ => {
                // Flatten unknown inline wrappers safely to preserve readable text.
                let mut inner = self.collect_inlines(node, depth + 1)?;
                out.append(&mut inner);
            }
        }
        Ok(())
    }
}

fn is_head_element(tag: &str) -> bool {
    matches!(
        tag,
        "label" | "thread" | "xref" | "href" | "layer" | "location" | "caption" | "description" | "summary" | "custom"
    )
}

fn is_block_code(node: Node<'_, '_>) -> bool {
    if node.attribute("class") == Some("inline") {
        return false;
    }
    node.children()
        .any(|c| c.is_element() && matches!(c.tag_name().name(), "content" | "label" | "caption"))
        || collect_body_text(node).contains('\n')
}

fn find_child_attr(node: Node<'_, '_>, child_name: &str, attr: &str) -> Option<String> {
    node.children()
        .find(|c| c.is_element() && c.tag_name().name() == child_name)
        .and_then(|c| c.attribute(attr))
        .map(str::to_owned)
}

fn extract_bbox(node: Node<'_, '_>) -> Option<BBox> {
    let mut vals = [0u32; 4];
    let mut count = 0;
    for child in node.children() {
        if child.is_element()
            && child.tag_name().name() == "location"
            && let Some(v) = child.attribute("value").and_then(|s| s.parse::<u32>().ok())
            && count < 4
        {
            vals[count] = v;
            count += 1;
        }
    }
    (count == 4).then_some(BBox {
        x0: vals[0],
        y0: vals[1],
        x1: vals[2],
        y1: vals[3],
    })
}

fn collect_body_text(node: Node<'_, '_>) -> String {
    let mut s = String::new();
    for child in node.children() {
        if child.is_text() {
            if let Some(t) = child.text() {
                s.push_str(t);
            }
        } else if child.is_element() && !is_head_element(child.tag_name().name()) {
            s.push_str(&collect_raw_text(child));
        }
    }
    s
}

fn collect_raw_text(node: Node<'_, '_>) -> String {
    let mut s = String::new();
    for desc in node.descendants() {
        if desc.is_text()
            && let Some(t) = desc.text()
        {
            s.push_str(t);
        }
    }
    s
}

fn push_text(out: &mut Vec<Inline>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Inline::Text(prev)) = out.last_mut() {
        prev.push_str(text);
    } else {
        out.push(Inline::Text(text.to_owned()));
    }
}

pub fn inlines_empty(inlines: &[Inline]) -> bool {
    inlines.iter().all(|i| match i {
        Inline::Text(s) => s.trim().is_empty(),
        Inline::Bold(v)
        | Inline::Italic(v)
        | Inline::Underline(v)
        | Inline::Strikethrough(v)
        | Inline::Superscript(v)
        | Inline::Subscript(v)
        | Inline::Handwriting(v)
        | Inline::Rtl(v) => inlines_empty(v),
        Inline::Code(s) | Inline::Formula(s) => s.trim().is_empty(),
        Inline::Checkbox { .. } | Inline::LineBreak => false,
    })
}

pub fn inlines_to_plain(inlines: &[Inline]) -> String {
    let mut s = String::new();
    for i in inlines {
        match i {
            Inline::Text(t) | Inline::Code(t) | Inline::Formula(t) => s.push_str(t),
            Inline::Bold(v)
            | Inline::Italic(v)
            | Inline::Underline(v)
            | Inline::Strikethrough(v)
            | Inline::Superscript(v)
            | Inline::Subscript(v)
            | Inline::Handwriting(v)
            | Inline::Rtl(v) => s.push_str(&inlines_to_plain(v)),
            Inline::Checkbox { selected } => s.push_str(if *selected { "[x] " } else { "[ ] " }),
            Inline::LineBreak => s.push('\n'),
        }
    }
    s
}
