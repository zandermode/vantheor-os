//! Minimal HTML subset, single-column layout and link hit testing.
//!
//! This is the rendering half of VANTHEOR's browser window: it turns a small
//! HTML document into positioned text runs the compositor can draw without
//! measuring anything again, plus one rectangle per link and per image.
//!
//! Scope, stated as the boundary rather than the ambition: headings, paragraphs,
//! list items, hard breaks, dividers, `<pre>` listings, equal-column tables,
//! inline links, inline emphasis (`<b>`/`<strong>`, `<i>`/`<em>`, `<code>`
//! carried as per-character bits so the compositor can style them), the five XML
//! entities, numeric character references and block-level `<img>` references
//! resolved against the assets the caller supplies.
//!
//! A minimal CSS subset is read from the `style` attribute of block tags, from
//! one in-document `<style>` element and from `<link rel="stylesheet">` targets
//! the caller supplies as assets: `color:#rrggbb`,
//! `text-align:left|center|right`, `margin:Npx`, `padding:Npx` and, on `<hr>`,
//! `height:Npx` for the rule thickness. Selectors are element names (`h1`,
//! `h2`, `p`, `li`, `pre`, `tr`, `td`, `th`, `hr`) and `*`; the rest of CSS is
//! refused rather than approximated: no classes, ids, descendant or attribute
//! selectors, no cascade order beyond source order, no inheritance beyond the
//! block a declaration sits on, no shorthand families, no percentages, units
//! other than `px`, named colours, borders, backgrounds, fonts or floats.
//!
//! `<script>` elements are skipped rather than executed: the body never reaches
//! the layout, so a page with a script stays readable but no DOM or event model
//! exists. Tables get equal-width columns (`MAX_TABLE_COLUMNS`), no spans and no
//! borders; cells beyond the limit join the last column. A `<style>` or `<link>`
//! applies to the elements after it in the source, because the parser is single
//! pass, and a link is only resolved against assets the caller provides.
//!
//! There is no incremental layout, and images are never fetched: a `src` the
//! caller does not provide is skipped. Decoding lives in [`image`], also
//! allocation-free.
//!
//! Forms are one block-level element: `<input name="q" action="about:search">`
//! becomes [`Block::Input`], laid out as a fixed-height field rectangle. The
//! document stores only the field name and its submit target; the characters
//! the user types live in the caller's state, so the parser never has to be
//! re-run while a field is edited.
//!
//! Everything is fixed capacity and allocation-free so the kernel can own a
//! document and a layout as plain statics.

#![no_std]

pub mod image;
pub mod script;

#[cfg(test)]
extern crate std;

/// Largest number of block nodes one document can hold.
pub const MAX_NODES: usize = 64;
/// Shared text buffer: every node's characters live here.
pub const MAX_TEXT: usize = 2048;
/// Longest link target table, including the terminating NULs.
pub const MAX_HREFS: usize = 512;
/// Largest number of distinct links one document can hold.
pub const MAX_LINKS: usize = 24;
/// Largest number of positioned runs one layout can hold.
pub const MAX_RUNS: usize = 320;
/// Largest number of images one layout can position.
pub const MAX_IMAGES: usize = 4;
/// Largest number of horizontal rules one layout can position.
pub const MAX_RULES: usize = 8;
/// Largest number of input fields one layout can position.
pub const MAX_INPUTS: usize = 4;
/// Height of one laid-out input field, in pixels.
pub const INPUT_HEIGHT: i32 = 22;
/// Widest input field: the column width, capped so a short form does not span
/// a very wide page.
pub const INPUT_MAX_WIDTH: i32 = 260;
/// Thickest `<hr>` the subset draws, in pixels.
pub const MAX_RULE_THICKNESS: i32 = 12;
/// Largest margin or padding one declaration can ask for, in pixels.
pub const MAX_SPACING: u8 = 24;
/// Largest colour palette one document can hold; `0` in a style byte is default.
pub const MAX_COLORS: usize = 8;
/// Largest number of `<style>` rules one document can hold.
pub const MAX_SHEETS: usize = 8;
/// Columns a `<table>` row can show; extra cells stay in the last column.
pub const MAX_TABLE_COLUMNS: usize = 4;
/// Longest selector a `<style>` rule can name.
const SELECTOR_MAX: usize = 8;

/// One addressable asset the caller can resolve an `<img src>` against.
///
/// The parser only reads the encoded header to learn the intrinsic size; the
/// pixels stay with the caller, so a `Document` remains small enough for the
/// kernel's 16 KiB stack.
#[derive(Clone, Copy)]
pub struct Asset {
    /// Value compared against the `src` attribute.
    pub source: &'static str,
    /// Encoded bytes, understood by [`image::dimensions`] and [`image::decode`].
    pub data: &'static [u8],
}

/// Advance of one ASCII character at scale 1, matching the framebuffer font.
pub const ASCII_ADVANCE: i32 = 6;
/// Advance of one CJK character at scale 2, matching the framebuffer font.
pub const CJK_ADVANCE: i32 = 15;
/// Glyph height at scale 1, matching the framebuffer font.
pub const GLYPH_HEIGHT: i32 = 7;
/// Link identifier stored in a run that carries no link.
pub const NO_LINK: u8 = u8::MAX;

/// Inline emphasis bits carried per character and per run.
pub const EMPHASIS_BOLD: u8 = 1;
pub const EMPHASIS_ITALIC: u8 = 2;
pub const EMPHASIS_CODE: u8 = 4;
/// Mask of the emphasis bits inside a per-character style byte.
pub const EMPHASIS_MASK: u8 = EMPHASIS_BOLD | EMPHASIS_ITALIC | EMPHASIS_CODE;
/// Shift that moves a palette slot into the colour bits of a style byte.
pub const COLOR_SHIFT: u8 = 3;

/// Block kinds the parser recognises.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Block {
    Heading1,
    Heading2,
    Paragraph,
    Item,
    Divider,
    Image,
    /// A form text field; `action` and the node text carry its target and name.
    Input,
    /// `<pre>`: whitespace and newlines survive exactly as written.
    Preformatted,
    /// One `<tr>`; its cells are separated by `\t` inside the node text.
    TableRow,
}

/// One block node and the byte range of its characters in [`Document::text`].
///
/// `width` and `height` are the intrinsic bitmap size for [`Block::Image`], the
/// rule thickness for [`Block::Divider`] and zero for text blocks; `image` is
/// the index into the caller's asset list. `align`, `margin`, `padding` and
/// `color` come from the block's `style` attribute: alignment is `0` left,
/// `1` centre and `2` right, and `color` is a palette slot or `0` for default.
/// `action` is the submit target of an [`Block::Input`] plus one, or `0` when
/// the field names none and the caller should use the page address.
#[derive(Clone, Copy)]
pub struct Node {
    pub block: Block,
    pub start: u16,
    pub end: u16,
    pub width: u16,
    pub height: u16,
    pub image: u8,
    pub align: u8,
    pub margin: u8,
    pub padding: u8,
    pub color: u8,
    pub action: u8,
}

/// Declarations read from one `style` attribute, already resolved.
///
/// A declaration the subset refuses leaves its field at the default, so a
/// malformed attribute degrades to unstyled text instead of a parse failure.
#[derive(Clone, Copy, Default)]
pub struct Declaration {
    pub color: u8,
    pub align: u8,
    pub margin: u8,
    pub padding: u8,
    pub thickness: u16,
}

/// One link target, referenced by the index stored in a [`Link`] mark.
#[derive(Clone, Copy)]
pub struct Link {
    pub start: u16,
    pub end: u16,
}

/// One selector from a `<style>` element and the declarations it carries.
///
/// Only element names (`h1`, `p`, `pre`, `tr`, `td`, `th`, `li`, `hr`) and the
/// universal selector `*` are understood; a rule with any other selector is
/// skipped, so a stylesheet written for a real browser degrades to unstyled
/// text instead of failing the page.
#[derive(Clone, Copy)]
struct SheetRule {
    name: [u8; SELECTOR_MAX],
    len: u8,
    decl: Declaration,
}

/// A parsed document: block nodes, text, per-character link marks and hrefs.
pub struct Document {
    nodes: [Node; MAX_NODES],
    count: usize,
    text: [u8; MAX_TEXT],
    text_len: usize,
    /// `0` for plain text, otherwise `link index + 1`.
    marks: [u8; MAX_TEXT],
    /// Inline emphasis bits for the same byte, see [`EMPHASIS_BOLD`] and friends.
    styles: [u8; MAX_TEXT],
    /// Bytes carrying each emphasis bit, for the boot self-check.
    emphasis: [u16; 3],
    /// Packed `0x00RRGGBB` colours referenced from the colour bits of `styles`.
    colors: [u32; MAX_COLORS],
    color_count: usize,
    hrefs: [u8; MAX_HREFS],
    href_len: usize,
    /// Submit targets of input fields, referenced from [`Node::action`].
    actions: [u8; MAX_HREFS],
    action_len: usize,
    action_count: usize,
    links: [Link; MAX_LINKS],
    link_count: usize,
    /// Rules read from the first `<style>` element of the document.
    sheets: [SheetRule; MAX_SHEETS],
    sheet_count: usize,
    title: [u8; 64],
    title_len: usize,
    truncated: bool,
}

impl Document {
    const EMPTY_NODE: Node = Node {
        block: Block::Paragraph,
        start: 0,
        end: 0,
        width: 0,
        height: 0,
        image: NO_LINK,
        align: 0,
        margin: 0,
        padding: 0,
        color: 0,
        action: 0,
    };
    const EMPTY_LINK: Link = Link { start: 0, end: 0 };

