//! Thin, backend-agnostic markdown IR plus its two projections.
//!
//! [`parse`] walks the pulldown-cmark event stream exactly once into an ordered
//! [`Vec<Node>`] — a *thin* IR that stays close to the event stream (block and
//! inline boundaries are markers; a fenced code block and a table collapse to a
//! single node because nothing is emitted between their open and close events).
//! Two projectors then read that one IR:
//!
//! - [`project_ansi`] replays the nodes into crossterm ANSI for the blocking
//!   REPL's streaming line renderer. It keeps the same style counters the
//!   pre-IR single-pass renderer used, so the byte output is unchanged.
//! - `project_ratatui` (added with the TUI markdown increment) maps the same
//!   nodes onto native ratatui `Span`s, so the full-screen shell renders real
//!   markdown instead of plain text.
//!
//! Parsing once and projecting twice is the point: the two terminal backends
//! share one document model and one [`crate::theme::Theme`] palette, so they can
//! no longer drift the way two independent walkers did.
//!
//! A fenced code block gets **cheap, theme-aware** highlighting: one regex-free
//! line scanner (keywords / strings / comments / numbers / type names) whose
//! colors come from the app's own `syntax_*` roles, so every colored glyph in a
//! transcript follows [`crate::theme`] (the fixed third-party palette that got
//! token coloring removed once is gone). Marks are closed within each line, so
//! no color can bleed across rows. Tables are drawn as a light box grid whose
//! column widths are measured in terminal cells, so CJK cell text stays aligned
//! with ASCII.
//!
//! The parser is built on a deliberate subset rather than `Options::all()`;
//! see [`RENDERED_OPTIONS`] for which grammars are in and why the rest are out.

use std::fmt::Write as FmtWrite;

use crossterm::style::{Color, Stylize};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style as RtStyle};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::render::ColorTheme;
use crate::theme::{glyphs, Theme as AppTheme};

/// Inline emphasis/strong flags, resolved at parse time and baked onto a text
/// run. Link and block-quote context are *not* baked: they are carried by
/// [`Node::LinkStart`]/[`Node::QuoteStart`] markers so each projector applies
/// them with the same priority the streaming renderer always used — with one
/// §39 fix: `strong && emphasis` (from `***both***`) composes bold *and*
/// italic instead of the strong branch swallowing the emphasis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextStyle {
    pub emphasis: bool,
    pub strong: bool,
}

/// Column alignment from the table's delimiter row: `---`, `:---`, `:---:`,
/// `---:`. `None` renders exactly like `Left` — padding goes on the right —
/// which reproduces the pre-alignment rendering for every legacy table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    None,
    Left,
    Center,
    Right,
}

/// One node of the thin markdown IR. The variant order mirrors the document,
/// so a projector walks the slice front-to-back exactly as the event stream
/// arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// Heading open; `level` is 1..=6.
    HeadingStart {
        level: u8,
    },
    HeadingEnd,
    ParagraphStart,
    ParagraphEnd,
    /// Block-quote open. The ANSI projector emits the quote bar here and, to
    /// match the long-standing streaming-renderer behavior, keeps subsequent
    /// text quote-colored until the document ends.
    QuoteStart,
    QuoteEnd,
    ListStart,
    ListEnd,
    ItemStart,
    ItemEnd,
    /// A styled text run.
    Text {
        text: String,
        style: TextStyle,
    },
    /// Inline `` `code` ``.
    InlineCode {
        text: String,
    },
    /// OSC-8 hyperlink open with its target.
    LinkStart {
        url: String,
    },
    LinkEnd,
    /// An image, projected as a `[image:url]` marker.
    Image {
        url: String,
    },
    /// A task-list checkbox, projected as `[x]` / `[ ]`.
    TaskMarker {
        done: bool,
    },
    /// Raw HTML passthrough.
    Html {
        text: String,
    },
    SoftBreak,
    HardBreak,
    Rule,
    /// Strikethrough span open (`~~text~~`); the ANSI projector toggles the
    /// terminal's crossed-out SGR, which composes with whatever styling the
    /// enclosed runs carry.
    StrikeStart,
    StrikeEnd,
    /// A fenced or indented code block. `language` is empty for a bare fence and
    /// `"text"` for an indented block; `code` is the raw body.
    ///
    /// The body is highlighted by the line scanner below — deliberately cheap:
    /// keyword/string/comment/number/type runs against a per-language keyword
    /// list, no dependency, no language probe beyond the fence label, and every
    /// mark closes within its line (colors cannot bleed across rows, the
    /// failure mode that got the old span-level coloring rolled back). Unknown
    /// languages still get strings/comments/numbers via the shared profile.
    /// The fence marks and language label stay, because those are structure.
    CodeBlock {
        language: String,
        code: String,
    },
    /// A collected table as plain cell text (row 0 is the header). Cells are
    /// captured without styling so column-width math stays correct. The
    /// per-column alignment comes from the header delimiter row's colons; a
    /// column beyond its length renders left-aligned.
    Table {
        rows: Vec<Vec<String>>,
        alignments: Vec<Align>,
    },
}

/// Row-major accumulator for a markdown table, used while parsing. Cell bodies
/// are captured as plain text (no ANSI, no backticks) so widths measure right.
#[derive(Debug, Default)]
struct TableBuilder {
    rows: Vec<Vec<String>>,
    alignments: Vec<Align>,
    current_row: Vec<String>,
    current_cell: String,
    in_cell: bool,
}

impl TableBuilder {
    fn start_row(&mut self) {
        self.current_row.clear();
    }

    fn start_cell(&mut self) {
        self.current_cell.clear();
        self.in_cell = true;
    }

    fn end_cell(&mut self) {
        if self.in_cell {
            self.current_row
                .push(std::mem::take(&mut self.current_cell));
            self.in_cell = false;
        }
    }

    /// Commit the current row. Also flushes a dangling cell so the header works
    /// whether or not the parser wraps it in an explicit `TableRow`.
    fn end_row(&mut self) {
        self.end_cell();
        let row = std::mem::take(&mut self.current_row);
        if !row.is_empty() {
            self.rows.push(row);
        }
    }
}

/// The markdown subset this renderer implements — deliberately *not*
/// `Options::all()`.
///
/// `Options::all()` turns on fifteen switches, and ten of them produce events
/// the IR has no node for: we paid parse cost for syntax we then threw away.
/// Strikethrough, YAML and `+++` metadata blocks, definition lists,
/// superscript, subscript, wikilinks, GFM blockquote alerts and heading
/// attributes all parsed into nothing.
///
/// Two more of the fifteen were not merely wasted — they silently rewrote the
/// text we print:
///
/// - `ENABLE_SMART_PUNCTUATION` replaces ASCII in prose: `--` becomes an en dash
///   and `---` an em dash, `...` an ellipsis, `"`/`'` curly quotes. For an agent
///   whose job is to tell you `cargo build --release`, republishing that as
///   `–release` is a **wrong instruction**, not a typographic nicety. (Inside a
///   code span or fence it never applied, which is why it went unnoticed.)
/// - `ENABLE_MATH` reads `$…$` as inline math and prints the body without its
///   delimiters, so ordinary prose with prices can quietly lose its `$`.
///
/// What remains is the subset a terminal coding agent actually draws: `CommonMark`
/// core (headings, paragraphs, emphasis, lists, block quotes, code, links,
/// images, rules, HTML passthrough) plus tables and task-list markers. Everything
/// else is passed through as literal text — the honest rendering, since the
/// reader then sees the syntax instead of a silently wrong interpretation of it.
const RENDERED_OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_STRIKETHROUGH);

/// Horizontal-rule width in terminal cells. `---`, `***` and `___` alone on a
/// line all arrive as one `Node::Rule`; the projectors have no width context
/// (the ANSI one renders per settled block, not per frame), so the rule is a
/// fixed 60-cell muted line — the same pseudo-width discipline as the table
/// grid, which also draws without knowing the pane size.
const HR_WIDTH: usize = 60;

