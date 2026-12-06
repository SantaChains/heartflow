use std::io::{self, Write};

use crossterm::cursor::{MoveToColumn, RestorePosition, SavePosition};
use crossterm::style::{Color, Print, ResetColor, SetForegroundColor};
use crossterm::terminal::{Clear, ClearType};
use crossterm::{execute, queue};

use crate::markdown;
use crate::mascot::Mascot;
use crate::theme::{glyphs, Theme as AppTheme};

/// Crossterm projection of the shared [`AppTheme`] palette, consumed by the line
/// renderer and [`Spinner`]. Colors are *derived*, never chosen here, so the
/// idle input editor (which reads [`AppTheme`] directly through ratatui) and
/// this streaming renderer stay in one color family. See [`crate::theme`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorTheme {
    heading: Color,
    emphasis: Color,
    strong: Color,
    inline_code: Color,
    link: Color,
    quote: Color,
    muted: Color,
    spinner_active: Color,
    success: Color,
    error: Color,
    syntax_kw: Color,
    syntax_str: Color,
    syntax_comment: Color,
    syntax_num: Color,
    syntax_type: Color,
}

impl ColorTheme {
    /// Project the canonical [`AppTheme`] palette into crossterm colors.
    #[must_use]
    pub fn from(theme: &AppTheme) -> Self {
        Self {
            heading: theme.heading().crossterm(),
            emphasis: theme.emphasis().crossterm(),
            strong: theme.strong().crossterm(),
            inline_code: theme.inline_code().crossterm(),
            link: theme.link().crossterm(),
            quote: theme.quote().crossterm(),
            muted: theme.muted().crossterm(),
            spinner_active: theme.accent().crossterm(),
            success: theme.success().crossterm(),
            error: theme.error().crossterm(),
            syntax_kw: theme.syntax_kw().crossterm(),
            syntax_str: theme.syntax_str().crossterm(),
            syntax_comment: theme.syntax_comment().crossterm(),
            syntax_num: theme.syntax_num().crossterm(),
            syntax_type: theme.syntax_type().crossterm(),
        }
    }

    /// Heading / code-fence accent.
    #[must_use]
    pub fn heading(&self) -> Color {
        self.heading
    }
    /// Italic emphasis color.
    #[must_use]
    pub fn emphasis(&self) -> Color {
        self.emphasis
    }
    /// Bold strong color.
    #[must_use]
    pub fn strong(&self) -> Color {
        self.strong
    }
    /// Inline-code color.
    #[must_use]
    pub fn inline_code(&self) -> Color {
        self.inline_code
    }
    /// Link / image color.
    #[must_use]
    pub fn link(&self) -> Color {
        self.link
    }
    /// Block-quote bar and quoted-text color.
    #[must_use]
    pub fn quote(&self) -> Color {
        self.quote
    }
    /// Dimmed foreground for secondary/live text (deltas, running markers).
    #[must_use]
    pub fn muted(&self) -> Color {
        self.muted
    }
    /// Success color (task-list done marks, pass verdicts).
    #[must_use]
    pub fn success(&self) -> Color {
        self.success
    }
    /// Failure color, the spinner's failed hue.
    #[must_use]
    pub fn error(&self) -> Color {
        self.error
    }
    /// Fenced-code keyword color.
    #[must_use]
    pub fn syntax_kw(&self) -> Color {
        self.syntax_kw
    }
    /// Fenced-code string-literal color.
    #[must_use]
    pub fn syntax_str(&self) -> Color {
        self.syntax_str
    }
    /// Fenced-code comment color.
    #[must_use]
    pub fn syntax_comment(&self) -> Color {
        self.syntax_comment
    }
    /// Fenced-code numeric-literal color.
    #[must_use]
    pub fn syntax_num(&self) -> Color {
        self.syntax_num
    }
    /// Fenced-code type-name color.
    #[must_use]
    pub fn syntax_type(&self) -> Color {
        self.syntax_type
    }
}