    pub const fn empty() -> Self {
        Document {
            nodes: [Self::EMPTY_NODE; MAX_NODES],
            count: 0,
            text: [0; MAX_TEXT],
            text_len: 0,
            marks: [0; MAX_TEXT],
            styles: [0; MAX_TEXT],
            emphasis: [0; 3],
            colors: [0; MAX_COLORS],
            color_count: 0,
            hrefs: [0; MAX_HREFS],
            href_len: 0,
            actions: [0; MAX_HREFS],
            action_len: 0,
            action_count: 0,
            links: [Self::EMPTY_LINK; MAX_LINKS],
            link_count: 0,
            sheets: [SheetRule {
                name: [0; SELECTOR_MAX],
                len: 0,
                decl: Declaration {
                    color: 0,
                    align: 0,
                    margin: 0,
                    padding: 0,
                    thickness: 0,
                },
            }; MAX_SHEETS],
            sheet_count: 0,
            title: [0; 64],
            title_len: 0,
            truncated: false,
        }
    }

    /// Parses the supported subset of `source`.
    ///
    /// Unknown tags are skipped with their attributes. A block is flushed when
    /// the next block starts, so unclosed tags still produce usable output.
    /// Image references are skipped because no assets were supplied.
    pub fn parse(source: &str) -> Self {
        Self::parse_with_images(source, &[])
    }

    /// Parses `source`, resolving `<img src>` against `assets`.
    ///
    /// An image whose `src` is missing from `assets`, or whose encoded header is
    /// malformed, is dropped instead of reserving blank space.
    pub fn parse_with_images(source: &str, assets: &[Asset]) -> Self {
        Self::parse_with_sources(source, assets, &[])
    }

    /// Parses `source` with bitmap assets and linked stylesheets.
    ///
    /// `<link rel="stylesheet" href="…">` is resolved against `sheets`, whose
    /// bytes are read as the same declaration subset an inline `<style>` uses.
    /// A link with no matching asset is ignored, because the subset never
    /// fetches anything.
    pub fn parse_with_sources(source: &str, assets: &[Asset], sheets: &[Asset]) -> Self {
        let mut document = Document::empty();
        let bytes = source.as_bytes();
        let mut index = 0usize;
        let mut open: Option<Block> = None;
        let mut link: u8 = 0;
        let mut pending_space = false;
        let mut title = false;
        // Palette slot of the block the parser is inside, inherited by its text
        // the way CSS colour inherits into a block's inline content.
        let mut block_color = 0u8;
        // `<pre>` is open: text keeps its whitespace and newlines verbatim.
        let mut preformatted = false;
        // A `<td>` or `<th>` cell is open, and the extra bits it puts on its
        // characters (bold for `<th>`, the cell colour from a stylesheet).
        let mut cell = false;
        let mut cell_style = 0u8;
        // Cells already opened in the current row, to merge overflow into the
        // last column instead of producing runs outside the table.
        let mut row_cells = 0u8;
        // Nesting depth per emphasis tag; unbalanced closes clamp at zero.
        let mut emphasis = [0u8; 3];
        while index < bytes.len() {
            if bytes[index] == b'<' {
                let Some(close) = find(bytes, index + 1, b'>') else {
                    let style = emphasis_style(&emphasis) | (block_color << COLOR_SHIFT) | cell_style;
                    if preformatted {
                        document.push_text_pre(&bytes[index..], link, style);
                    } else {
                        document.push_text(&bytes[index..], link, style, &mut pending_space);
                    }
                    break;
                };
                let body = &bytes[index + 1..close];
                if let Some(name) = tag_name(body) {
                    let closing = body.first() == Some(&b'/');
                    if let Some(slot) = emphasis_slot(name) {
                        if closing {
                            emphasis[slot] = emphasis[slot].saturating_sub(1);
                        } else {
                            emphasis[slot] = emphasis[slot].saturating_add(1);
                        }
                        index = close + 1;
                        continue;
                    }
                    if !closing {
                        if let Some(block) = block_kind(name) {
                            let declaration = document.declare_for(name, body);
                            block_color = declaration.color;
                            open = document.begin(block, open, declaration);
                            cell = false;
                            pending_space = false;
                            if block == Block::Preformatted {
                                preformatted = true;
                            }
                        } else {
                            match name {
                                b"hr" => {
                                    document.finish(open);
                                    let declaration = document.declare_for(b"hr", body);
                                    document.divider(declaration);
                                    open = None;
                                    block_color = 0;
                                    cell = false;
                                }
                                b"br" => document.push_break(open),
                                b"img" => {
                                    document.finish(open);
                                    open = None;
                                    cell = false;
                                    if let Some(src) = attribute(body, b"src") {
                                        document.push_image(src, assets);
                                    }
                                }
                                b"input" => {
                                    document.finish(open);
                                    open = None;
                                    cell = false;
                                    document.push_input(body);
                                }
                                b"a" => {
                                    if link == 0 {
                                        if let Some(href) = attribute(body, b"href") {
                                            link = document.add_link(href);
                                        }
                                    }
                                }
                                b"title" => {
                                    document.finish(open);
                                    open = None;
                                    title = true;
                                }
                                b"style" => {
                                    // The sheet is read in one pass and applies to
                                    // the blocks that follow it, the way a browser
                                    // applies a sheet discovered before the body.
                                    if let Some(at) = find_sub(bytes, close + 1, b"</style") {
                                        document.parse_sheet(&bytes[close + 1..at]);
                                        index = find(bytes, at, b'>').map(|end| end + 1).unwrap_or(bytes.len());
                                        continue;
                                    }
                                }
                                b"link" => {
                                    let stylesheet = attribute(body, b"rel")
                                        .map(|rel| rel.eq_ignore_ascii_case(b"stylesheet"))
                                        .unwrap_or(false);
                                    if stylesheet {
                                        if let Some(href) = attribute(body, b"href") {
                                            if let Some(asset) =
                                                sheets.iter().find(|asset| asset.source.as_bytes() == href)
                                            {
                                                document.parse_sheet(asset.data);
                                            }
                                        }
                                    }
                                }
                                b"script" => {
                                    // Scripts are not executed and their source is
                                    // never laid out; skipping the element keeps a
                                    // page readable instead of printing its code.
                                    if let Some(at) = find_sub(bytes, close + 1, b"</script") {
                                        index = find(bytes, at, b'>').map(|end| end + 1).unwrap_or(bytes.len());
                                        continue;
                                    }
                                }
                                b"tr" => {
                                    document.finish(open);
                                    open = document.begin(Block::TableRow, None, Declaration::default());
                                    block_color = 0;
                                    cell = false;
                                    row_cells = 0;
                                }
                                b"td" | b"th" => {
                                    if open != Some(Block::TableRow) {
                                        document.finish(open);
                                        open = document.begin(Block::TableRow, None, Declaration::default());
                                        row_cells = 0;
                                    }
                                    if row_cells > 0 {
                                        if row_cells < MAX_TABLE_COLUMNS as u8 {
                                            document.push_separator();
                                        } else {
                                            document.push_byte(b' ', link, 0);
                                        }
                                    }
                                    let declaration = document.declare_for(name, body);
                                    cell = true;
                                    cell_style = (declaration.color << COLOR_SHIFT)
                                        | if name == b"th" { EMPHASIS_BOLD } else { 0 };
                                    row_cells = row_cells.saturating_add(1);
                                }
                                _ => {}
                            }
                        }
                    } else {
                        match name {
                            b"h1" | b"h2" | b"p" | b"li" | b"pre" | b"tr" | b"table" => {
                                document.finish(open);
                                open = None;
                                block_color = 0;
                                cell = false;
                                if name == b"pre" {
                                    preformatted = false;
                                }
                            }
                            b"td" | b"th" => {
                                cell = false;
                                cell_style = 0;
                            }
                            b"a" => link = 0,
                            b"title" => title = false,
                            _ => {}
                        }
                    }
                }
                index = close + 1;
                continue;
            }
            let end = find(bytes, index, b'<').unwrap_or(bytes.len());
            let run = &bytes[index..end];
            if title {
                document.push_title(run);
            } else {
                // Text outside any block (whitespace between tags) is dropped
                // instead of creating empty paragraphs.
                if open.is_none() && !run.iter().all(|byte| byte.is_ascii_whitespace()) {
                    open = document.begin(Block::Paragraph, open, Declaration::default());
                }
                if open.is_some() {
                    let style = emphasis_style(&emphasis)
                        | (block_color << COLOR_SHIFT)
                        | if cell { cell_style } else { 0 };
                    if preformatted {
                        document.push_text_pre(run, link, style);
                    } else {
                        document.push_text(run, link, style, &mut pending_space);
                    }
                }
            }
            index = end;
        }
        document.finish(open);
        document
    }

    fn begin(&mut self, block: Block, open: Option<Block>, decl: Declaration) -> Option<Block> {
        if open == Some(block) {
            return open;
        }
        self.finish(open);
        if self.count == MAX_NODES {
            self.truncated = true;
            return None;
        }
        let start = self.text_len as u16;
        self.nodes[self.count] = Node {
            block,
            start,
            end: start,
            width: 0,
            height: 0,
            image: NO_LINK,
            align: decl.align,
            margin: decl.margin,
            padding: decl.padding,
            color: decl.color,
            action: 0,
        };
        self.count += 1;
        Some(block)
    }

    fn finish(&mut self, open: Option<Block>) {
        let Some(_) = open else {
            return;
        };
        if self.count == 0 {
            return;
        }
        let node = &mut self.nodes[self.count - 1];
        // A `<pre>` block keeps the spaces the author wrote, including trailing
        // ones; every other block drops the space before its close tag.
        if node.block == Block::Preformatted {
            return;
        }
        // A trailing space before a close tag must not widen the line.
        while node.end > node.start && self.text[node.end as usize - 1] == b' ' {
            self.text_len -= 1;
            node.end -= 1;
        }
    }