/// Parse `markdown` into the thin IR. One walk; both projections read the result.
#[must_use]
pub fn parse(markdown: &str) -> Vec<Node> {
    // Node count tracks event count closely (one node per block boundary and per
    // text run), so a rough guess still removes most of the growth reallocations.
    let mut nodes: Vec<Node> = Vec::with_capacity(markdown.len() / 16 + 8);
    let mut emphasis = 0usize;
    let mut strong = 0usize;
    let mut in_code_block = false;
    let mut code_buffer = String::new();
    let mut code_language = String::new();
    let mut table: Option<TableBuilder> = None;

    for event in Parser::new_ext(markdown, RENDERED_OPTIONS) {
        // True while the parser is inside a table cell: text/code are diverted
        // into the builder so column widths can be measured before drawing.
        let in_cell = table.as_ref().is_some_and(|b| b.in_cell);
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                nodes.push(Node::HeadingStart { level: level as u8 });
            }
            Event::End(TagEnd::Heading(..)) => nodes.push(Node::HeadingEnd),
            Event::Start(Tag::Paragraph) => nodes.push(Node::ParagraphStart),
            Event::End(TagEnd::Paragraph) => nodes.push(Node::ParagraphEnd),
            Event::Start(Tag::BlockQuote(..)) => nodes.push(Node::QuoteStart),
            Event::End(TagEnd::BlockQuote(..)) => nodes.push(Node::QuoteEnd),
            Event::End(TagEnd::Item) => nodes.push(Node::ItemEnd),
            Event::SoftBreak => nodes.push(Node::SoftBreak),
            Event::HardBreak => nodes.push(Node::HardBreak),
            Event::Start(Tag::List(_)) => nodes.push(Node::ListStart),
            Event::End(TagEnd::List(..)) => nodes.push(Node::ListEnd),
            Event::Start(Tag::Item) => nodes.push(Node::ItemStart),
            Event::Start(Tag::CodeBlock(kind)) => {
                in_code_block = true;
                code_language = match kind {
                    CodeBlockKind::Indented => String::from("text"),
                    CodeBlockKind::Fenced(lang) => lang.to_string(),
                };
                code_buffer.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                nodes.push(Node::CodeBlock {
                    language: std::mem::take(&mut code_language),
                    code: std::mem::take(&mut code_buffer),
                });
                in_code_block = false;
            }
            Event::Start(Tag::Emphasis) => emphasis += 1,
            Event::End(TagEnd::Emphasis) => emphasis = emphasis.saturating_sub(1),
            Event::Start(Tag::Strong) => strong += 1,
            Event::End(TagEnd::Strong) => strong = strong.saturating_sub(1),
            Event::Code(code) => {
                if in_cell {
                    if let Some(builder) = table.as_mut() {
                        builder.current_cell.push_str(code.as_ref());
                    }
                } else {
                    nodes.push(Node::InlineCode {
                        text: code.to_string(),
                    });
                }
            }
            Event::Rule => nodes.push(Node::Rule),
            Event::Text(text) => {
                if in_cell {
                    if let Some(builder) = table.as_mut() {
                        builder.current_cell.push_str(text.as_ref());
                    }
                } else if in_code_block {
                    code_buffer.push_str(text.as_ref());
                } else {
                    nodes.push(Node::Text {
                        text: text.to_string(),
                        style: TextStyle {
                            emphasis: emphasis > 0,
                            strong: strong > 0,
                        },
                    });
                }
            }
            Event::Html(html) | Event::InlineHtml(html) => nodes.push(Node::Html {
                text: html.to_string(),
            }),
            Event::TaskListMarker(done) => nodes.push(Node::TaskMarker { done }),
            Event::Start(Tag::Strikethrough) => nodes.push(Node::StrikeStart),
            Event::End(TagEnd::Strikethrough) => nodes.push(Node::StrikeEnd),
            // Footnotes and math need no arm: `RENDERED_OPTIONS` leaves both
            // grammars off, so the parser emits their syntax as ordinary text.
            // OSC-8 hyperlink: the label renders underlined in the link color
            // between the two markers. Inside a table cell the markers are
            // dropped (cell text is plain), mirroring the streaming renderer.
            Event::Start(Tag::Link { dest_url, .. }) => {
                if !in_cell {
                    nodes.push(Node::LinkStart {
                        url: dest_url.to_string(),
                    });
                }
            }
            Event::End(TagEnd::Link) => {
                if !in_cell {
                    nodes.push(Node::LinkEnd);
                }
            }
            Event::Start(Tag::Image { dest_url, .. }) => nodes.push(Node::Image {
                url: dest_url.to_string(),
            }),
            // -- Tables: collect rows, emit one node once the table ends ------
            Event::Start(Tag::Table(aligns)) => {
                table = Some(TableBuilder {
                    alignments: aligns
                        .iter()
                        .map(|align| match align {
                            Alignment::None => Align::None,
                            Alignment::Left => Align::Left,
                            Alignment::Center => Align::Center,
                            Alignment::Right => Align::Right,
                        })
                        .collect(),
                    ..TableBuilder::default()
                });
            }
            Event::Start(Tag::TableRow) => {
                if let Some(builder) = table.as_mut() {
                    builder.start_row();
                }
            }
            Event::Start(Tag::TableCell) => {
                if let Some(builder) = table.as_mut() {
                    builder.start_cell();
                }
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(builder) = table.as_mut() {
                    builder.end_cell();
                }
            }
            // Both row ends commit: the header may or may not be wrapped in an
            // explicit `TableRow` depending on the parser path.
            Event::End(TagEnd::TableRow | TagEnd::TableHead) => {
                if let Some(builder) = table.as_mut() {
                    builder.end_row();
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(builder) = table.take() {
                    nodes.push(Node::Table {
                        rows: builder.rows,
                        alignments: builder.alignments,
                    });
                }
            }
            _ => {}
        }
    }
    nodes
}

/// Project the IR into crossterm ANSI for the blocking REPL's streaming line
/// renderer. Style priority matches the historical single-pass renderer exactly
/// (link > strong > emphasis > quote), and the quote color, once entered, is
/// retained for the rest of the document to keep the byte output unchanged.
///
/// Every escape this emits derives from `theme`; a code block body is passed
/// through verbatim, so the terminal's own foreground and any color scheme the
/// user has chosen apply unchanged.
#[must_use]
pub fn project_ansi(nodes: &[Node], theme: &ColorTheme) -> String {
    // One text run per node, so the node count is a decent size proxy: guessing
    // low would cost a few growth copies, guessing high wastes memory.
    let mut out = String::with_capacity(nodes.len() * 24);
    let mut link_depth = 0usize;
    let mut list_depth = 0usize;
    let mut quote_active = false;
    // The current heading's level (0 = not inside one). The ladder is
    // document-style (§39): no literal `#` markers — H1 bold + underlined,
    // H2 behind a colored bar, H3 bold, H4+ bold italic — so a chat
    // transcript reads as a document instead of source.
    let mut heading_level = 0u8;
    for node in nodes {
        match node {
            Node::HeadingStart { level } => {
                out.push('\n');
                heading_level = *level;
                if *level == 2 {
                    let _ = write!(out, "{}", glyphs::HEADING_BAR.with(theme.heading()));
                }
            }
            Node::HeadingEnd => {
                heading_level = 0;
                out.push_str("\n\n");
            }
            Node::ParagraphEnd => out.push_str("\n\n"),
            Node::ParagraphStart => {}
            Node::QuoteStart => {
                quote_active = true;
                let _ = write!(out, "{}", glyphs::QUOTE_BAR.with(theme.quote()));
            }
            Node::QuoteEnd | Node::ItemEnd | Node::SoftBreak | Node::HardBreak => {
                out.push('\n');
            }
            Node::ListStart => list_depth += 1,
            Node::ListEnd => {
                list_depth = list_depth.saturating_sub(1);
                out.push('\n');
            }
            Node::ItemStart => {
                out.push_str(&"  ".repeat(list_depth.saturating_sub(1)));
                out.push_str(bullet_for_depth(list_depth));
            }
            Node::Text { text, style } => {
                write_styled(
                    &mut out,
                    text,
                    *style,
                    link_depth > 0,
                    heading_level,
                    quote_active,
                    theme,
                );
            }
            Node::InlineCode { text } => {
                // §39: the color alone marks the span — the literal backticks
                // are noise in a rendered document (the raw source keeps them).
                let _ = write!(out, "{}", text.as_str().with(theme.inline_code()));
            }
            Node::LinkStart { url } => {
                link_depth += 1;
                out.push_str("\u{1b}]8;;");
                out.push_str(url);
                out.push('\u{7}');
            }
            Node::LinkEnd => {
                link_depth = link_depth.saturating_sub(1);
                out.push_str("\u{1b}[0m\u{1b}]8;;\u{7}");
            }
            Node::Image { url } => {
                let _ = write!(out, "{}", format!("[image:{url}]").with(theme.link()));
            }
            Node::TaskMarker { done } => {
                let (glyph, color) = if *done {
                    (glyphs::DONE, theme.success())
                } else {
                    (glyphs::CANCELLED, theme.muted())
                };
                let _ = write!(out, "{} ", glyph.with(color));
            }
            Node::Html { text } => out.push_str(text),
            Node::StrikeStart => out.push_str("\x1b[9m"),
            Node::StrikeEnd => out.push_str("\x1b[29m"),
            Node::Rule => {
                // One muted horizontal line across the pseudo-width; the glyph
                // is the same `─` the table grid uses.
                let _ = writeln!(
                    out,
                    "{}",
                    glyphs::TBL_H.repeat(HR_WIDTH).with(theme.muted())
                );
            }
            Node::CodeBlock { language, code } => {
                if !language.is_empty() {
                    let _ = writeln!(
                        out,
                        "{}",
                        format!("{}{language}", glyphs::CODE_OPEN).with(theme.heading())
                    );
                }
                // Per-line highlighting through the theme's syntax roles; gaps
                // render in the terminal's own foreground.
                for line in code.lines() {
                    write_code_line_ansi(&mut out, line, language, theme);
                }
                if !language.is_empty() {
                    let _ = write!(out, "{}", glyphs::CODE_CLOSE.with(theme.heading()));
                }
                out.push_str("\n\n");
            }
            Node::Table { rows, alignments } => render_table(rows, alignments, theme, &mut out),
        }
    }
    out
}