impl Default for ColorTheme {
    fn default() -> Self {
        Self::from(&AppTheme::current())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Spinner {
    frame_index: usize,
}

impl Spinner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tick(
        &mut self,
        label: &str,
        theme: &ColorTheme,
        out: &mut impl Write,
    ) -> io::Result<()> {
        // The mascot's busy "scanning" face replaces the plain braille dot: it
        // alternates each event, so a run of tool calls reads as the figure
        // working rather than a generic spinner. Advances per event (no timer).
        let frame = Mascot::busy_face(self.frame_index);
        self.frame_index += 1;
        queue!(
            out,
            SavePosition,
            MoveToColumn(0),
            Clear(ClearType::CurrentLine),
            SetForegroundColor(theme.spinner_active),
            Print(format!("{frame} {label}")),
            ResetColor,
            RestorePosition
        )?;
        out.flush()
    }

    pub fn finish(
        &mut self,
        label: &str,
        theme: &ColorTheme,
        out: &mut impl Write,
    ) -> io::Result<()> {
        self.frame_index = 0;
        execute!(
            out,
            MoveToColumn(0),
            Clear(ClearType::CurrentLine),
            SetForegroundColor(theme.success),
            Print(format!("{} {label}\n", glyphs::DONE)),
            ResetColor
        )?;
        out.flush()
    }

    pub fn fail(
        &mut self,
        label: &str,
        theme: &ColorTheme,
        out: &mut impl Write,
    ) -> io::Result<()> {
        self.frame_index = 0;
        execute!(
            out,
            MoveToColumn(0),
            Clear(ClearType::CurrentLine),
            SetForegroundColor(theme.error),
            Print(format!("{} {label}\n", glyphs::FAILED)),
            ResetColor
        )?;
        out.flush()
    }

    /// Clear the spinner line and print a neutral, non-alarming marker for a
    /// user-initiated interruption, so a Ctrl+C never looks like a failure.
    pub fn cancel(
        &mut self,
        label: &str,
        theme: &ColorTheme,
        out: &mut impl Write,
    ) -> io::Result<()> {
        self.frame_index = 0;
        execute!(
            out,
            MoveToColumn(0),
            Clear(ClearType::CurrentLine),
            SetForegroundColor(theme.muted),
            Print(format!("{} {label}\n", glyphs::CANCELLED)),
            ResetColor
        )?;
        out.flush()
    }
}

/// The blocking REPL's streaming renderer: a thin front over the shared
/// markdown IR ([`crate::markdown`]). It owns a snapshot of the palette
/// ([`ColorTheme`]); markdown is parsed once and projected to ANSI. There is no
/// second palette to keep in step — a code block is drawn in the terminal's own
/// foreground — so every color this renderer can emit comes from
/// [`AppTheme`].
#[derive(Debug, Default)]
pub struct TerminalRenderer {
    color_theme: ColorTheme,
}

impl TerminalRenderer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn color_theme(&self) -> &ColorTheme {
        &self.color_theme
    }

    /// Render markdown to crossterm ANSI. Parses into the shared thin IR then
    /// projects; trailing whitespace is trimmed so a streamed message does not
    /// push extra blank lines into the scroll region.
    #[must_use]
    pub fn render_markdown(&self, markdown: &str) -> String {
        let nodes = markdown::parse(markdown);
        markdown::project_ansi(&nodes, &self.color_theme)
            .trim_end()
            .to_string()
    }

    /// Render a settled streaming block (KI-006): the identical projection, but
    /// the trailing block separator survives. A settled chunk ends on a blank
    /// line by construction, so the next streamed chunk starts on a fresh line
    /// instead of gluing onto this one ("### 标题 3普通段落" class of seam);
    /// whole-document rendering and `MessageStop` tails keep the trimmed
    /// [`Self::render_markdown`].
    #[must_use]
    pub fn render_markdown_settled(&self, markdown: &str) -> String {
        let nodes = markdown::parse(markdown);
        markdown::project_ansi(&nodes, &self.color_theme)
    }
}

#[cfg(test)]
mod tests {
    use super::{Spinner, TerminalRenderer};