    fn divider(&mut self, decl: Declaration) {
        if self.count == MAX_NODES {
            self.truncated = true;
            return;
        }
        let at = self.text_len as u16;
        self.nodes[self.count] = Node {
            block: Block::Divider,
            start: at,
            end: at,
            width: decl.thickness.max(1).min(MAX_RULE_THICKNESS as u16),
            height: 0,
            image: NO_LINK,
            align: 0,
            margin: decl.margin,
            padding: 0,
            color: decl.color,
            action: 0,
        };
        self.count += 1;
    }

    /// Records a block-level image whose `src` matches one of `assets`.
    fn push_image(&mut self, src: &[u8], assets: &[Asset]) {
        let Some(slot) = assets
            .iter()
            .position(|asset| asset.source.as_bytes() == src)
        else {
            return;
        };
        let Some((width, height, _)) = image::dimensions(assets[slot].data) else {
            return;
        };
        if self.count == MAX_NODES {
            self.truncated = true;
            return;
        }
        let at = self.text_len as u16;
        self.nodes[self.count] = Node {
            block: Block::Image,
            start: at,
            end: at,
            width,
            height,
            image: slot as u8,
            align: 0,
            margin: 0,
            padding: 0,
            color: 0,
            action: 0,
        };
        self.count += 1;
    }

    /// Records a block-level text field.
    ///
    /// The field name becomes the node's characters so a caller can read it
    /// back through [`Document::node_text`]; the entered characters belong to
    /// the caller. `action` is the form target the field submits to and is
    /// stored in a separate table, because one page may submit to several
    /// targets without spending another node field on each.
    fn push_input(&mut self, body: &[u8]) {
        if self.count == MAX_NODES {
            self.truncated = true;
            return;
        }
        let name = attribute(body, b"name").unwrap_or(b"");
        let action = attribute(body, b"action")
            .map(|target| self.add_action(target))
            .unwrap_or(0);
        let start = self.text_len as u16;
        for byte in name {
            if self.text_len == MAX_TEXT {
                self.truncated = true;
                break;
            }
            self.text[self.text_len] = *byte;
            self.marks[self.text_len] = 0;
            self.styles[self.text_len] = 0;
            self.text_len += 1;
        }
        self.nodes[self.count] = Node {
            block: Block::Input,
            start,
            end: self.text_len as u16,
            width: 0,
            height: 0,
            image: NO_LINK,
            align: 0,
            margin: 0,
            padding: 0,
            color: 0,
            action,
        };
        self.count += 1;
    }

    /// Interns one submit target and returns its slot plus one, or `0` when the
    /// table is full so the caller falls back to the page address.
    fn add_action(&mut self, target: &[u8]) -> u8 {
        if self.action_len + target.len() + 1 > MAX_HREFS
            || target.is_empty()
            || self.action_count == u8::MAX as usize
        {
            return 0;
        }
        for byte in target {
            self.actions[self.action_len] = *byte;
            self.action_len += 1;
        }
        self.actions[self.action_len] = 0;
        self.action_len += 1;
        self.action_count += 1;
        self.action_count as u8
    }

    /// Submit target of the `slot` an input node carries, if it names one.
    pub fn action(&self, slot: u8) -> Option<&str> {
        if slot == 0 {
            return None;
        }
        // Targets are appended in slot order and separated by NUL, so the
        // `slot`-th string starts after `slot - 1` terminators.
        let mut start = 0usize;
        for _ in 1..slot {
            start += self.actions[start..self.action_len]
                .iter()
                .position(|byte| *byte == 0)?
                + 1;
            if start >= self.action_len {
                return None;
            }
        }
        let end = self.actions[start..self.action_len]
            .iter()
            .position(|byte| *byte == 0)
            .map(|at| start + at)?;
        core::str::from_utf8(&self.actions[start..end]).ok()
    }

    /// The `ordinal`-th input field node of the document, in layout order.
    pub fn input_node(&self, ordinal: usize) -> Option<Node> {
        (0..self.count)
            .filter(|index| self.nodes[*index].block == Block::Input)
            .nth(ordinal)
            .map(|index| self.nodes[index])
    }

    /// Number of input fields the document declares.
    pub fn input_count(&self) -> usize {
        self.nodes[..self.count]
            .iter()
            .filter(|node| node.block == Block::Input)
            .count()
    }

    /// Resolves the declarations a tag starts with: its `<style>` rules first,
    /// then its own `style` attribute, which therefore wins. Only the documented
    /// properties are recognised and a refused value keeps what came before.
    fn declare_for(&mut self, tag: &[u8], body: &[u8]) -> Declaration {
        let mut decl = self.sheet_declaration(tag);
        if let Some(value) = attribute(body, b"style") {
            self.apply_declarations(value, &mut decl);
        }
        decl
    }

    /// Declarations that apply to `tag` from the document's `<style>` rules.
    ///
    /// Rules are applied in source order and a universal `*` rule counts for
    /// every tag; a field a rule leaves at zero does not erase an earlier one,
    /// because a declaration only carries what it explicitly set.
    fn sheet_declaration(&self, tag: &[u8]) -> Declaration {
        let mut decl = Declaration::default();
        for rule in &self.sheets[..self.sheet_count] {
            let name = &rule.name[..rule.len as usize];
            if name != tag && name != b"*" {
                continue;
            }
            if rule.decl.color != 0 {
                decl.color = rule.decl.color;
            }
            if rule.decl.align != 0 {
                decl.align = rule.decl.align;
            }
            if rule.decl.margin != 0 {
                decl.margin = rule.decl.margin;
            }
            if rule.decl.padding != 0 {
                decl.padding = rule.decl.padding;
            }
            if rule.decl.thickness != 0 {
                decl.thickness = rule.decl.thickness;
            }
        }
        decl
    }

    /// Applies `;`-separated declarations to `decl`, interning colours.
    fn apply_declarations(&mut self, value: &[u8], decl: &mut Declaration) {
        for piece in value.split(|byte| *byte == b';') {
            let Some(colon) = piece.iter().position(|byte| *byte == b':') else {
                continue;
            };
            let name = trim(&piece[..colon]);
            let value = trim(&piece[colon + 1..]);
            match name {
                b"color" => {
                    if let Some(rgb) = hex_color(value) {
                        decl.color = self.add_color(rgb);
                    }
                }
                b"text-align" => {
                    decl.align = match value {
                        b"center" => 1,
                        b"right" => 2,
                        b"left" => 0,
                        _ => continue,
                    }
                }
                b"margin" => decl.margin = length(value).unwrap_or(0),
                b"padding" => decl.padding = length(value).unwrap_or(0),
                b"height" => decl.thickness = length(value).unwrap_or(0) as u16,
                _ => {}
            }
        }
    }

    /// Interns `rgb` and returns its palette slot plus one, or `0` when the
    /// palette is full. The offset keeps `0` meaning "inherit the default".
    fn add_color(&mut self, rgb: u32) -> u8 {
        for (slot, color) in self.colors[..self.color_count].iter().enumerate() {
            if *color == rgb {
                return slot as u8 + 1;
            }
        }
        if self.color_count == MAX_COLORS {
            return 0;
        }
        self.colors[self.color_count] = rgb;
        self.color_count += 1;
        self.color_count as u8
    }

    /// Packed colour of one palette slot; `0` and unknown slots mean default.
    pub fn palette(&self, slot: u8) -> Option<u32> {
        let index = slot as usize;
        if index == 0 || index > self.color_count {
            return None;
        }
        Some(self.colors[index - 1])
    }

    /// Explicit colour of the character starting at `byte`, if it has one.
    pub fn color_at(&self, byte: usize) -> Option<u32> {
        if byte >= self.text_len {
            return None;
        }
        self.palette(self.styles[byte] >> COLOR_SHIFT)
    }

    /// Number of distinct colours the document's styles interned.
    pub fn color_count(&self) -> usize {
        self.color_count
    }

    /// Appends the cell separator `\t` to the current table row.
    fn push_separator(&mut self) {
        if self.count == 0 || self.text_len == MAX_TEXT {
            if self.text_len == MAX_TEXT {
                self.truncated = true;
            }
            return;
        }
        self.text[self.text_len] = b'\t';
        self.marks[self.text_len] = 0;
        self.styles[self.text_len] = 0;
        self.text_len += 1;
        let node = &mut self.nodes[self.count - 1];
        node.end = self.text_len as u16;
    }

    /// Appends preformatted text: whitespace and newlines are copied verbatim,
    /// while entities still decode so `&lt;` in a listing stays readable.
    fn push_text_pre(&mut self, bytes: &[u8], link: u8, style: u8) {
        if self.count == 0 {
            return;
        }
        let mut index = 0usize;
        while index < bytes.len() {
            if bytes[index] == b'&' {
                if let Some((decoded, consumed)) = entity(&bytes[index..]) {
                    let mut buffer = [0u8; 4];
                    for piece in decoded.encode_utf8(&mut buffer).as_bytes() {
                        self.push_byte(*piece, link, style);
                    }
                    index += consumed;
                    continue;
                }
            }
            let width = utf8_width(bytes[index]);
            let end = (index + width).min(bytes.len());
            for piece in &bytes[index..end] {
                self.push_byte(*piece, link, style);
            }
            index = end;
        }
    }