// --- fenced-code highlighter -------------------------------------------------

/// Nested-list bullet ladder: each depth reads a different glyph so three
/// levels of indentation stay distinguishable at a glance. Depth 1 keeps the
/// central [`glyphs::BULLET`]; the deeper marks are its shrinking siblings.
#[must_use]
pub(crate) fn bullet_for_depth(depth: usize) -> &'static str {
    match depth {
        0 | 1 => glyphs::BULLET,
        2 => "◦ ",
        _ => "▪ ",
    }
}

/// Token kinds for the cheap highlighter, mapped one-to-one onto the theme's
/// `syntax_*` roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Kw,
    Str,
    Comment,
    Num,
    Type,
}

/// One styled run inside a single code line: byte range `[start, end)`.
/// Non-overlapping and ordered; the gaps between marks render in the
/// terminal's own foreground.
#[derive(Debug, PartialEq, Eq)]
struct Mark {
    start: usize,
    end: usize,
    kind: TokenKind,
}

const RUST_KW: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "false",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "static", "struct", "trait", "true", "type", "unsafe", "use", "where",
    "while", "Self",
];
const PYTHON_KW: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is",
    "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while",
    "with", "yield", "self",
];
const JS_KW: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "else",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "from",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "null",
    "return",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "yield",
];
const SHELL_KW: &[&str] = &[
    "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if", "in",
    "local", "return", "set", "then", "until", "while",
];
const JSON_KW: &[&str] = &["false", "null", "true"];

/// Keyword list and comment opener per fence label; an unknown language keeps
/// string/number highlighting (and types) but no comment opener.
fn language_profile(language: &str) -> (&'static [&'static str], Option<&'static str>) {
    match language.to_ascii_lowercase().as_str() {
        "rust" | "rs" => (RUST_KW, Some("//")),
        "python" | "py" => (PYTHON_KW, Some("#")),
        "javascript" | "js" | "typescript" | "ts" | "jsx" | "tsx" => (JS_KW, Some("//")),
        "bash" | "sh" | "shell" | "zsh" => (SHELL_KW, Some("#")),
        "toml" => (JSON_KW, Some("#")),
        "json" => (JSON_KW, None),
        _ => (&[], None),
    }
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The scanner itself: one line in, styled marks out. ASCII-only token
/// triggers keep slicing char-boundary safe (UTF-8 passes through as plain
/// runs); comments claim the rest of their line; strings honor `\\` escapes;
/// `Upper`-cased identifier heads go to the type role. Every mark ends within
/// the line, so a color can never bleed into the next row.
fn highlight_line(
    line: &str,
    kws: &'static [&'static str],
    comment: Option<&'static str>,
) -> Vec<Mark> {
    let bytes = line.as_bytes();
    let mut marks = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(opener) = comment {
            if line[i..].starts_with(opener) {
                marks.push(Mark {
                    start: i,
                    end: bytes.len(),
                    kind: TokenKind::Comment,
                });
                return marks;
            }
        }
        let quote = bytes[i];
        if quote == b'"' || quote == b'\'' {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                } else if bytes[j] == quote {
                    j += 1;
                    break;
                } else {
                    j += 1;
                }
            }
            let end = j.min(bytes.len());
            marks.push(Mark {
                start: i,
                end,
                kind: TokenKind::Str,
            });
            i = end;
        } else if bytes[i].is_ascii_digit() && (i == 0 || !is_word(bytes[i - 1])) {
            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
                j += 1;
            }
            marks.push(Mark {
                start: i,
                end: j,
                kind: TokenKind::Num,
            });
            i = j;
        } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let mut j = i;
            while j < bytes.len() && is_word(bytes[j]) {
                j += 1;
            }
            let word = &line[i..j];
            let kind = if kws.contains(&word) {
                Some(TokenKind::Kw)
            } else if word.chars().next().is_some_and(char::is_uppercase) {
                Some(TokenKind::Type)
            } else {
                None
            };
            if let Some(kind) = kind {
                marks.push(Mark {
                    start: i,
                    end: j,
                    kind,
                });
            }
            i = j;
        } else {
            i += 1;
        }
    }
    marks
}

/// ANSI rendering of one code line: plain gaps verbatim, marks wrapped in the
/// matching `syntax_*` color. Colors reset per styled run, so nothing leaks
/// past the line.
fn write_code_line_ansi(out: &mut String, line: &str, language: &str, theme: &ColorTheme) {
    let (kws, comment) = language_profile(language);
    let mut cursor = 0usize;
    for mark in highlight_line(line, kws, comment) {
        if mark.start > cursor {
            out.push_str(&line[cursor..mark.start]);
        }
        let color = match mark.kind {
            TokenKind::Kw => theme.syntax_kw(),
            TokenKind::Str => theme.syntax_str(),
            TokenKind::Comment => theme.syntax_comment(),
            TokenKind::Num => theme.syntax_num(),
            TokenKind::Type => theme.syntax_type(),
        };
        out.push_str(&line[mark.start..mark.end].with(color).to_string());
        cursor = mark.end;
    }
    out.push_str(&line[cursor..]);
    out.push('\n');
}

/// ratatui rendering of one code line as spans with the same roles.
fn code_line_spans(line: &str, language: &str, theme: &AppTheme) -> Vec<Span<'static>> {
    let (kws, comment) = language_profile(language);
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    for mark in highlight_line(line, kws, comment) {
        if mark.start > cursor {
            spans.push(Span::raw(line[cursor..mark.start].to_string()));
        }
        let color = match mark.kind {
            TokenKind::Kw => theme.syntax_kw(),
            TokenKind::Str => theme.syntax_str(),
            TokenKind::Comment => theme.syntax_comment(),
            TokenKind::Num => theme.syntax_num(),
            TokenKind::Type => theme.syntax_type(),
        };
        spans.push(Span::styled(
            line[mark.start..mark.end].to_string(),
            RtStyle::default().fg(color.ratatui()),
        ));
        cursor = mark.end;
    }
    if cursor < line.len() {
        spans.push(Span::raw(line[cursor..].to_string()));
    }
    spans
}

