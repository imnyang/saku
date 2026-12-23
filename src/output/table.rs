use std::io::{self, BufWriter, Write};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::input::terminal_size;
use super::printer::Printer;

/// Table drawing style, matching libzypp's `TableLineStyle` values 0-11.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TableStyle(u8);

impl TableStyle {
    pub const fn from_u8(value: u8) -> Option<Self> {
        if value <= 11 { Some(Self(value)) } else { None }
    }

    pub const fn value(self) -> u8 {
        self.0
    }

    fn glyphs(self) -> TableGlyphs {
        match self.0 {
            0 => TableGlyphs::lines("|", "-", "+"),
            1 => TableGlyphs::lines("│", "─", "┼"),
            2 => TableGlyphs::lines("┃", "━", "╋"),
            3 => TableGlyphs::lines("║", "═", "╬"),
            4 => TableGlyphs::lines("┆", "┄", "┼"),
            5 => TableGlyphs::lines("┇", "┅", "┋"),
            6 => TableGlyphs::lines("│", "━", "┿"),
            7 => TableGlyphs::lines("│", "═", "╪"),
            8 => TableGlyphs::lines("┃", "─", "╂"),
            9 => TableGlyphs::lines("║", "─", "╫"),
            10 => TableGlyphs::lines(":", "-", "+"),
            11 => TableGlyphs::none(),
            _ => TableGlyphs::lines("|", "-", "+"),
        }
    }
}

impl std::str::FromStr for TableStyle {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let parsed = value.parse::<u64>().ok();
        match parsed {
            Some(number) if number <= 11 => Ok(Self(number as u8)),
            Some(number) => Err(format!(
                "Invalid table style {number}. Use an integer number from 0 to 11"
            )),
            None => Err(format!(
                "Invalid table style {value}. Use an integer number from 0 to 11"
            )),
        }
    }
}

pub fn parse_table_style(value: &str) -> std::result::Result<TableStyle, String> {
    value.parse()
}

#[derive(Debug, Clone, Copy)]
struct TableGlyphs {
    vertical: &'static str,
    horizontal: &'static str,
    cross: &'static str,
    none: bool,
}

impl TableGlyphs {
    const fn lines(vertical: &'static str, horizontal: &'static str, cross: &'static str) -> Self {
        Self {
            vertical,
            horizontal,
            cross,
            none: false,
        }
    }

    const fn none() -> Self {
        Self {
            vertical: "",
            horizontal: "",
            cross: "",
            none: true,
        }
    }
}

/// A table cell with an unstyled value (for width calculations) and its
/// rendered, optionally ANSI-styled representation.
#[derive(Debug, Clone)]
pub(super) struct Cell {
    pub plain: String,
    pub styled: String,
}

impl Cell {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            styled: text.clone(),
            plain: text,
        }
    }

    pub fn styled(plain: impl Into<String>, styled: impl Into<String>) -> Self {
        Self {
            plain: plain.into(),
            styled: styled.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Align {
    Left,
    Right,
}

pub(super) fn display_cols(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.width()
    }
}

pub(super) fn pad_to_width(text: &str, width: usize) -> String {
    let padding = width.saturating_sub(display_cols(text));
    format!("{text}{}", " ".repeat(padding))
}

/// Truncate a rendered (possibly ANSI-styled) string to a terminal width.
/// Escape sequences are preserved and do not count towards the width.
pub(super) fn truncate_to_width(text: &str, max_width: usize, unicode: bool) -> String {
    if visible_width(text) <= max_width {
        return text.to_string();
    }
    let ellipsis = if unicode { "…" } else { "..." };
    let ellipsis_width = display_cols(ellipsis);
    let budget = max_width.saturating_sub(ellipsis_width);
    let mut out = String::new();
    let mut width = 0usize;
    let mut chars = text.chars().peekable();
    let mut saw_ansi = false;
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            out.push(ch);
            out.push(chars.next().expect("peeked '['"));
            for next in chars.by_ref() {
                out.push(next);
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            saw_ansi = true;
            continue;
        }
        let char_width = if ch.is_ascii() {
            1
        } else {
            ch.width().unwrap_or(0)
        };
        if width + char_width > budget {
            break;
        }
        out.push(ch);
        width += char_width;
    }
    if max_width >= ellipsis_width {
        out.push_str(ellipsis);
    } else if unicode && max_width > 0 {
        out.push('…');
    } else {
        for _ in 0..max_width {
            out.push('.');
        }
    }
    if saw_ansi {
        out.push_str("\x1b[0m");
    }
    out
}

fn visible_width(text: &str) -> usize {
    let mut width = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        width += if ch.is_ascii() {
            1
        } else {
            ch.width().unwrap_or(0)
        };
    }
    width
}