    /// Reads the declarations of one `<style>` element into the rule table.
    ///
    /// The grammar is deliberately small: `selector[, selector] { declarations }`,
    /// where a selector is an element name the subset lays out or `*`. Comments,
    /// at-rules and any selector the subset cannot match are skipped.
    fn parse_sheet(&mut self, bytes: &[u8]) {
        let mut index = 0usize;
        while index < bytes.len() && self.sheet_count < MAX_SHEETS {
            let Some(open) = find(bytes, index, b'{') else {
                break;
            };
            let Some(close) = find(bytes, open + 1, b'}') else {
                break;
            };
            let mut decl = Declaration::default();
            self.apply_declarations(&bytes[open + 1..close], &mut decl);
            for name in bytes[index..open].split(|byte| *byte == b',') {
                let name = trim(name);
                if name.is_empty() || !sheet_selector(name) || self.sheet_count == MAX_SHEETS {
                    continue;
                }
                let len = name.len().min(SELECTOR_MAX);
                let mut rule = SheetRule {
                    name: [0; SELECTOR_MAX],
                    len: len as u8,
                    decl,
                };
                rule.name[..len].copy_from_slice(&name[..len]);
                self.sheets[self.sheet_count] = rule;
                self.sheet_count += 1;
            }
            index = close + 1;
        }
    }

    /// Number of rules read from the document's `<style>` element.
    pub fn sheet_count(&self) -> usize {
        self.sheet_count
    }

    fn push_break(&mut self, open: Option<Block>) {
        if open.is_none() {
            return;
        }
        if self.text_len < MAX_TEXT {
            self.text[self.text_len] = b'\n';
            self.marks[self.text_len] = 0;
            self.styles[self.text_len] = 0;
            self.text_len += 1;
            let node = &mut self.nodes[self.count - 1];
            node.end = self.text_len as u16;
        } else {
            self.truncated = true;
        }
    }

    fn push_title(&mut self, bytes: &[u8]) {
        for byte in bytes {
            if self.title_len < self.title.len() {
                self.title[self.title_len] = *byte;
                self.title_len += 1;
            }
        }
    }

    /// Appends `bytes` to the current node, decoding entities and collapsing
    /// runs of whitespace into a single space.
    fn push_text(&mut self, bytes: &[u8], link: u8, style: u8, pending_space: &mut bool) {
        if self.count == 0 {
            return;
        }
        let mut index = 0usize;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte.is_ascii_whitespace() {
                *pending_space = true;
                index += 1;
                continue;
            }
            if self.text_len == MAX_TEXT {
                self.truncated = true;
                return;
            }
            if *pending_space && self.has_text() {
                self.push_byte(b' ', link, style & !EMPHASIS_MASK);
                *pending_space = false;
            }
            if byte == b'&' {
                if let Some((decoded, consumed)) = entity(&bytes[index..]) {
                    let mut buffer = [0u8; 4];
                    for piece in decoded.encode_utf8(&mut buffer).as_bytes() {
                        self.push_byte(*piece, link, style);
                    }
                    index += consumed;
                    continue;
                }
            }
            // Copy one whole UTF-8 scalar so marks stay byte-aligned.
            let width = utf8_width(byte);
            let end = (index + width).min(bytes.len());
            for piece in &bytes[index..end] {
                self.push_byte(*piece, link, style);
            }
            index = end;
        }
    }

    fn has_text(&self) -> bool {
        self.count > 0 && self.nodes[self.count - 1].end > self.nodes[self.count - 1].start
    }

    fn push_byte(&mut self, byte: u8, link: u8, style: u8) {
        if self.text_len == MAX_TEXT {
            self.truncated = true;
            return;
        }
        self.text[self.text_len] = byte;
        self.marks[self.text_len] = link;
        self.styles[self.text_len] = style;
        for (slot, bit) in [EMPHASIS_BOLD, EMPHASIS_ITALIC, EMPHASIS_CODE].iter().enumerate() {
            if style & bit != 0 {
                self.emphasis[slot] = self.emphasis[slot].saturating_add(1);
            }
        }
        self.text_len += 1;
        let node = &mut self.nodes[self.count - 1];
        node.end = self.text_len as u16;
    }

    fn add_link(&mut self, href: &[u8]) -> u8 {
        if self.link_count == MAX_LINKS || self.href_len + href.len() >= MAX_HREFS {
            return 0;
        }
        let start = self.href_len as u16;
        for byte in href {
            self.hrefs[self.href_len] = *byte;
            self.href_len += 1;
        }
        self.hrefs[self.href_len] = 0;
        self.href_len += 1;
        self.links[self.link_count] = Link {
            start,
            end: start + href.len() as u16,
        };
        self.link_count += 1;
        self.link_count as u8
    }

    pub fn node_count(&self) -> usize {
        self.count
    }

    pub fn node(&self, index: usize) -> Option<Node> {
        (index < self.count).then(|| self.nodes[index])
    }

    pub fn text(&self) -> &str {
        core::str::from_utf8(&self.text[..self.text_len]).unwrap_or("")
    }

    pub fn node_text(&self, node: Node) -> &str {
        core::str::from_utf8(&self.text[node.start as usize..node.end as usize]).unwrap_or("")
    }

    pub fn link_count(&self) -> usize {
        self.link_count
    }

    pub fn href(&self, index: usize) -> Option<&str> {
        if index >= self.link_count {
            return None;
        }
        let link = self.links[index];
        core::str::from_utf8(&self.hrefs[link.start as usize..link.end as usize]).ok()
    }

    pub fn title(&self) -> &str {
        core::str::from_utf8(&self.title[..self.title_len]).unwrap_or("")
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    fn mark(&self, byte: usize) -> u8 {
        self.marks[byte]
    }

    /// Inline emphasis bits for the character starting at `byte`.
    pub fn style_at(&self, byte: usize) -> u8 {
        if byte < self.text_len {
            self.styles[byte]
        } else {
            0
        }
    }

    /// Bytes carrying bold, italic and code emphasis, for the boot self-check.
    pub fn emphasis_bytes(&self) -> [u16; 3] {
        self.emphasis
    }
}

/// Which emphasis counter a tag name drives, if any.
fn emphasis_slot(name: &[u8]) -> Option<usize> {
    match name {
        b"b" | b"strong" => Some(0),
        b"i" | b"em" => Some(1),
        b"code" => Some(2),
        _ => None,
    }
}

fn emphasis_style(counts: &[u8; 3]) -> u8 {
    let mut style = 0u8;
    if counts[0] > 0 {
        style |= EMPHASIS_BOLD;
    }
    if counts[1] > 0 {
        style |= EMPHASIS_ITALIC;
    }
    if counts[2] > 0 {
        style |= EMPHASIS_CODE;
    }
    style
}

/// Block a tag name opens, if the parser lays it out as one.
fn block_kind(name: &[u8]) -> Option<Block> {
    match name {
        b"h1" => Some(Block::Heading1),
        b"h2" => Some(Block::Heading2),
        b"p" => Some(Block::Paragraph),
        b"li" => Some(Block::Item),
        b"pre" => Some(Block::Preformatted),
        _ => None,
    }
}

/// True when a `<style>` selector names something the subset can match.
fn sheet_selector(name: &[u8]) -> bool {
    name == b"*"
        || block_kind(name).is_some()
        || matches!(name, b"tr" | b"td" | b"th" | b"hr" | b"table")
}

/// Trims ASCII whitespace from both ends of a declaration.
fn trim(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|at| at + 1)
        .unwrap_or(start);
    &bytes[start..end.max(start)]
}

/// Parses `#rgb` or `#rrggbb` into a packed `0x00RRGGBB` colour.
///
/// Named colours, `rgb(...)` and alpha are refused, which is the documented
/// boundary: a colour the style parser cannot read leaves the default.
fn hex_color(value: &[u8]) -> Option<u32> {
    let digits = value.strip_prefix(b"#")?;
    let color = match digits.len() {
        3 => {
            let red = nibble(digits[0])? * 17;
            let green = nibble(digits[1])? * 17;
            let blue = nibble(digits[2])? * 17;
            red << 16 | green << 8 | blue
        }
        6 => {
            let red = nibble(digits[0])? << 4 | nibble(digits[1])?;
            let green = nibble(digits[2])? << 4 | nibble(digits[3])?;
            let blue = nibble(digits[4])? << 4 | nibble(digits[5])?;
            red << 16 | green << 8 | blue
        }
        _ => return None,
    };
    Some(color)
}

fn nibble(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some((byte - b'0') as u32),
        b'a'..=b'f' => Some((byte - b'a' + 10) as u32),
        b'A'..=b'F' => Some((byte - b'A' + 10) as u32),
        _ => None,
    }
}

/// Parses `Npx` or `N` into a spacing value clamped to [`MAX_SPACING`].
fn length(value: &[u8]) -> Option<u8> {
    let digits = value.strip_suffix(b"px").unwrap_or(value);
    if digits.is_empty() {
        return None;
    }
    let mut value = 0u32;
    for byte in digits {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((byte - b'0') as u32)?;
    }
    Some(value.min(MAX_SPACING as u32) as u8)
}

/// One positioned run of characters sharing a link and a style.
#[derive(Clone, Copy)]
pub struct Run {
    /// Byte offset of the first character inside [`Document::text`].
    pub start: u16,
    /// Length in bytes.
    pub len: u16,
    pub x: i32,
    pub y: i32,
    /// `0` body, `1` h1, `2` h2, `3` list item.
    pub style: u8,
    /// Inline emphasis bits, see [`EMPHASIS_BOLD`] and friends.
    pub emphasis: u8,
    /// Palette slot from the block's `style` attribute, `0` for default.
    pub color: u8,
    pub link: u8,
}

impl Run {
    pub const EMPTY: Run = Run {
        start: 0,
        len: 0,
        x: 0,
        y: 0,
        style: 0,
        emphasis: 0,
        color: 0,
        link: NO_LINK,
    };
}