/// Append one text run to the ANSI buffer with its resolved styling. Priority
/// mirrors the historical renderer: an active link wins, then the heading role
/// (KI-006: title text shares the marker's bold heading style), then strong,
/// then emphasis, then the (sticky) quote color, then plain.
///
/// Writes straight into `out` rather than returning a `String`: the common case
/// is a plain run that needs no styling at all, and a returned `String` meant
/// allocating (and then copying) one per text run — the most frequent node in
/// any document.
fn write_styled(
    out: &mut String,
    text: &str,
    style: TextStyle,
    in_link: bool,
    heading_level: u8,
    quote_active: bool,
    theme: &ColorTheme,
) {
    if in_link {
        let _ = write!(out, "{}", text.underlined().with(theme.link()));
    } else if heading_level > 0 {
        // The document ladder, mirroring `RtProjector::heading_text_style`:
        // H1 underlines like a document header, H4+ italicizes, all bold in
        // the heading role (KI-006).
        if heading_level == 1 {
            let _ = write!(out, "{}", text.bold().underlined().with(theme.heading()));
        } else if heading_level >= 4 {
            let _ = write!(out, "{}", text.bold().italic().with(theme.heading()));
        } else {
            let _ = write!(out, "{}", text.bold().with(theme.heading()));
        }
    } else if style.strong && style.emphasis {
        // ***both*** composes: bold *and* italic (§39 — the old ladder took
        // the strong branch and the italic never showed).
        let _ = write!(out, "{}", text.bold().italic().with(theme.strong()));
    } else if style.strong {
        let _ = write!(out, "{}", text.bold().with(theme.strong()));
    } else if style.emphasis {
        let _ = write!(out, "{}", text.italic().with(theme.emphasis()));
    } else if quote_active {
        let _ = write!(out, "{}", text.with(theme.quote()));
    } else {
        out.push_str(text);
    }
}

/// Project the IR into ratatui [`Line`]s for the full-screen TUI transcript —
/// the second consumer of the one IR ([`project_ansi`] is the first), so both
/// terminal backends render the same document model through the same
/// [`AppTheme`] palette roles and cannot drift. Where the ANSI projector emits a
/// flat string, this emits one [`Line`] per row: an ANSI `\n` becomes a line
/// break, inline styles become [`Span`]s, and a fenced block becomes unstyled
/// rows (no syntax highlighting, matching [`project_ansi`]).
///
/// Heading *text* shares the `#`-marker's bold heading role (KI-006 upgrade:
/// the title itself is visually distinct, both backends land together). Run
/// once per flushed assistant
/// segment (never per frame): the transcript stores the owned `Line<'static>`
/// and each redraw re-borrows it, keeping the hot frame path allocation-free.
#[must_use]
pub fn project_ratatui(nodes: &[Node], theme: &AppTheme) -> Vec<Line<'static>> {
    let mut projector = RtProjector::new(*theme);
    for node in nodes {
        projector.emit(node);
    }
    projector.finish()
}

/// Line-accumulating state for [`project_ratatui`]. Mirrors the counters
/// [`project_ansi`] keeps (link/list depth, sticky quote) so both projectors
/// resolve styles identically.
struct RtProjector {
    theme: AppTheme,
    lines: Vec<Line<'static>>,
    cur: Vec<Span<'static>>,
    link_depth: usize,
    list_depth: usize,
    quote_active: bool,
    /// The current heading's level (0 = not inside one); the style ladder
    /// mirrors [`write_styled`] so both backends read as one document.
    heading_level: u8,
    /// Inside a `~~strike~~` span: enclosed runs gain the crossed-out
    /// modifier, composing with whatever else they carry.
    strike_depth: usize,
}

impl RtProjector {
    fn new(theme: AppTheme) -> Self {
        Self {
            theme,
            lines: Vec::new(),
            cur: Vec::new(),
            link_depth: 0,
            list_depth: 0,
            quote_active: false,
            heading_level: 0,
            strike_depth: 0,
        }
    }

    /// Finish the current row (an ANSI `\n`); an empty row is preserved so
    /// blank-line spacing matches the ANSI projector.
    fn newline(&mut self) {
        let spans = std::mem::take(&mut self.cur);
        self.lines.push(Line::from(spans));
    }

    /// Append a styled run to the current row, ignoring empty text so a stray
    /// zero-width marker never allocates a span.
    fn span(&mut self, text: impl Into<String>, style: RtStyle) {
        let text = text.into();
        if !text.is_empty() {
            self.cur.push(Span::styled(text, style));
        }
    }

    fn heading_style(&self) -> RtStyle {
        RtStyle::default().fg(self.theme.heading().ratatui())
    }
    fn quote_style(&self) -> RtStyle {
        RtStyle::default().fg(self.theme.quote().ratatui())
    }
    fn success_style(&self) -> RtStyle {
        RtStyle::default().fg(self.theme.success().ratatui())
    }
    fn muted_style(&self) -> RtStyle {
        RtStyle::default().fg(self.theme.muted().ratatui())
    }
    fn inline_code_style(&self) -> RtStyle {
        RtStyle::default().fg(self.theme.inline_code().ratatui())
    }
    fn link_style(&self) -> RtStyle {
        RtStyle::default()
            .fg(self.theme.link().ratatui())
            .add_modifier(Modifier::UNDERLINED)
    }

    /// The heading text style for `level` (the ladder's document look):
    /// H1 bold + underlined, H2–H3 bold, H4+ bold italic — all in the
    /// heading role.
    fn heading_text_style(&self, level: u8) -> RtStyle {
        self.heading_style()
            .add_modifier(Modifier::BOLD)
            .add_modifier(if level == 1 {
                Modifier::UNDERLINED
            } else if level >= 4 {
                Modifier::ITALIC
            } else {
                Modifier::empty()
            })
    }

    /// Resolve a text run's style with the same priority as [`write_styled`]:
    /// link > strong > emphasis > (sticky) quote > plain. A live strike
    /// composes the crossed-out modifier on top.
    fn text_style(&self, style: TextStyle) -> RtStyle {
        let mut resolved = if self.link_depth > 0 {
            self.link_style()
        } else if style.strong && style.emphasis {
            RtStyle::default()
                .fg(self.theme.strong().ratatui())
                .add_modifier(Modifier::BOLD | Modifier::ITALIC)
        } else if style.strong {
            RtStyle::default()
                .fg(self.theme.strong().ratatui())
                .add_modifier(Modifier::BOLD)
        } else if style.emphasis {
            RtStyle::default()
                .fg(self.theme.emphasis().ratatui())
                .add_modifier(Modifier::ITALIC)
        } else if self.quote_active {
            self.quote_style()
        } else {
            RtStyle::default()
        };
        if self.strike_depth > 0 {
            resolved = resolved.add_modifier(Modifier::CROSSED_OUT);
        }
        resolved
    }

    fn emit(&mut self, node: &Node) {
        match node {
            Node::HeadingStart { level } => {
                self.newline();
                self.heading_level = *level;
                if *level == 2 {
                    self.span(glyphs::HEADING_BAR, self.heading_style());
                }
            }
            Node::HeadingEnd => {
                self.heading_level = 0;
                self.newline();
                self.newline();
            }
            Node::ParagraphEnd => {
                self.newline();
                self.newline();
            }
            Node::ParagraphStart => {}
            Node::QuoteStart => {
                self.quote_active = true;
                self.span(glyphs::QUOTE_BAR, self.quote_style());
            }
            Node::QuoteEnd | Node::ItemEnd | Node::SoftBreak | Node::HardBreak => self.newline(),
            Node::ListStart => self.list_depth += 1,
            Node::ListEnd => {
                self.list_depth = self.list_depth.saturating_sub(1);
                self.newline();
            }
            Node::ItemStart => {
                let indent = "  ".repeat(self.list_depth.saturating_sub(1));
                self.span(
                    format!("{indent}{}", bullet_for_depth(self.list_depth)),
                    RtStyle::default(),
                );
            }
            Node::Text { text, style } => {
                // Heading text takes the level's ladder style, mirroring
                // `project_ansi`; an active link still wins.
                let resolved = if self.heading_level > 0 && self.link_depth == 0 {
                    self.heading_text_style(self.heading_level)
                } else {
                    self.text_style(*style)
                };
                self.span(text.clone(), resolved);
            }
            Node::InlineCode { text } => {
                // §39: color alone, no literal backticks (ANSI twin agrees).
                self.span(text.clone(), self.inline_code_style());
            }
            // ratatui `Span`s carry no OSC-8 target, so a link renders as its
            // underlined label (the URL is not shown as text, matching the ANSI
            // projector's visible output); depth still drives `text_style`.
            Node::LinkStart { .. } => self.link_depth += 1,
            Node::LinkEnd => self.link_depth = self.link_depth.saturating_sub(1),
            Node::Image { url } => {
                let styled = self.link_style();
                self.span(format!("[image:{url}]"), styled);
            }
            Node::TaskMarker { done } => {
                let (glyph, style) = if *done {
                    (glyphs::DONE, self.success_style())
                } else {
                    (glyphs::CANCELLED, self.muted_style())
                };
                self.span(format!("{glyph} "), style);
            }
            Node::Html { text } => {
                self.span(text.clone(), RtStyle::default());
            }
            Node::StrikeStart => self.strike_depth += 1,
            Node::StrikeEnd => self.strike_depth = self.strike_depth.saturating_sub(1),
            Node::Rule => {
                let muted = RtStyle::default().fg(self.theme.muted().ratatui());
                self.span(glyphs::TBL_H.repeat(HR_WIDTH), muted);
                self.newline();
            }
            Node::CodeBlock { language, code } => self.code_block(language, code),
            Node::Table { rows, alignments } => self.table(rows, alignments),
        }
    }