impl Printer {
    /// Print a table using the configured `--table-style`.
    pub fn table(&self, headers: &[&str], rows: &[Vec<String>]) {
        if self.json || self.quiet || self.xml {
            return;
        }
        let header_cells: Vec<Cell> = headers
            .iter()
            .map(|header| Cell::styled(*header, self.bold(header)))
            .collect();
        let body: Vec<Vec<Cell>> = rows
            .iter()
            .map(|row| row.iter().cloned().map(Cell::new).collect())
            .collect();
        let aligns = auto_alignments(headers, rows);
        self.print_cells(&header_cells, &body, &aligns);
    }

    pub(super) fn print_table(&self, headers: &[&str], rows: &[Vec<String>]) {
        self.table(headers, rows);
    }

    pub(super) fn print_cells(&self, headers: &[Cell], rows: &[Vec<Cell>], aligns: &[Align]) {
        let style = self.table_style;
        let mut widths: Vec<usize> = headers
            .iter()
            .map(|header| display_cols(&header.plain))
            .collect();
        for row in rows {
            for (index, cell) in row.iter().enumerate() {
                if index < widths.len() {
                    widths[index] = widths[index].max(display_cols(&cell.plain));
                }
            }
        }

        let column_count = widths.len();
        let separator = if style.glyphs().none { 2 } else { 3 };
        if self.terminal && column_count > 1 {
            let (terminal_width, _) = terminal_size();
            let fixed: usize =
                widths[..column_count - 1].iter().sum::<usize>() + separator * (column_count - 1);
            let available = terminal_width.saturating_sub(fixed).max(1);
            if widths[column_count - 1] > available {
                widths[column_count - 1] = available;
            }
        }

        let stdout = io::stdout();
        let mut out = BufWriter::new(stdout.lock());
        let header_aligns: Vec<Align> = (0..column_count)
            .map(|index| aligns.get(index).copied().unwrap_or(Align::Left))
            .collect();
        let _ = write_styled_row(
            &mut out,
            headers,
            &widths,
            style,
            &header_aligns,
            self.unicode(),
        );
        let _ = write_rule(&mut out, &widths, style, self);
        for row in rows {
            let row_aligns: Vec<Align> = (0..column_count)
                .map(|index| aligns.get(index).copied().unwrap_or(Align::Left))
                .collect();
            let _ = write_styled_row(&mut out, row, &widths, style, &row_aligns, self.unicode());
        }
        let _ = out.flush();
    }
}

// Kept for focused table unit tests and any callers that render plain rows.
#[cfg(test)]
pub(super) fn write_table_row<W: Write>(
    out: &mut W,
    cells: &[&str],
    widths: &[usize],
    style: TableStyle,
) -> io::Result<()> {
    let cells: Vec<Cell> = cells.iter().map(|cell| Cell::new(*cell)).collect();
    let aligns = vec![Align::Left; cells.len()];
    write_styled_row(out, &cells, widths, style, &aligns, true)
}

#[cfg(test)]
pub(super) fn write_table_rule<W: Write>(
    out: &mut W,
    widths: &[usize],
    style: TableStyle,
) -> io::Result<()> {
    write_rule_with_widths(out, widths, style)
}

fn write_styled_row<W: Write>(
    out: &mut W,
    cells: &[Cell],
    widths: &[usize],
    style: TableStyle,
    aligns: &[Align],
    unicode: bool,
) -> io::Result<()> {
    let glyphs = style.glyphs();
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            if glyphs.none {
                out.write_all(b"  ")?;
            } else {
                out.write_all(b" ")?;
                out.write_all(glyphs.vertical.as_bytes())?;
                out.write_all(b" ")?;
            }
        }
        let width = widths.get(index).copied().unwrap_or(0);
        let plain = truncate_to_width(&cell.plain, width, unicode);
        let styled = if cell.styled == cell.plain {
            plain.clone()
        } else {
            truncate_to_width(&cell.styled, width, unicode)
        };
        let padding = width.saturating_sub(display_cols(&plain));
        let is_last = index + 1 == cells.len();
        if aligns.get(index).copied().unwrap_or(Align::Left) == Align::Right {
            out.write_all(&b" ".repeat(padding))?;
            out.write_all(styled.as_bytes())?;
        } else {
            out.write_all(styled.as_bytes())?;
            if !is_last {
                out.write_all(&b" ".repeat(padding))?;
            }
        }
    }
    out.write_all(b"\n")
}