/// Axis-aligned rectangle in layout space.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const EMPTY: Rect = Rect {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };

    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.width > 0
            && self.height > 0
            && x >= self.x
            && y >= self.y
            && x < self.x + self.width
            && y < self.y + self.height
    }

    fn union(self, other: Rect) -> Rect {
        if self.width <= 0 || self.height <= 0 {
            return other;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Rect {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }
}

/// A document laid out at one width: positioned runs, image rectangles and
/// link rectangles.
pub struct Layout {
    runs: [Run; MAX_RUNS],
    count: usize,
    images: [(Rect, u8); MAX_IMAGES],
    image_count: usize,
    rules: [(Rect, u8); MAX_RULES],
    rule_count: usize,
    inputs: [(Rect, u8); MAX_INPUTS],
    input_count: usize,
    links: [(Rect, u8); MAX_LINKS],
    link_count: usize,
    height: i32,
    truncated: bool,
}

impl Layout {
    const EMPTY: Layout = Layout {
        runs: [Run::EMPTY; MAX_RUNS],
        count: 0,
        images: [(Rect::EMPTY, NO_LINK); MAX_IMAGES],
        image_count: 0,
        rules: [(Rect::EMPTY, 0); MAX_RULES],
        rule_count: 0,
        inputs: [(Rect::EMPTY, 0); MAX_INPUTS],
        input_count: 0,
        links: [(Rect::EMPTY, NO_LINK); MAX_LINKS],
        link_count: 0,
        height: 0,
        truncated: false,
    };

    pub fn run_count(&self) -> usize {
        self.count
    }

    /// An empty layout, usable in a `const` initialiser.
    pub const fn empty() -> Self {
        Self::EMPTY
    }

    pub fn run(&self, index: usize) -> Option<Run> {
        (index < self.count).then(|| self.runs[index])
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    pub fn image_count(&self) -> usize {
        self.image_count
    }

    /// Rectangle and asset index of one image, in layout space.
    pub fn image(&self, index: usize) -> Option<(Rect, u8)> {
        (index < self.image_count).then(|| self.images[index])
    }

    pub fn link_count(&self) -> usize {
        self.link_count
    }

    pub fn rule_count(&self) -> usize {
        self.rule_count
    }

    /// Rectangle and palette slot of one horizontal rule, in layout space.
    pub fn rule(&self, index: usize) -> Option<(Rect, u8)> {
        (index < self.rule_count).then(|| self.rules[index])
    }

    pub fn link_rect(&self, index: usize) -> Option<Rect> {
        (index < self.link_count).then(|| self.links[index].0)
    }

    pub fn input_count(&self) -> usize {
        self.input_count
    }

    /// Rectangle and input ordinal of one laid-out field, in layout space.
    pub fn input(&self, index: usize) -> Option<(Rect, u8)> {
        (index < self.input_count).then(|| self.inputs[index])
    }

    /// Returns the ordinal of the input field covering `(x, y)`.
    pub fn input_at(&self, x: i32, y: i32) -> Option<u8> {
        self.inputs[..self.input_count]
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, ordinal)| *ordinal)
    }

    /// Returns the link covering `(x, y)`, in layout space.
    pub fn link_at(&self, x: i32, y: i32) -> Option<u8> {
        self.links[..self.link_count]
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, link)| *link)
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }
}

/// Lays `document` out in a single column of `width` pixels.
pub fn layout(document: &Document, width: i32) -> Layout {
    let mut out = Layout::EMPTY;
    if width <= 0 {
        return out;
    }
    let mut y = 0;
    for index in 0..document.node_count() {
        let Some(node) = document.node(index) else {
            break;
        };
        match node.block {
            Block::Divider => {
                if out.rule_count == MAX_RULES {
                    out.truncated = true;
                    break;
                }
                let thickness = (node.width as i32).clamp(1, MAX_RULE_THICKNESS);
                let margin = node.margin as i32;
                let top = y + 6 + margin;
                out.rules[out.rule_count] = (
                    Rect {
                        x: 0,
                        y: top,
                        width,
                        height: thickness,
                    },
                    node.color,
                );
                out.rule_count += 1;
                y = top + thickness + 6 + margin;
            }
            Block::Image => {
                let (drawn_width, drawn_height) = fit(node.width, node.height, width);
                if drawn_width <= 0 || drawn_height <= 0 {
                    continue;
                }
                if out.image_count == MAX_IMAGES {
                    out.truncated = true;
                    break;
                }
                let top = y + 4;
                out.images[out.image_count] = (
                    Rect {
                        x: 0,
                        y: top,
                        width: drawn_width,
                        height: drawn_height,
                    },
                    node.image,
                );
                out.image_count += 1;
                y = top + drawn_height + 8;
            }
            Block::Input => {
                if out.input_count == MAX_INPUTS {
                    out.truncated = true;
                    break;
                }
                let top = y + 4;
                let field_width = width.min(INPUT_MAX_WIDTH);
                out.inputs[out.input_count] = (
                    Rect {
                        x: 0,
                        y: top,
                        width: field_width,
                        height: INPUT_HEIGHT,
                    },
                    out.input_count as u8,
                );
                out.input_count += 1;
                y = top + INPUT_HEIGHT + 8;
            }
            Block::TableRow => {
                y = layout_row(document, node, width, y, &mut out);
            }
            block => {
                let (scale, base_indent, before, after) = metrics(block);
                let padding = node.padding as i32;
                let margin = node.margin as i32;
                y += before + margin + padding;
                let indent = base_indent + padding;
                y = wrap(
                    document,
                    node,
                    scale,
                    indent,
                    width - padding,
                    y,
                    node.align,
                    &mut out,
                );
                y += after + margin + padding;
            }
        }
        if out.truncated {
            break;
        }
    }
    out.height = y;
    out
}

fn metrics(block: Block) -> (i32, i32, i32, i32) {
    match block {
        Block::Heading1 => (3, 0, 6, 10),
        Block::Heading2 => (2, 0, 8, 6),
        Block::Paragraph => (2, 0, 0, 8),
        Block::Item => (2, 14, 2, 4),
        // A `<pre>` keeps a fixed left gutter so a listing reads as one block.
        Block::Preformatted => (2, 8, 6, 10),
        Block::Divider | Block::Image | Block::Input | Block::TableRow => (2, 0, 0, 0),
    }
}

/// Lays out one `<tr>`: cells get equal columns, each cell wraps inside its
/// column, and the row is as tall as its tallest cell.
///
/// Extra cells beyond [`MAX_TABLE_COLUMNS`] stay in the last column instead of
/// being dropped, so no text disappears; narrow columns still guarantee a
/// minimum width so words remain breakable.
fn layout_row(document: &Document, node: Node, width: i32, top: i32, out: &mut Layout) -> i32 {
    let text = &document.text().as_bytes()[node.start as usize..node.end as usize];
    let mut starts = [0usize; MAX_TABLE_COLUMNS];
    let mut ends = [0usize; MAX_TABLE_COLUMNS];
    let mut cells = 0usize;
    let mut start = 0usize;
    for at in 0..text.len() {
        if text[at] != b'\t' {
            continue;
        }
        if cells + 1 == MAX_TABLE_COLUMNS {
            break;
        }
        starts[cells] = start;
        ends[cells] = at;
        cells += 1;
        start = at + 1;
    }
    if cells < MAX_TABLE_COLUMNS {
        starts[cells] = start;
        ends[cells] = text.len();
        cells += 1;
    }
    let column = (width / cells.max(1) as i32).max(1);
    let mut bottom = top + 4;
    for cell in 0..cells {
        let left = cell as i32 * column + 4;
        let right = ((cell as i32 + 1) * column - 4).max(left + 8).min(width);
        let (start, end) = trim_range(text, starts[cell], ends[cell]);
        if start >= end {
            continue;
        }
        let cell_bottom = wrap_span(document, node, 2, left, right, bottom, 0, out, start, end);
        bottom = bottom.max(cell_bottom);
    }
    bottom + 4
}