    fn code_block(&mut self, language: &str, code: &str) {
        if !language.is_empty() {
            let head = self.heading_style();
            self.span(format!("{}{language}", glyphs::CODE_OPEN), head);
        }
        if !self.cur.is_empty() {
            self.newline();
        }
        // Highlighted rows via the syntax roles; `lines()` (not
        // `LinesWithEndings`) so no trailing `\r` survives on a CRLF-encoded
        // block, and a trailing newline in `code` adds no phantom row.
        self.lines.extend(
            code.lines()
                .map(|line| Line::from(code_line_spans(line, language, &self.theme))),
        );
        if !language.is_empty() {
            let head = self.heading_style();
            self.span(glyphs::CODE_CLOSE, head);
            self.newline();
        }
        self.newline();
    }

    fn table(&mut self, rows: &[Vec<String>], alignments: &[Align]) {
        if !self.cur.is_empty() {
            self.newline();
        }
        self.lines
            .extend(render_table_ratatui(rows, alignments, &self.theme));
        self.newline();
    }

    /// Flush a dangling row, then drop trailing blank rows — the [`Line`]
    /// equivalent of the ANSI projector's `trim_end`.
    fn finish(mut self) -> Vec<Line<'static>> {
        if !self.cur.is_empty() {
            self.newline();
        }
        while self
            .lines
            .last()
            .is_some_and(|line| line.spans.iter().all(|span| span.content.trim().is_empty()))
        {
            self.lines.pop();
        }
        self.lines
    }
}

/// Split a column's free padding around its cell per the alignment. `None`
/// renders like `Left`, so legacy delimiter rows (`---`) keep the old look.
fn align_pad(pad: usize, align: Align) -> (usize, usize) {
    match align {
        Align::Right => (pad, 0),
        Align::Center => (pad / 2, pad - pad / 2),
        Align::None | Align::Left => (0, pad),
    }
}

/// Draw collected table rows as a light box grid of ratatui [`Line`]s — the
/// structural twin of [`render_table`], with the same CJK-aware column widths
/// and bolded header row.
fn render_table_ratatui(
    rows: &[Vec<String>],
    alignments: &[Align],
    theme: &AppTheme,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    if rows.is_empty() {
        return out;
    }
    let cols = rows.iter().map(std::vec::Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return out;
    }
    let mut widths = vec![0usize; cols];
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if index < cols {
                widths[index] = widths[index].max(cell.width());
            }
        }
    }
    let border = RtStyle::default().fg(theme.muted().ratatui());
    let head = RtStyle::default()
        .fg(theme.heading().ratatui())
        .add_modifier(Modifier::BOLD);
    let last = rows.len().saturating_sub(1);
    out.push(table_rule_ratatui(
        &widths,
        glyphs::TBL_TL,
        glyphs::TBL_TOP_T,
        glyphs::TBL_TR,
        border,
    ));
    for (index, row) in rows.iter().enumerate() {
        out.push(table_row_ratatui(
            row,
            &widths,
            alignments,
            index == 0,
            border,
            head,
        ));
        if index == 0 && last > 0 {
            out.push(table_rule_ratatui(
                &widths,
                glyphs::TBL_ML,
                glyphs::TBL_CROSS,
                glyphs::TBL_MR,
                border,
            ));
        }
    }
    out.push(table_rule_ratatui(
        &widths,
        glyphs::TBL_BL,
        glyphs::TBL_BOT_T,
        glyphs::TBL_BR,
        border,
    ));
    out
}

/// One horizontal rule of a ratatui table grid (`┌─┬─┐` / `├─┼─┤` / `└─┴─┘`).
fn table_rule_ratatui(
    widths: &[usize],
    left: &str,
    mid: &str,
    right: &str,
    style: RtStyle,
) -> Line<'static> {
    let mut line = String::from(left);
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            line.push_str(mid);
        }
        line.push_str(&glyphs::TBL_H.repeat(*width + 2));
    }
    line.push_str(right);
    Line::from(Span::styled(line, style))
}

/// One ratatui table row: each cell padded to its column width (per the
/// column's alignment) and wrapped in the vertical divider; header cells are
/// bolded in the heading color.
fn table_row_ratatui(
    cells: &[String],
    widths: &[usize],
    alignments: &[Align],
    header: bool,
    border: RtStyle,
    head: RtStyle,
) -> Line<'static> {
    let mut spans = vec![Span::styled(glyphs::TBL_V, border)];
    for (index, width) in widths.iter().enumerate() {
        let cell = cells.get(index).map_or("", String::as_str);
        let pad = width.saturating_sub(cell.width());
        let (left, right) = align_pad(pad, alignments.get(index).copied().unwrap_or_default());
        let body = if header { head } else { RtStyle::default() };
        spans.push(Span::styled(" ".repeat(left + 1), body));
        spans.push(Span::styled(cell.to_string(), body));
        spans.push(Span::styled(" ".repeat(right + 1), body));
        spans.push(Span::styled(glyphs::TBL_V, border));
    }
    Line::from(spans)
}

/// Draw collected table rows as a light box grid. Column widths are the max
/// display width (CJK-aware) of each cell plus one space of padding either side;
/// the first row is treated as the header and bolded. Cell padding follows the
/// column's delimiter-row alignment (`None` renders like `Left`).
fn render_table(rows: &[Vec<String>], alignments: &[Align], theme: &ColorTheme, out: &mut String) {
    if rows.is_empty() {
        return;
    }
    let cols = rows.iter().map(std::vec::Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    let mut widths = vec![0usize; cols];
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if index < cols {
                widths[index] = widths[index].max(cell.width());
            }
        }
    }
    let border = theme.muted();
    let head = theme.heading();
    let last = rows.len().saturating_sub(1);

    out.push('\n');
    out.push_str(&table_rule(
        &widths,
        glyphs::TBL_TL,
        glyphs::TBL_TOP_T,
        glyphs::TBL_TR,
        border,
    ));
    for (index, row) in rows.iter().enumerate() {
        out.push_str(&table_row(
            row,
            &widths,
            alignments,
            index == 0,
            border,
            head,
        ));
        if index == 0 && last > 0 {
            out.push_str(&table_rule(
                &widths,
                glyphs::TBL_ML,
                glyphs::TBL_CROSS,
                glyphs::TBL_MR,
                border,
            ));
        }
    }
    out.push_str(&table_rule(
        &widths,
        glyphs::TBL_BL,
        glyphs::TBL_BOT_T,
        glyphs::TBL_BR,
        border,
    ));
    out.push('\n');
}

/// One horizontal rule of a table grid (`┌─┬─┐` / `├─┼─┤` / `└─┴─┘`).
/// Each span is the column width plus two (one space of cell padding per side).
fn table_rule(widths: &[usize], left: &str, mid: &str, right: &str, color: Color) -> String {
    let mut line = String::new();
    line.push_str(&format!("{}", left.with(color)));
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            line.push_str(&format!("{}", mid.with(color)));
        }
        line.push_str(&format!("{}", glyphs::TBL_H.repeat(*width + 2).with(color)));
    }
    line.push_str(&format!("{}\n", right.with(color)));
    line
}