    fn strip_ansi(input: &str) -> String {
        let mut output = String::new();
        let mut chars = input.chars().peekable();

        while let Some(ch) = chars.next() {
            if ch == '\u{1b}' {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for next in chars.by_ref() {
                        if next.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
            } else {
                output.push(ch);
            }
        }

        output
    }

    #[test]
    fn renders_markdown_with_styling_and_lists() {
        let terminal_renderer = TerminalRenderer::new();
        let markdown_output = terminal_renderer
            .render_markdown("# Heading\n\nThis is **bold** and *italic*.\n\n- item\n\n`code`");

        assert!(markdown_output.contains("Heading"));
        assert!(markdown_output.contains("• item"));
        assert!(markdown_output.contains("code"));
        assert!(markdown_output.contains('\u{1b}'));
    }

    /// A fenced block keeps its frame and language label, and the body is
    /// highlighted through the theme's syntax roles (keyword runs carry the
    /// `syntax_kw` hue; plain gaps stay on the terminal's own foreground, so a
    /// light color scheme still reads correctly).
    #[test]
    fn code_block_bodies_highlight_via_theme_roles() {
        let terminal_renderer = TerminalRenderer::new();
        let markdown_output =
            terminal_renderer.render_markdown("```rust\nfn hi() { println!(\"hi\"); }\n```");
        let plain_text = strip_ansi(&markdown_output);

        // Structure survives: the frame and its language label.
        assert!(plain_text.contains("╭─ rust"), "{plain_text}");
        assert!(plain_text.contains("╰─"), "{plain_text}");

        // The body row is token-split (`fn` carries an escape), but its visible
        // text is reproduced verbatim.
        let body = markdown_output
            .lines()
            .find(|line| line.contains("hi() {"))
            .expect("the code body is rendered");
        assert_ne!(body, "fn hi() { println!(\"hi\"); }");
        assert_eq!(strip_ansi(body), "fn hi() { println!(\"hi\"); }");

        // The rest of the document is still theme-colored.
        assert!(markdown_output.contains('\u{1b}'));
    }

    #[test]
    fn spinner_advances_frames() {
        let terminal_renderer = TerminalRenderer::new();
        let mut spinner = Spinner::new();
        let mut out = Vec::new();
        spinner
            .tick("Working", terminal_renderer.color_theme(), &mut out)
            .expect("tick succeeds");
        spinner
            .tick("Working", terminal_renderer.color_theme(), &mut out)
            .expect("tick succeeds");

        let output = String::from_utf8_lossy(&out);
        assert!(output.contains("Working"));
    }

    #[test]
    fn renders_markdown_table_as_an_aligned_grid() {
        let renderer = TerminalRenderer::new();
        let out = renderer.render_markdown("| key | v |\n|-----|---|\n| alpha | 1 |\n| β | 22 |\n");
        let plain = strip_ansi(&out);
        // A full box grid is drawn.
        assert!(plain.contains('┌') && plain.contains('┬') && plain.contains('┐'));
        assert!(plain.contains('├') && plain.contains('┼') && plain.contains('┤'));
        assert!(plain.contains('└') && plain.contains('┴') && plain.contains('┘'));
        // Header and body cells survive.
        assert!(plain.contains("key") && plain.contains("alpha") && plain.contains("22"));
        // Columns align: every grid line has the same visible width (the CJK
        // `β` cell is one column wide, so padding must account for it).
        let grid_lines: Vec<usize> = plain
            .lines()
            .filter(|line| line.contains('│') || line.contains('─'))
            .map(unicode_width::UnicodeWidthStr::width)
            .collect();
        assert!(
            grid_lines.windows(2).all(|w| w[0] == w[1]),
            "ragged grid: {grid_lines:?}"
        );
    }

    #[test]
    fn renders_link_as_an_osc8_hyperlink() {
        let renderer = TerminalRenderer::new();
        let out = renderer.render_markdown("see [the docs](https://example.com/x) now");
        // OSC-8 open carries the URL; the label is the visible text; OSC-8 close
        // terminates the link.
        assert!(
            out.contains("\u{1b}]8;;https://example.com/x\u{7}"),
            "missing OSC-8 open: {out:?}"
        );
        assert!(out.contains("the docs"), "label text is shown");
        assert!(out.contains("\u{1b}]8;;\u{7}"), "missing OSC-8 close");
        // The bare URL is no longer dumped as visible `[url]` text.
        assert!(!strip_ansi(&out).contains("[https://example.com/x]"));
    }

    // Plain-text goldens: these lock the newline/spacing layout the streaming
    // renderer has always produced, so the IR refactor cannot silently shift the
    // scroll-region output. Values are traced from the block/inline boundaries
    // (heading open emits a leading newline and its close a blank line, a list
    // item ends with one newline and the list another, a soft break is one
    // newline, a quote bar prefixes the quoted run).
    #[test]
    fn heading_layout_is_preserved() {
        let renderer = TerminalRenderer::new();
        // §39 document ladder: no literal `#` markers; the H2 bar is the only
        // prefix. Layout (leading blank row, blank line between levels) is
        // unchanged.
        assert_eq!(strip_ansi(&renderer.render_markdown("# Title")), "\nTitle");
        assert_eq!(
            strip_ansi(&renderer.render_markdown("# H1\n\n## H2")),
            "\nH1\n\n\n\u{258c} H2"
        );
    }

    #[test]
    fn tight_list_layout_is_preserved() {
        let renderer = TerminalRenderer::new();
        assert_eq!(
            strip_ansi(&renderer.render_markdown("- a\n- b")),
            "• a\n• b"
        );
    }

    #[test]
    fn soft_break_becomes_a_single_newline() {
        let renderer = TerminalRenderer::new();
        assert_eq!(
            strip_ansi(&renderer.render_markdown("line one\nline two")),
            "line one\nline two"
        );
    }

    #[test]
    fn blockquote_prefixes_the_bar_and_keeps_spacing() {
        let renderer = TerminalRenderer::new();
        assert_eq!(
            strip_ansi(&renderer.render_markdown("> quoted\n\nafter")),
            "│ quoted\n\n\nafter"
        );
    }
}