/// Trims ASCII whitespace from one cell range, keeping the byte offsets.
fn trim_range(text: &[u8], mut start: usize, mut end: usize) -> (usize, usize) {
    while start < end && text[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && text[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    (start, end)
}

/// Scales an intrinsic image size down to the column, keeping the aspect ratio.
///
/// Only shrinking is implemented; an image narrower than the column keeps its
/// pixel size, so the common case is drawn one source pixel per screen pixel.
fn fit(width: u16, height: u16, column: i32) -> (i32, i32) {
    let width = width as i32;
    let height = height as i32;
    if width <= 0 || height <= 0 || column <= 0 {
        return (0, 0);
    }
    if width <= column {
        return (width, height);
    }
    let drawn = column;
    let scaled = (height as i64 * column as i64 / width as i64).max(1) as i32;
    (drawn, scaled)
}

/// Height of one line of text at `scale`, including the gap to the next line.
pub fn line_height(scale: i32) -> i32 {
    GLYPH_HEIGHT * scale + 7
}

/// Width of one character at `scale`, identical to the framebuffer font.
pub fn advance(character: char, scale: i32) -> i32 {
    if character.is_ascii() {
        ASCII_ADVANCE * scale
    } else {
        ((CJK_ADVANCE - 1) + 1) * (scale / 2).max(1)
    }
}

/// Width of `text` at `scale`.
pub fn text_width(text: &str, scale: i32) -> i32 {
    text.chars().map(|character| advance(character, scale)).sum()
}

fn wrap(
    document: &Document,
    node: Node,
    scale: i32,
    indent: i32,
    width: i32,
    top: i32,
    align: u8,
    out: &mut Layout,
) -> i32 {
    wrap_span(document, node, scale, indent, width, top, align, out, 0, node.end as usize - node.start as usize)
}

/// Wraps the byte range `start..end` of one node, which lets a table cell lay
/// out its own slice of a row without splitting the node.
#[allow(clippy::too_many_arguments)]
fn wrap_span(
    document: &Document,
    node: Node,
    scale: i32,
    indent: i32,
    width: i32,
    top: i32,
    align: u8,
    out: &mut Layout,
    start: usize,
    end: usize,
) -> i32 {
    let text = &document.text[node.start as usize..node.end as usize];
    let style = match node.block {
        Block::Heading1 => 1,
        Block::Heading2 => 2,
        Block::Item => 3,
        _ => 0,
    };
    let limit = (width - indent).max(scale * 8);
    // Left edge of one line once `text-align` is applied. Every line is emitted
    // exactly once, so the offset is computed from the characters about to be
    // placed instead of being tracked through the wrapping loop.
    let line_left = |start: usize, end: usize| -> i32 {
        if align == 0 {
            return indent;
        }
        let bytes = &document.text().as_bytes()[node.start as usize + start
            ..node.start as usize + end];
        let line_width = text_width(core::str::from_utf8(bytes).unwrap_or(""), scale);
        let spare = (limit - line_width).max(0);
        if align == 1 {
            indent + spare / 2
        } else {
            indent + spare
        }
    };
    let mut line_top = top;
    let mut line_start = start;
    let mut line_width = 0i32;
    let mut last_space: Option<(usize, i32)> = None;
    let mut index = start;
    while index < end {
        let character = char_at(text, index);
        let width_of = advance(character, scale);
        if character == '\n' {
            let left = line_left(line_start, index);
            emit(document, node, style, scale, left, line_top, line_start, index, out);
            index += 1;
            line_start = index;
            line_width = 0;
            last_space = None;
            line_top += line_height(scale);
            continue;
        }
        if line_width + width_of > limit && line_width > 0 {
            // Break at the last space when one exists, otherwise mid-word, so a
            // long token still lands inside the page rather than off the edge.
            match last_space {
                Some((space, before)) if space > line_start => {
                    let left = line_left(line_start, space);
                    emit(document, node, style, scale, left, line_top, line_start, space, out);
                    line_start = space + 1;
                    line_width -= before + advance(' ', scale);
                }
                _ => {
                    let left = line_left(line_start, index);
                    emit(document, node, style, scale, left, line_top, line_start, index, out);
                    line_start = index;
                    line_width = 0;
                }
            }
            line_top += line_height(scale);
            last_space = None;
            // The character that overflowed starts the next line.
            if character != ' ' {
                line_width += width_of;
                index += character.len_utf8();
            } else {
                line_start = index + 1;
                index += 1;
            }
            continue;
        }
        if character == ' ' {
            last_space = Some((index, line_width));
        }
        line_width += width_of;
        index += character.len_utf8();
    }
    if line_start < end {
        let left = line_left(line_start, end);
        emit(document, node, style, scale, left, line_top, line_start, end, out);
        line_top += line_height(scale);
    }
    line_top
}

/// Emits the characters in `start..end` as runs split at link and style changes.
#[allow(clippy::too_many_arguments)]
fn emit(
    document: &Document,
    node: Node,
    style: u8,
    scale: i32,
    left: i32,
    y: i32,
    start: usize,
    end: usize,
    out: &mut Layout,
) {
    let mut index = start;
    let mut x = left;
    // A `<pre>` listing is drawn in the code style, so its runs carry the same
    // emphasis bit a `<code>` span would and the compositor paints a panel.
    let extra = if node.block == Block::Preformatted {
        EMPHASIS_CODE
    } else {
        0
    };
    while index < end {
        let mark = document.mark(node.start as usize + index);
        let emphasis = document.style_at(node.start as usize + index) | extra;
        let mut cursor = index;
        let mut width = 0;
        while cursor < end
            && document.mark(node.start as usize + cursor) == mark
            && (document.style_at(node.start as usize + cursor) | extra) == emphasis
        {
            let character = char_at(document.text().as_bytes(), node.start as usize + cursor);
            width += advance(character, scale);
            cursor += character.len_utf8();
        }
        if out.count == MAX_RUNS {
            out.truncated = true;
            return;
        }
        let run = Run {
            start: node.start + index as u16,
            len: (cursor - index) as u16,
            x,
            y,
            style,
            emphasis: emphasis & EMPHASIS_MASK,
            color: emphasis >> COLOR_SHIFT,
            link: if mark == 0 { NO_LINK } else { mark - 1 },
        };
        out.runs[out.count] = run;
        out.count += 1;
        if run.link != NO_LINK {
            let rect = Rect {
                x,
                y: y - 2,
                width,
                height: line_height(scale) - 2,
            };
            record_link(out, rect, run.link);
        }
        x += width;
        index = cursor;
    }
}

fn record_link(out: &mut Layout, rect: Rect, link: u8) {
    for entry in out.links[..out.link_count].iter_mut() {
        if entry.1 == link {
            entry.0 = entry.0.union(rect);
            return;
        }
    }
    if out.link_count == MAX_LINKS {
        return;
    }
    out.links[out.link_count] = (rect, link);
    out.link_count += 1;
}

fn char_at(bytes: &[u8], index: usize) -> char {
    let byte = bytes[index];
    let width = utf8_width(byte);
    let end = (index + width).min(bytes.len());
    core::str::from_utf8(&bytes[index..end])
        .ok()
        .and_then(|text| text.chars().next())
        .unwrap_or('\u{fffd}')
}

fn utf8_width(byte: u8) -> usize {
    if byte < 0x80 {
        1
    } else if byte >> 5 == 0b110 {
        2
    } else if byte >> 4 == 0b1110 {
        3
    } else if byte >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

fn find(bytes: &[u8], from: usize, needle: u8) -> Option<usize> {
    bytes[from..].iter().position(|byte| *byte == needle).map(|at| from + at)
}

/// Finds a multi-byte marker, used to skip the raw body of `<style>`/`<script>`.
fn find_sub(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if from >= bytes.len() || needle.len() > bytes.len() - from {
        return None;
    }
    bytes[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| from + at)
}

fn tag_name(body: &[u8]) -> Option<&[u8]> {
    let start = if body.first() == Some(&b'/') { 1 } else { 0 };
    let end = body[start..]
        .iter()
        .position(|byte| !byte.is_ascii_alphanumeric() && *byte != b'!')
        .map(|at| start + at)
        .unwrap_or(body.len());
    (end > start).then(|| &body[start..end])
}

/// Returns the value of `name` inside a tag body, unquoted and trimmed.
fn attribute<'a>(body: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    let mut index = 0usize;
    while index + name.len() < body.len() {
        if &body[index..index + name.len()] == name
            && body[index + name.len()] == b'='
            && (index == 0 || body[index - 1] == b' ' || body[index - 1] == b'\t')
        {
            let mut start = index + name.len() + 1;
            let quote = body.get(start).copied();
            if quote == Some(b'"') || quote == Some(b'\'') {
                start += 1;
            }
            let end = body[start..]
                .iter()
                .position(|byte| *byte == b'"' || *byte == b'\'' || *byte == b' ')
                .map(|at| start + at)
                .unwrap_or(body.len());
            return Some(&body[start..end]);
        }
        index += 1;
    }
    None
}

fn entity(bytes: &[u8]) -> Option<(char, usize)> {
    let end = find(bytes, 1, b';')?;
    if end > 10 {
        return None;
    }
    let name = &bytes[1..end];
    let decoded = match name {
        b"amp" => '&',
        b"lt" => '<',
        b"gt" => '>',
        b"quot" => '"',
        b"apos" => '\'',
        b"nbsp" => ' ',
        _ => {
            let digits = name.strip_prefix(b"#")?;
            let (radix, digits) = match digits.strip_prefix(b"x") {
                Some(hex) => (16, hex),
                None => (10, digits),
            };
            let text = core::str::from_utf8(digits).ok()?;
            let value = u32::from_str_radix(text, radix).ok()?;
            char::from_u32(value).unwrap_or('\u{fffd}')
        }
    };
    Some((decoded, end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "<html><head><title>Home</title></head><body>\
        <h1>VANTHEOR</h1>\
        <p>hello &amp; welcome to the browser.</p>\
        <ul><li>one</li><li>two</li></ul>\
        <p>see <a href=\"about:security\">the security page</a> for keys</p>\
        <hr>\
        </body></html>";

    #[test]
    fn parses_blocks_and_text() {
        let document = Document::parse(PAGE);
        assert_eq!(document.title(), "Home");
        assert_eq!(document.node_count(), 6);
        assert_eq!(document.node(0).unwrap().block, Block::Heading1);
        assert_eq!(document.node_text(document.node(0).unwrap()), "VANTHEOR");
        assert_eq!(
            document.node_text(document.node(1).unwrap()),
            "hello & welcome to the browser."
        );
    }

    #[test]
    fn keeps_list_items_and_dividers() {
        let document = Document::parse(PAGE);
        assert_eq!(document.node(2).unwrap().block, Block::Item);
        assert_eq!(document.node(3).unwrap().block, Block::Item);
        assert_eq!(document.node(5).unwrap().block, Block::Divider);
    }

    #[test]
    fn decodes_entities_and_numeric_references() {
        let document = Document::parse("<p>a&lt;b&#65;&#x42;&nbsp;c</p>");
        assert_eq!(document.node_text(document.node(0).unwrap()), "a<bAB c");
    }

    #[test]
    fn collapses_whitespace_across_inline_tags() {
        let document = Document::parse("<p>a <b>b</b>\n\n  c </p>");
        assert_eq!(document.node_text(document.node(0).unwrap()), "a b c");
    }

    #[test]
    fn emphasis_bits_reach_the_characters() {
        let document = Document::parse("<p>a <b>bold</b> and <code>x</code></p>");
        let text = document.text();
        let bold = text.find("bold").expect("bold text");
        let code = text.find('x').expect("code text");
        assert_eq!(document.style_at(bold), EMPHASIS_BOLD);
        assert_eq!(document.style_at(code), EMPHASIS_CODE);
        assert_eq!(document.style_at(0), 0);
        let [bold_bytes, italic_bytes, code_bytes] = document.emphasis_bytes();
        assert_eq!(bold_bytes, 4);
        assert_eq!(italic_bytes, 0);
        assert_eq!(code_bytes, 1);
    }

    #[test]
    fn nested_emphasis_sets_both_bits_and_splits_runs() {
        let document = Document::parse("<p><b>a<i>b</i></b>c</p>");
        let layout = layout(&document, 300);
        let mut found = None;
        for index in 0..layout.run_count() {
            let run = layout.run(index).unwrap();
            let text = &document.text()[run.start as usize..(run.start + run.len) as usize];
            if text == "b" {
                found = Some(run);
            }
        }
        let run = found.expect("the nested character keeps its own run");
        assert_eq!(run.emphasis, EMPHASIS_BOLD | EMPHASIS_ITALIC);
        assert!(layout.run_count() >= 3, "runs={}", layout.run_count());
    }

    #[test]
    fn unbalanced_emphasis_closes_clamp() {
        let document = Document::parse("<p></b></i>plain <b>bold</b></b> tail</p>");
        let text = document.text();
        assert_eq!(document.style_at(0), 0);
        assert_eq!(document.style_at(text.find("plain").unwrap()), 0);
        assert_eq!(document.style_at(text.find("tail").unwrap()), 0);
        assert_eq!(document.style_at(text.find("bold").unwrap()), EMPHASIS_BOLD);
    }

    #[test]
    fn records_links_once_and_exposes_hrefs() {
        let document = Document::parse(PAGE);
        assert_eq!(document.link_count(), 1);
        assert_eq!(document.href(0), Some("about:security"));
        assert_eq!(document.href(1), None);
    }

    #[test]
    fn unclosed_blocks_still_produce_nodes() {
        let document = Document::parse("<h1>title<p>body");
        assert_eq!(document.node_count(), 2);
        assert_eq!(document.node_text(document.node(1).unwrap()), "body");
    }

    #[test]
    fn wraps_at_spaces_within_the_width() {
        let document = Document::parse("<p>aaa bbb ccc ddd eee</p>");
        let layout = layout(&document, 60);
        assert!(layout.run_count() >= 3, "runs={}", layout.run_count());
        let mut runs = 0;
        for index in 0..layout.run_count() {
            let run = layout.run(index).unwrap();
            let text = &document.text()[run.start as usize..(run.start + run.len) as usize];
            assert!(text_width(text, 2) <= 60, "{text:?} is wider than the column");
            runs += 1;
            assert!(run.y >= 0);
        }
        assert_eq!(runs, layout.run_count());
    }

    #[test]
    fn long_tokens_break_instead_of_overflowing() {
        let document = Document::parse("<p>abcdefghijklmnopqrstuvwxyz</p>");
        let layout = layout(&document, 40);
        assert!(layout.run_count() >= 2);
        assert!(layout.height() > line_height(2));
    }

    #[test]
    fn link_runs_carry_rectangles_that_hit_test() {
        let document = Document::parse(PAGE);
        let layout = layout(&document, 320);
        assert_eq!(layout.link_count(), 1);
        let rect = layout.link_rect(0).unwrap();
        assert!(rect.width > 0 && rect.height > 0);
        assert_eq!(
            layout.link_at(rect.x + 1, rect.y + 1),
            Some(0),
            "rect={rect:?}"
        );
        assert_eq!(layout.link_at(0, 0), None);
    }

    #[test]
    fn headings_are_taller_than_body_text() {
        let document = Document::parse("<h1>big</h1><p>small</p>");
        let layout = layout(&document, 300);
        let heading = layout.run(0).unwrap();
        let body = layout.run(1).unwrap();
        assert_eq!(heading.style, 1);
        assert!(body.y - heading.y >= line_height(3));
    }

    #[test]
    fn empty_width_or_empty_document_lay_out_to_nothing() {
        let document = Document::parse("");
        assert_eq!(layout(&document, 200).run_count(), 0);
        let document = Document::parse(PAGE);
        assert_eq!(layout(&document, 0).run_count(), 0);
    }

    #[test]
    fn cjk_advance_matches_the_font_contract() {
        assert_eq!(text_width("ab", 2), 24);
        assert_eq!(text_width("中文", 2), 30);
        assert_eq!(advance('文', 1), 15);
    }

    const LOGO: &[u8] = b"P6\n2 1\n255\n\xff\x00\x00\x00\xff\x00";
    const WIDE: &[u8] = b"P6\n4 2\n255\n\
        \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\
        \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";
    const ASSETS: [Asset; 2] = [
        Asset {
            source: "/media/logo.ppm",
            data: LOGO,
        },
        Asset {
            source: "/media/wide.ppm",
            data: WIDE,
        },
    ];

    #[test]
    fn image_tags_become_block_nodes_with_intrinsic_size() {
        let document = Document::parse_with_images(
            "<p>before<img src=\"/media/logo.ppm\"><p>after</p>",
            &ASSETS,
        );
        assert_eq!(document.node_count(), 3);
        let image = document.node(1).unwrap();
        assert_eq!(image.block, Block::Image);
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.image, 0);
        assert_eq!(document.node_text(document.node(0).unwrap()), "before");
        assert_eq!(document.node_text(document.node(2).unwrap()), "after");
    }

    #[test]
    fn unknown_or_malformed_images_are_dropped() {
        let document = Document::parse("<p>a</p><img src=\"/media/logo.ppm\">");
        assert_eq!(document.node_count(), 1, "no asset means no image node");
        let broken = [Asset {
            source: "/media/broken.ppm",
            data: b"P6\n2 1\n255\n\xff",
        }];
        let document = Document::parse_with_images("<img src=\"/media/broken.ppm\">", &broken);
        assert_eq!(document.node_count(), 0);
    }

    #[test]
    fn layout_reserves_the_image_rectangle() {
        let document =
            Document::parse_with_images("<p>top</p><img src=\"/media/logo.ppm\"><p>bottom</p>", &ASSETS);
        let layout = layout(&document, 300);
        assert_eq!(layout.image_count(), 1);
        let (rect, asset) = layout.image(0).unwrap();
        assert_eq!(asset, 0);
        assert_eq!((rect.width, rect.height), (2, 1));
        assert!(rect.y > 0);
        let text_run = layout.run(0).unwrap();
        assert!(rect.y >= text_run.y + line_height(2), "image sits below the paragraph");
        assert!(layout.height() > rect.y + rect.height);
    }

    #[test]
    fn wide_images_shrink_to_the_column() {
        let document = Document::parse_with_images("<img src=\"/media/wide.ppm\">", &ASSETS);
        let layout = layout(&document, 2);
        let (rect, _) = layout.image(0).unwrap();
        assert_eq!((rect.width, rect.height), (2, 1), "4x2 scales to 2x1");
    }

    #[test]
    fn style_colour_reaches_characters_and_the_palette() {
        let document = Document::parse("<p style=\"color:#ff5ac8\">pink</p><p>plain</p>");
        let pink = document.text().find("pink").expect("pink text");
        assert_eq!(document.style_at(pink) >> COLOR_SHIFT, 1);
        assert_eq!(document.color_at(pink), Some(0x00ff_5ac8));
        assert_eq!(document.color_count(), 1);
        let plain = document.text().find("plain").expect("plain text");
        assert_eq!(document.color_at(plain), None, "colour must not leak out of its block");
        let run = layout(&document, 300).run(1).unwrap();
        assert_eq!(run.color, 0);
        assert_eq!(layout(&document, 300).run(0).unwrap().color, 1);
    }

    #[test]
    fn short_hex_is_expanded_and_bad_values_degrade_to_default() {
        let document =
            Document::parse("<p style=\"color:#0f0\">a</p><p style=\"color:red\">b</p>");
        assert_eq!(document.color_at(0), Some(0x0000_ff00));
        assert_eq!(document.color_at(1), None, "named colours are refused");
        assert_eq!(document.color_count(), 1);
        let refused = Document::parse(
            "<p style=\"text-align:justify;margin:auto;padding:5em;height:x\">a</p>",
        );
        let laid_out = layout(&refused, 200);
        assert_eq!(laid_out.run(0).unwrap().x, 0);
        assert_eq!(refused.color_count(), 0);
    }

    #[test]
    fn text_align_moves_the_line_start() {
        let width = 300;
        let left = layout(&Document::parse("<p>aligned line</p>"), width);
        let centre = layout(
            &Document::parse("<p style=\"text-align:center\">aligned line</p>"),
            width,
        );
        let right = layout(
            &Document::parse("<p style=\"text-align:right\">aligned line</p>"),
            width,
        );
        let (left_x, centre_x, right_x) = (
            left.run(0).unwrap().x,
            centre.run(0).unwrap().x,
            right.run(0).unwrap().x,
        );
        assert_eq!(left_x, 0);
        assert!(centre_x > left_x, "centre={centre_x}");
        assert!(right_x > centre_x, "centre={centre_x} right={right_x}");
        let text = "aligned line";
        assert_eq!(right_x + text_width(text, 2), width);
    }

    #[test]
    fn margin_and_padding_shift_the_block_and_its_successor() {
        let plain = layout(&Document::parse("<p>one</p><p>two</p>"), 300);
        let spaced = layout(
            &Document::parse("<p style=\"margin:6px;padding:4px\">one</p><p>two</p>"),
            300,
        );
        assert_eq!(plain.run(0).unwrap().x, 0);
        assert_eq!(spaced.run(0).unwrap().x, 4);
        assert!(
            spaced.run(0).unwrap().y >= plain.run(0).unwrap().y + 10,
            "margin and padding must push the first line down"
        );
        assert!(
            spaced.run(1).unwrap().y > plain.run(1).unwrap().y + 10,
            "the styled block must push the next one down"
        );
    }

    #[test]
    fn divider_thickness_and_colour_reach_the_layout() {
        let document =
            Document::parse("<p>top</p><hr style=\"height:4px;color:#38bdf8\"><p>bottom</p>");
        let laid_out = layout(&document, 300);
        assert_eq!(laid_out.rule_count(), 1);
        let (rect, slot) = laid_out.rule(0).unwrap();
        assert_eq!((rect.width, rect.height), (300, 4));
        assert_eq!(document.palette(slot), Some(0x0038_bdf8));
        assert!(rect.y >= laid_out.run(0).unwrap().y + line_height(2));
        assert!(laid_out.run(1).unwrap().y >= rect.y + rect.height);
    }

    #[test]
    fn dividers_default_to_one_pixel_in_the_default_colour() {
        let document = Document::parse("<hr>");
        let laid_out = layout(&document, 200);
        let (rect, slot) = laid_out.rule(0).unwrap();
        assert_eq!((rect.height, slot), (1, 0));
        assert_eq!(document.palette(slot), None);
        assert!(laid_out.run_count() == 0, "a rule is not a text run");
    }

    #[test]
    fn input_fields_carry_their_name_and_submit_target() {
        let document =
            Document::parse("<p>find</p><input name=\"q\" action=\"about:search\">");
        assert_eq!(document.input_count(), 1);
        let node = document.input_node(0).expect("input node");
        assert_eq!(node.block, Block::Input);
        assert_eq!(document.node_text(node), "q");
        assert_eq!(document.action(node.action), Some("about:search"));
    }

    #[test]
    fn input_without_target_falls_back_to_the_page() {
        let document = Document::parse("<input name=\"q\">");
        let node = document.input_node(0).unwrap();
        assert_eq!(document.action(node.action), None);
        assert_eq!(document.node_text(node), "q");
    }

    #[test]
    fn layout_positions_inputs_and_hit_tests_them() {
        let document = Document::parse(
            "<p>before</p><input name=\"q\" action=\"about:search\"><p>after</p>",
        );
        let laid_out = layout(&document, 300);
        assert_eq!(laid_out.input_count(), 1);
        let (rect, ordinal) = laid_out.input(0).expect("input rectangle");
        assert_eq!(ordinal, 0);
        assert_eq!(rect.height, INPUT_HEIGHT);
        assert_eq!(rect.width, INPUT_MAX_WIDTH);
        assert!(rect.y >= laid_out.run(0).unwrap().y + line_height(2));
        assert!(laid_out.run(1).unwrap().y >= rect.y + rect.height);
        assert_eq!(laid_out.input_at(rect.x + 2, rect.y + 2), Some(0));
        assert_eq!(laid_out.input_at(rect.x + 2, rect.y - 2), None);
        assert_eq!(laid_out.link_at(rect.x + 2, rect.y + 2), None);
    }

    #[test]
    fn input_width_is_capped_and_inputs_are_limited() {
        let document = Document::parse("<input name=\"a\"><input name=\"b\">");
        let laid_out = layout(&document, 500);
        assert_eq!(laid_out.input(0).unwrap().0.width, INPUT_MAX_WIDTH);
        let many = "<input name=\"a\"><input name=\"b\"><input name=\"c\">\
                    <input name=\"d\"><input name=\"e\">";
        let document = Document::parse(many);
        assert_eq!(layout(&document, 300).input_count(), MAX_INPUTS);
    }

    #[test]
    fn preformatted_keeps_whitespace_and_newlines() {
        let document = Document::parse("<pre>  two\n    indented</pre><p>collapsed   text</p>");
        let pre = document.node(0).unwrap();
        assert_eq!(pre.block, Block::Preformatted);
        assert_eq!(document.node_text(pre), "  two\n    indented");
        assert_eq!(document.node_text(document.node(1).unwrap()), "collapsed text");
        let laid_out = layout(&document, 300);
        let first = laid_out.run(0).unwrap();
        assert_eq!(first.x, 8, "the pre gutter is fixed");
        assert_eq!(
            &document.text()[first.start as usize..(first.start + first.len) as usize],
            "  two"
        );
        assert_eq!(first.emphasis & EMPHASIS_CODE, EMPHASIS_CODE);
        let second = laid_out.run(1).unwrap();
        assert!(second.y >= first.y + line_height(2), "newline starts a line");
        assert_eq!(
            &document.text()[second.start as usize..(second.start + second.len) as usize],
            "    indented",
            "the leading spaces survive into the second line"
        );
    }

    #[test]
    fn preformatted_keeps_trailing_spaces() {
        let document = Document::parse("<pre>a  </pre>");
        assert_eq!(document.node_text(document.node(0).unwrap()), "a  ");
    }

    #[test]
    fn table_rows_split_cells_and_bold_the_header() {
        let document = Document::parse(
            "<table><tr><th>Name</th><th>Value</th></tr>\
             <tr><td>width</td><td>420</td></tr></table>",
        );
        assert_eq!(document.node_count(), 2);
        let header = document.node(0).unwrap();
        assert_eq!(header.block, Block::TableRow);
        assert_eq!(document.node_text(header), "Name\tValue");
        assert_eq!(
            document.style_at(header.start as usize) & EMPHASIS_BOLD,
            EMPHASIS_BOLD
        );
        let body = document.node(1).unwrap();
        assert_eq!(document.node_text(body), "width\t420");
        assert_eq!(document.style_at(body.start as usize) & EMPHASIS_BOLD, 0);
        let laid_out = layout(&document, 400);
        let mut name_x = None;
        let mut value_x = None;
        for index in 0..laid_out.run_count() {
            let run = laid_out.run(index).unwrap();
            let text = &document.text()[run.start as usize..(run.start + run.len) as usize];
            if text == "Name" {
                name_x = Some(run.x);
            } else if text == "Value" {
                value_x = Some(run.x);
            }
        }
        assert_eq!(name_x, Some(4));
        assert!(value_x.unwrap() >= name_x.unwrap() + 190, "second column");
    }

    #[test]
    fn table_merges_overflowing_cells_into_the_last_column() {
        let document = Document::parse(
            "<table><tr><td>a</td><td>b</td><td>c</td><td>d</td><td>e</td></tr></table>",
        );
        assert_eq!(document.node_text(document.node(0).unwrap()), "a\tb\tc\td e");
        let laid_out = layout(&document, 400);
        assert!(laid_out.run_count() >= 4, "runs={}", laid_out.run_count());
        for index in 0..laid_out.run_count() {
            let run = laid_out.run(index).unwrap();
            assert!(run.x + text_width(
                &document.text()[run.start as usize..(run.start + run.len) as usize],
                2
            ) <= 400);
        }
    }

    #[test]
    fn stylesheet_rules_colour_blocks_and_cells() {
        let document = Document::parse(
            "<style>p, h1 { color:#ff0000 } th { color:#00ff00 }</style>\
             <h1>title</h1><p>body</p>\
             <table><tr><th>cell</th><td>plain</td></tr></table>",
        );
        assert_eq!(document.sheet_count(), 3);
        let detail = document.text().find("title").unwrap();
        assert_eq!(document.color_at(detail), Some(0x00ff_0000));
        let body = document.text().find("body").unwrap();
        assert_eq!(document.color_at(body), Some(0x00ff_0000));
        let cell = document.text().find("cell").unwrap();
        assert_eq!(document.color_at(cell), Some(0x0000_ff00));
        assert_eq!(document.color_at(document.text().find("plain").unwrap()), None);
        let laid_out = layout(&document, 300);
        assert!(laid_out.run(0).unwrap().color != 0);
    }

    #[test]
    fn inline_style_overrides_the_stylesheet() {
        let document = Document::parse(
            "<style>p { color:#ff0000 }</style><p style=\"color:#0000ff\">x</p>",
        );
        let at = document.text().find('x').unwrap();
        assert_eq!(document.color_at(at), Some(0x0000_00ff));
    }

    #[test]
    fn unsupported_selectors_are_skipped() {
        let document = Document::parse("<style>.lead, div { color:#ff0000 }</style><p>x</p>");
        assert_eq!(document.sheet_count(), 0);
        assert_eq!(document.color_at(document.text().find('x').unwrap()), None);
    }

    #[test]
    fn linked_stylesheet_asset_is_applied_and_missing_ones_ignored() {
        let css = b"pre, h2 { color:#f7b267 }";
        let sheets = [Asset {
            source: "/media/site.css",
            data: css,
        }];
        let document = Document::parse_with_sources(
            "<link rel=\"stylesheet\" href=\"/media/site.css\"><pre>code</pre>",
            &[],
            &sheets,
        );
        assert_eq!(document.sheet_count(), 2);
        let at = document.text().find("code").unwrap();
        assert_eq!(document.color_at(at), Some(0x00f7_b267));
        let missing = Document::parse_with_sources(
            "<link rel=\"stylesheet\" href=\"/media/missing.css\"><p>plain</p>",
            &[],
            &sheets,
        );
        assert_eq!(missing.sheet_count(), 0);
        assert_eq!(missing.color_at(missing.text().find("plain").unwrap()), None);
    }

    #[test]
    fn script_bodies_are_never_rendered() {
        let document = Document::parse("<p>a</p><script>var x = 1 < 2;</script><p>b</p>");
        assert_eq!(document.node_count(), 2);
        assert!(!document.text().contains("var"), "text={}", document.text());
        assert_eq!(document.node_text(document.node(1).unwrap()), "b");
    }
}