/// One table row: each cell padded to its column width (per the column's
/// alignment) and wrapped in the vertical divider. Header cells are bolded in
/// the heading color; padding is computed from the plain-text width so the ANSI
/// styling never shifts columns.
fn table_row(
    cells: &[String],
    widths: &[usize],
    alignments: &[Align],
    header: bool,
    border: Color,
    head: Color,
) -> String {
    let mut line = String::new();
    line.push_str(&format!("{}", glyphs::TBL_V.with(border)));
    for (index, width) in widths.iter().enumerate() {
        let cell = cells.get(index).map_or("", String::as_str);
        let pad = width.saturating_sub(cell.width());
        let (left, right) = align_pad(pad, alignments.get(index).copied().unwrap_or_default());
        let styled = format!("{}", cell.bold().with(head));
        let text = if header { &styled } else { cell };
        line.push_str(&" ".repeat(left + 1));
        line.push_str(text);
        line.push_str(&" ".repeat(right + 1));
        line.push_str(&format!("{}", glyphs::TBL_V.with(border)));
    }
    line.push('\n');
    line
}

#[cfg(test)]
mod tests {
    use super::{
        highlight_line, language_profile, parse, project_ansi, project_ratatui, Align, AppTheme,
        ColorTheme, Node, TextStyle, TokenKind, HR_WIDTH,
    };
    use crate::theme::glyphs;
    use crossterm::style::Stylize as _;
    use ratatui::style::Modifier;
    use ratatui::text::Line;
    use unicode_width::UnicodeWidthStr as _;

    /// The visible text of a projected row (spans concatenated), so tests assert
    /// layout without coupling to palette RGB.
    fn line_text(line: &Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// The IR keeps document order and collapses a fenced code block to one
    /// node carrying its language and raw body.
    #[test]
    fn parses_a_fenced_code_block_into_one_node() {
        let nodes = parse("```rust\nfn main() {}\n```");
        let code = nodes
            .iter()
            .find_map(|node| match node {
                Node::CodeBlock { language, code } => Some((language.clone(), code.clone())),
                _ => None,
            })
            .expect("a code block node");
        assert_eq!(code.0, "rust");
        assert!(code.1.contains("fn main()"));
    }

    /// Emphasis/strong are baked onto the text run at parse time; the link and
    /// quote context stay as markers for the projector.
    #[test]
    fn bakes_inline_styles_onto_text_runs() {
        let nodes = parse("**bold** and *italic*");
        let styles: Vec<TextStyle> = nodes
            .iter()
            .filter_map(|node| match node {
                Node::Text { style, .. } => Some(*style),
                _ => None,
            })
            .collect();
        assert!(styles.iter().any(|s| s.strong && !s.emphasis), "bold run");
        assert!(styles.iter().any(|s| s.emphasis && !s.strong), "italic run");
    }

    /// A table collapses to a single node of plain cell rows (header first),
    /// with inline code contributing only its text so width math stays right.
    #[test]
    fn collects_a_table_into_plain_rows() {
        let nodes = parse("| key | v |\n|-----|---|\n| `a` | 1 |\n");
        let rows = nodes
            .iter()
            .find_map(|node| match node {
                Node::Table { rows, .. } => Some(rows.clone()),
                _ => None,
            })
            .expect("a table node");
        assert_eq!(rows[0], vec!["key".to_string(), "v".to_string()]);
        // Inline code in a cell contributes bare text (no backticks).
        assert_eq!(rows[1], vec!["a".to_string(), "1".to_string()]);
    }

    /// The delimiter row's colons choose each column's alignment; a plain
    /// `---` column stays `None` (rendered like left).
    #[test]
    fn delimiter_colons_set_column_alignment() {
        let nodes = parse("| a | b | c |\n|:--|:-:|--:|\n| 1 | 2 | 3 |\n");
        let alignments = nodes
            .iter()
            .find_map(|node| match node {
                Node::Table { alignments, .. } => Some(alignments.clone()),
                _ => None,
            })
            .expect("a table node");
        assert_eq!(alignments, vec![Align::Left, Align::Center, Align::Right]);
    }

    /// Center/right cells pad per their alignment, and the CJK-width discipline
    /// holds while doing it: every row and rule measures the same display width.
    #[test]
    fn aligned_cells_pad_within_the_cjk_grid() {
        let markdown = "| 名称 | 数值 |\n|:-----|-----:|\n| ab | 1 |\n| 更长名称 | 42 |\n";
        // Column widths: 8 ("更长名称") and 4 ("数值"); each rule segment is
        // width + 2 (one padding cell per side).
        let expected = [
            "┌──────────┬──────┐",
            "│ 名称     │ 数值 │",
            "├──────────┼──────┤",
            "│ ab       │    1 │",
            "│ 更长名称 │   42 │",
            "└──────────┴──────┘",
        ];

        let lines = project_ratatui(&parse(markdown), &AppTheme::default());
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        let grid: Vec<&str> = texts
            .iter()
            .map(String::as_str)
            .filter(|text| {
                [
                    glyphs::TBL_TL,
                    glyphs::TBL_ML,
                    glyphs::TBL_BL,
                    glyphs::TBL_V,
                ]
                .iter()
                .any(|lead| text.starts_with(*lead))
            })
            .collect();
        assert_eq!(grid, expected, "ratatui grid: {texts:?}");

        // The right-aligned column pushes its short cell to the right edge.
        assert!(
            texts.iter().any(|text| text.contains("│    1 │")),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|text| text.contains("│   42 │")),
            "{texts:?}"
        );

        // The ANSI projector draws the same grid.
        let ansi = strip_ansi(&project_ansi(&parse(markdown), &ColorTheme::default()));
        for row in expected {
            assert!(ansi.contains(row), "ANSI projection is missing `{row}`");
        }

        let widths: Vec<usize> = texts.iter().map(|text| text.width()).collect();
        assert!(
            widths.windows(2).all(|pair| pair[0] == pair[1]),
            "every row must align with the rules: {texts:?} -> {widths:?}"
        );
    }

    /// A `\|` escape keeps a literal pipe inside its cell instead of splitting
    /// the row, so a cell can discuss the very syntax that draws the table.
    #[test]
    fn escaped_pipe_stays_inside_its_cell() {
        let nodes = parse("| a\\|b | c |\n|------|---|\n| 1 | 2 |\n");
        let rows = nodes
            .iter()
            .find_map(|node| match node {
                Node::Table { rows, .. } => Some(rows.clone()),
                _ => None,
            })
            .expect("a table node");
        assert_eq!(
            rows[0],
            vec!["a|b".to_string(), "c".to_string()],
            "the escaped pipe belongs to the first cell"
        );
    }

    /// `---`, `***` and `___` alone on a line all arrive as one rule node and
    /// project to a single full-width muted `─` line on both backends.
    #[test]
    fn thematic_breaks_render_as_a_full_width_rule() {
        let nodes = parse("---\n\n***\n\n___");
        assert_eq!(
            nodes
                .iter()
                .filter(|node| matches!(node, Node::Rule))
                .count(),
            3,
            "all three spellings are thematic breaks"
        );
        let rule: String = glyphs::TBL_H.repeat(HR_WIDTH);
        let ansi = strip_ansi(&project_ansi(&nodes, &ColorTheme::default()));
        assert!(
            ansi.lines().any(|line| line == rule),
            "ANSI projection draws a {HR_WIDTH}-cell rule"
        );
        let lines = project_ratatui(&nodes, &AppTheme::default());
        assert!(
            lines.iter().any(|line| line_text(line) == rule),
            "ratatui projection draws a {HR_WIDTH}-cell rule: {:?}",
            lines.iter().map(line_text).collect::<Vec<_>>()
        );
    }