fn write_rule<W: Write>(
    out: &mut W,
    widths: &[usize],
    style: TableStyle,
    printer: &Printer,
) -> io::Result<()> {
    let line = rule_string(widths, style);
    if line.is_empty() {
        return Ok(());
    }
    out.write_all(printer.dim(&line).as_bytes())?;
    out.write_all(b"\n")
}

#[cfg(test)]
fn write_rule_with_widths<W: Write>(
    out: &mut W,
    widths: &[usize],
    style: TableStyle,
) -> io::Result<()> {
    let line = rule_string(widths, style);
    if line.is_empty() {
        return Ok(());
    }
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")
}

fn rule_string(widths: &[usize], style: TableStyle) -> String {
    let glyphs = style.glyphs();
    if glyphs.none {
        return String::new();
    }
    let mut line = String::new();
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            line.push_str(glyphs.horizontal);
            line.push_str(glyphs.cross);
            line.push_str(glyphs.horizontal);
        }
        for _ in 0..*width {
            line.push_str(glyphs.horizontal);
        }
    }
    line
}

fn auto_alignments(headers: &[&str], rows: &[Vec<String>]) -> Vec<Align> {
    let mut aligns = Vec::with_capacity(headers.len());
    for (index, header) in headers.iter().enumerate() {
        if matches!(*header, "S" | "Code" | "Status" | "Arch") {
            aligns.push(Align::Left);
            continue;
        }
        let mut numeric = 0usize;
        let mut all_numeric = true;
        for row in rows {
            let cell = row.get(index).map(String::as_str).unwrap_or("").trim();
            if cell.is_empty() {
                continue;
            }
            numeric += 1;
            if cell.parse::<i64>().is_err() && cell.parse::<u64>().is_err() {
                all_numeric = false;
                break;
            }
        }
        aligns.push(if all_numeric && numeric > 0 {
            Align::Right
        } else {
            Align::Left
        });
    }
    aligns
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_cols_uses_terminal_width_of_unicode_text() {
        assert_eq!(display_cols("abc"), 3);
        assert_eq!(display_cols("한글"), 4);
        assert_eq!(display_cols("パッケージ"), 10);
        assert_eq!(display_cols("e\u{301}"), 1);
        assert_eq!(pad_to_width("한글", 6), "한글  ");
        assert_eq!(pad_to_width("abc", 3), "abc");
    }

    #[test]
    fn truncates_plain_and_styled_text_to_width() {
        assert_eq!(truncate_to_width("abcdef", 4, true), "abc…");
        assert_eq!(truncate_to_width("abcdef", 4, false), "a...");
        assert_eq!(truncate_to_width("한글abc", 4, true), "한…");
        assert_eq!(truncate_to_width("한글abc", 5, true), "한글…");
        assert_eq!(
            truncate_to_width("\x1b[36mabcdef\x1b[0m", 4, true),
            "\x1b[36mabc…\x1b[0m"
        );
        assert_eq!(visible_width("\x1b[36mabc\x1b[0m"), 3);
    }

    #[test]
    fn table_styles_parse_and_map_to_libzypp_glyphs() {
        assert_eq!("0".parse::<TableStyle>().unwrap(), TableStyle::default());
        for value in 0..=11 {
            assert!(format!("{value}").parse::<TableStyle>().is_ok());
        }
        for invalid in ["12", "99", "nope", "-1"] {
            assert!(invalid.parse::<TableStyle>().is_err(), "{invalid}");
        }
        assert_eq!(TableStyle::from_u8(1).unwrap().glyphs().vertical, "│");
        assert_eq!(TableStyle::from_u8(2).unwrap().glyphs().horizontal, "━");
        assert_eq!(TableStyle::from_u8(10).unwrap().glyphs().vertical, ":");
        let none = TableStyle::from_u8(11).unwrap().glyphs();
        assert!(none.none);
        assert_eq!(none.vertical, "");

        let mut row = Vec::new();
        write_table_row(
            &mut row,
            &["A", "B"],
            &[2, 3],
            TableStyle::from_u8(10).unwrap(),
        )
        .unwrap();
        assert_eq!(String::from_utf8(row).unwrap(), "A  : B\n");
        let mut rule = Vec::new();
        write_table_rule(&mut rule, &[2, 3], TableStyle::from_u8(10).unwrap()).unwrap();
        assert_eq!(String::from_utf8(rule).unwrap(), "---+----\n");
        let mut empty = Vec::new();
        write_table_rule(&mut empty, &[2, 3], TableStyle::from_u8(11).unwrap()).unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn numeric_columns_are_right_aligned() {
        let headers = ["PID", "User"];
        let rows = vec![vec!["12".to_string(), "root".to_string()]];
        assert_eq!(
            auto_alignments(&headers, &rows),
            [Align::Right, Align::Left]
        );
    }
}