    /// A link becomes an open/close marker pair wrapping its label text (the
    /// pair sits inside the enclosing paragraph, so locate it by position
    /// rather than assuming it opens the document).
    #[test]
    fn wraps_link_labels_in_markers() {
        let nodes = parse("[docs](https://example.com)");
        let open = nodes.iter().position(
            |node| matches!(node, Node::LinkStart { url } if url == "https://example.com"),
        );
        let close = nodes.iter().position(|node| matches!(node, Node::LinkEnd));
        let (Some(open), Some(close)) = (open, close) else {
            panic!("expected a LinkStart/LinkEnd pair");
        };
        assert!(open < close, "open marker precedes close");
        assert!(
            nodes[open + 1..close]
                .iter()
                .any(|node| matches!(node, Node::Text { text, .. } if text == "docs")),
            "label text sits between the markers"
        );
    }

    /// Code rows highlight through the theme's syntax roles: `fn` gets the
    /// keyword color, plain text stays verbatim, and every styled run resets so
    /// nothing leaks past the line (the old rollback failure mode).
    #[test]
    fn code_blocks_highlight_via_theme_roles() {
        let ansi = project_ansi(&parse("```rust\nfn main() {}\n```"), &ColorTheme::default());
        let body = ansi
            .lines()
            .find(|line| line.contains("main() {}"))
            .expect("the code body is rendered");
        // `fn` carries an escape sequence; plain text survives after it.
        assert!(
            body != "fn main() {}",
            "the keyword row is highlighted: {body}"
        );
        assert!(body.contains("main"), "plain text must survive: {body}");

        // The ratatui side: token spans with fg color, gap spans unstyled.
        let lines = project_ratatui(&parse("```rust\nfn main() {}\n```"), &AppTheme::default());
        let body = lines
            .iter()
            .find(|line| line_text(line).contains("fn main"))
            .expect("the code body is rendered");
        assert!(body.spans.len() > 1, "the row is split into token spans");
        assert!(
            body.spans
                .iter()
                .any(|span| span.style.fg.is_some() && span.content.contains("fn")),
            "the keyword span carries the syntax_kw color"
        );
        assert_eq!(line_text(body), "fn main() {}", "text content is verbatim");
    }

    /// A code block whose body is empty must not emit a phantom row: the
    /// trailing newline of a fenced block is not a source line.
    #[test]
    fn a_bare_fence_leaves_no_blank_code_row() {
        let lines = project_ratatui(&parse("```\n```"), &AppTheme::default());
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert!(
            texts.is_empty(),
            "an empty block renders nothing: {texts:?}"
        );
    }

    /// The scanner marks exactly the intended runs, and every mark ends within
    /// the line (the no-bleed invariant the old span coloring lacked).
    #[test]
    fn highlight_line_marks_the_intended_runs() {
        let (kws, comment) = language_profile("rust");
        let marks = highlight_line("let usage = TokenUsage::new(); // 定语", kws, comment);
        assert_eq!(marks[0].kind, TokenKind::Kw);
        assert_eq!(
            &"let usage = TokenUsage::new(); // 定语"[marks[0].start..marks[0].end],
            "let"
        );
        // The comment claims the rest of the line, CJK included, and ends at EOL.
        let last = marks.last().expect("comment mark present");
        assert_eq!(last.kind, TokenKind::Comment);
        assert_eq!(last.end, "let usage = TokenUsage::new(); // 定语".len());
        // Type head + string + number on one line, all ordered non-overlapping.
        let marks = highlight_line(r#"let s = "a\"b"; 42 + Width"#, kws, comment);
        let kinds: Vec<_> = marks.iter().map(|m| m.kind).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::Kw,
                TokenKind::Str,
                TokenKind::Num,
                TokenKind::Type
            ]
        );
        for pair in marks.windows(2) {
            assert!(pair[0].end <= pair[1].start, "marks must not overlap");
        }
        // Numbers only where they are not part of an identifier.
        let marks = highlight_line("v2", kws, comment);
        assert!(
            marks.is_empty(),
            "v2 is an identifier, not a number: {marks:?}"
        );
    }

    /// Drop CSI escapes, so a test can read the grid a terminal would show.
    fn strip_ansi(input: &str) -> String {
        let mut output = String::new();
        let mut chars = input.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\u{1b}' && chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                output.push(ch);
            }
        }
        output
    }

    /// Command flags must survive prose. `ENABLE_SMART_PUNCTUATION` (part of
    /// `Options::all()`) rewrote `--` to an en dash and `...` to an ellipsis, so
    /// an agent telling you to run `cargo build --release` published
    /// `–release`, which does not run. Code spans were never affected, which is
    /// why the defect hid in plain sentences.
    #[test]
    fn prose_keeps_ascii_punctuation() {
        let plain =
            |markdown: &str| strip_ansi(&project_ansi(&parse(markdown), &ColorTheme::default()));
        assert_eq!(
            plain("run cargo build --release").trim(),
            "run cargo build --release"
        );
        // `--`/`---`/`...` are the three substitutions the option made.
        assert_eq!(plain("a -- b --- c ... d").trim(), "a -- b --- c ... d");
    }

    /// The parser runs on the subset this renderer draws, so syntax outside it
    /// reaches the reader as literal text rather than being dropped or
    /// reinterpreted. Pins the families `Options::all()` used to enable —
    /// strikethrough graduated *into* the subset (§39), the rest stay out.
    #[test]
    fn syntax_outside_the_rendered_subset_stays_literal() {
        let plain =
            |markdown: &str| strip_ansi(&project_ansi(&parse(markdown), &ColorTheme::default()));
        assert_eq!(
            plain("~~gone~~").trim(),
            "gone",
            "strikethrough now renders"
        );
        assert_eq!(plain("[^1]").trim(), "[^1]", "footnotes");
        assert_eq!(plain("$x^2$").trim(), "$x^2$", "math");
        assert_eq!(
            plain("# Title {#id}").trim(),
            "Title {#id}",
            "heading attributes stay literal after the marker strip"
        );
        // Losing `$` to a bogus math span would be worse than showing it raw.
        assert_eq!(plain("costs $5 to $9").trim(), "costs $5 to $9");

        // What *is* in the subset still renders.
        assert_eq!(plain("- [ ] todo").trim(), "• ◌ todo", "task list");
        assert!(
            plain("| a | b |\n|---|---|\n| 1 | 2 |").contains(glyphs::TBL_TL),
            "tables"
        );
    }

    /// §39 fixes from the operator's screen review: `***both***` composes
    /// bold *and* italic (the v1 ladder swallowed the italic), and inline
    /// code renders in its color without the literal backticks.
    #[test]
    fn bold_italic_composes_and_inline_code_drops_backticks() {
        let theme = ColorTheme::default();
        let ansi = project_ansi(&parse("***both***"), &theme);
        let expected = format!("{}", "both".bold().italic().with(theme.strong()));
        assert!(ansi.contains(&expected), "bold+italic composes: {ansi}");

        let ansi = project_ansi(&parse("a `code` b"), &theme);
        assert!(!ansi.contains('`'), "no literal backticks: {ansi}");
        let expected = format!("{}", "code".with(theme.inline_code()));
        assert!(ansi.contains(&expected), "the span keeps its color: {ansi}");

        // ratatui mirror: BOLD|ITALIC together, and no backtick span.
        let lines = project_ratatui(&parse("***both***"), &AppTheme::default());
        assert!(lines.iter().any(|line| line.spans.iter().any(|span| span
            .style
            .add_modifier
            .contains(Modifier::BOLD | Modifier::ITALIC))));
        let lines = project_ratatui(&parse("a `code` b"), &AppTheme::default());
        assert!(!lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.content.contains('`'))));
    }

    /// A table projects to a light box grid: a top rule, the bolded header row,
    /// a mid rule, the body row, and a bottom rule. Both backends are asserted,
    /// since they must agree on the layout.
    #[test]
    fn projects_a_table_to_a_light_box_grid() {
        let markdown = "| key | value |\n|-----|-------|\n| a | 1 |\n";
        let expected = [
            "┌─────┬───────┐",
            "│ key │ value │",
            "├─────┼───────┤",
            "│ a   │ 1     │",
            "└─────┴───────┘",
        ];

        let lines = project_ratatui(&parse(markdown), &AppTheme::default());
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        let grid: Vec<&str> = texts
            .iter()
            .map(String::as_str)
            .filter(|text| {
                [
                    glyphs::TBL_TL,
                    glyphs::TBL_ML,
                    glyphs::TBL_BL,
                    glyphs::TBL_V,
                ]
                .iter()
                .any(|lead| text.starts_with(*lead))
            })
            .collect();
        assert_eq!(grid, expected, "ratatui grid: {texts:?}");

        // The header row is the only bolded one.
        let header = lines
            .iter()
            .find(|line| line_text(line).contains("key"))
            .expect("header row");
        assert!(
            header
                .spans
                .iter()
                .any(|span| span.style.add_modifier.contains(Modifier::BOLD)),
            "the header row is bolded"
        );

        // The ANSI projector draws the same five rows.
        let ansi = strip_ansi(&project_ansi(&parse(markdown), &ColorTheme::default()));
        for row in expected {
            assert!(ansi.contains(row), "ANSI projection is missing `{row}`");
        }
    }

    /// Column widths are measured in terminal cells, not `char`s: a CJK header
    /// is two glyphs but four cells, and getting that wrong makes every rule
    /// shorter than the rows it brackets. Asserting *equal display width across
    /// every row and rule* is what discriminates the two measurements — a
    /// char-count implementation produces an 11-cell rule above a 13-cell row.
    #[test]
    fn table_columns_are_measured_in_display_cells() {
        let markdown = "| 名称 | 值 |\n|------|----|\n| ab | 1 |\n";
        let lines = project_ratatui(&parse(markdown), &AppTheme::default());
        let texts: Vec<String> = lines.iter().map(line_text).collect();

        assert_eq!(texts[0], "┌──────┬────┐", "col 0 is 4 cells, col 1 is 2");
        assert_eq!(texts[1], "│ 名称 │ 值 │");
        assert_eq!(texts[3], "│ ab   │ 1  │");

        let widths: Vec<usize> = texts.iter().map(|text| text.width()).collect();
        assert!(
            widths.windows(2).all(|pair| pair[0] == pair[1]),
            "every row must align with the rules: {texts:?} -> {widths:?}"
        );
    }

    /// The ratatui projector mirrors the ANSI layout: a heading is a leading
    /// blank row then the title row (no `#` markers — the §39 document
    /// ladder), and the title span carries the bold heading role.
    #[test]
    fn projects_a_heading_to_ratatui_rows() {
        let nodes = parse("# Title");
        let lines = project_ratatui(&nodes, &AppTheme::default());
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert_eq!(texts, vec![String::new(), "Title".to_string()]);
        let title = &lines[1];
        assert!(
            title.spans.iter().any(|span| span
                .style
                .add_modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)),
            "the H1 title is bold and underlined: {:?}",
            title.spans
        );
    }

    /// The §39 ladder: each level reads differently — H1 underlined, H2
    /// behind the colored bar, H3 plain-bold, H4 bold italic — and none of
    /// them carries a literal `#` marker. Both backends asserted.
    #[test]
    fn heading_levels_form_a_visual_ladder() {
        let nodes = parse("# One\n\n## Two\n\n### Three\n\n#### Four");
        let ansi = strip_ansi(&project_ansi(&nodes, &ColorTheme::default()));
        for marker in ["# ", "## ", "### ", "#### "] {
            assert!(!ansi.contains(marker), "no literal markers: {ansi}");
        }
        assert!(ansi.contains("One") && ansi.contains("Two"), "{ansi}");

        let lines = project_ratatui(&parse("## Two"), &AppTheme::default());
        let bar_line = &lines[1];
        assert!(
            bar_line
                .spans
                .iter()
                .any(|span| span.content.starts_with(glyphs::HEADING_BAR)),
            "H2 sits behind the colored bar: {:?}",
            bar_line.spans
        );
        assert!(
            bar_line.spans.iter().any(|span| {
                span.content.contains("Two")
                    && span.style.add_modifier.contains(Modifier::BOLD)
                    && !span.style.add_modifier.contains(Modifier::UNDERLINED)
            }),
            "the H2 title is bold without the underline: {:?}",
            bar_line.spans
        );

        let h1 = project_ratatui(&parse("# One"), &AppTheme::default());
        assert!(h1[1].spans.iter().any(|span| span
            .style
            .add_modifier
            .contains(Modifier::BOLD | Modifier::UNDERLINED)));
        let h4 = project_ratatui(&parse("#### Four"), &AppTheme::default());
        assert!(h4[1].spans.iter().any(|span| span
            .style
            .add_modifier
            .contains(Modifier::BOLD | Modifier::ITALIC)));
    }

    /// KI-006: heading text itself takes the heading role — the title is
    /// visually distinct at a glance. Both backends land together.
    #[test]
    fn heading_text_carries_the_heading_role() {
        let nodes = parse("## Real Title");
        let ansi = project_ansi(&nodes, &ColorTheme::default());
        assert!(ansi.contains("Real Title"), "{ansi}");
        assert!(
            ansi.contains(glyphs::HEADING_BAR),
            "the H2 bar leads: {ansi}"
        );
        assert!(!ansi.contains("##"), "no literal markers: {ansi}");

        // The title shares the bold+heading sequence (the bar span matches too).
        let theme = ColorTheme::default();
        let title = format!("{}", "Real Title".bold().with(theme.heading()));
        assert!(ansi.contains(&title), "{ansi}");

        // ratatui mirror: the title span carries BOLD too.
        let lines = project_ratatui(&nodes, &AppTheme::default());
        let title_line = &lines[1];
        assert!(
            title_line.spans.iter().any(|span| {
                span.content.contains("Real Title")
                    && span.style.add_modifier.contains(Modifier::BOLD)
            }),
            "heading text must be bold: {:?}",
            title_line.spans
        );
    }

    /// KI-006 seam equivalence: rendering a document block-by-block (the
    /// streaming path's settled chunks, each ending on the blank line that
    /// split it) produces the same visible text as rendering the whole
    /// document once. The pre-fix renderer trimmed each chunk, gluing the
    /// next block onto the last line ("### 标题 3普通段落"). Comparison is on
    /// ANSI-stripped text so pure-color state (sticky quote) cannot mask or
    /// fake a layout seam.
    #[test]
    fn chunkwise_streaming_matches_whole_document_text() {
        let doc = "### 标题\n\n普通段落，含**粗体**。\n\n## 无序列表\n\n- 一级\n- 二级\n\n\
                   Another paragraph after the list.\n\n1. first\n2. second\n\nTail line.\n";
        let theme = ColorTheme::default();
        let plain = |markdown: &str| strip_ansi(&project_ansi(&parse(markdown), &theme));
        let whole = plain(doc);

        // Split exactly the way `settle_ready` does: every chunk keeps its
        // trailing blank line.
        let mut chunked = String::new();
        let mut rest = doc;
        while let Some(cut) = rest.find("\n\n") {
            let (chunk, remainder) = rest.split_at(cut + 2);
            chunked.push_str(&plain(chunk));
            rest = remainder;
        }
        chunked.push_str(&plain(rest));

        assert_eq!(
            chunked.trim(),
            whole.trim(),
            "block-wise streaming must be text-equivalent to one-shot rendering"
        );
    }

    /// A plain paragraph projects to a single row (no markdown noise), so the
    /// common assistant reply looks exactly as it did before markdown rendering.
    #[test]
    fn projects_plain_text_to_a_single_row() {
        let nodes = parse("Hello world");
        let lines = project_ratatui(&nodes, &AppTheme::default());
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert_eq!(texts, vec!["Hello world".to_string()]);
    }

    /// A tight list keeps its bullet glyph, one row per item.
    #[test]
    fn projects_a_list_with_bullets() {
        let nodes = parse("- a\n- b");
        let lines = project_ratatui(&nodes, &AppTheme::default());
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert_eq!(texts, vec!["• a".to_string(), "• b".to_string()]);
    }

    /// A fenced block is bracketed by the open mark (carrying its language) and
    /// the close mark, with the highlighted body between them.
    #[test]
    fn projects_a_fenced_code_block_with_fence_marks() {
        let nodes = parse("```rust\nfn main() {}\n```");
        let lines = project_ratatui(&nodes, &AppTheme::default());
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert!(
            texts.iter().any(|text| text.starts_with("╭─ rust")),
            "{texts:?}"
        );
        assert!(texts.iter().any(|text| text == "╰─"), "{texts:?}");
        assert!(
            texts.iter().any(|text| text.contains("fn main")),
            "{texts:?}"
        );
    }
}
