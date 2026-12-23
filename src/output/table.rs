use std::io::{self, BufWriter, Write};

use unicode_width::UnicodeWidthStr;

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

impl Printer {
    /// Print a table using the configured `--table-style`.
    pub fn table(&self, headers: &[&str], rows: &[Vec<String>]) {
        if self.json || self.quiet || self.xml {
            return;
        }
        self.print_table(headers, rows);
    }

    pub(super) fn print_table(&self, headers: &[&str], rows: &[Vec<String>]) {
        print_table_with_style(self.table_style, headers, rows);
    }
}

fn print_table_with_style(style: TableStyle, headers: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = headers.iter().map(|header| display_cols(header)).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if index < widths.len() {
                widths[index] = widths[index].max(display_cols(cell));
            }
        }
    }

    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());
    let _ = write_table_row(&mut out, headers, &widths, style);
    let _ = write_table_rule(&mut out, &widths, style);
    for row in rows {
        let cells: Vec<&str> = row.iter().map(String::as_str).collect();
        let _ = write_table_row(&mut out, &cells, &widths, style);
    }
    let _ = out.flush();
}

pub(super) fn write_table_row<W: Write>(
    out: &mut W,
    cells: &[&str],
    widths: &[usize],
    style: TableStyle,
) -> io::Result<()> {
    const SPACES: &[u8] = b"                                                                ";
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
        if index + 1 == cells.len() {
            out.write_all(cell.trim_end().as_bytes())?;
        } else {
            out.write_all(cell.as_bytes())?;
            let mut padding = widths
                .get(index)
                .copied()
                .unwrap_or(0)
                .saturating_sub(display_cols(cell));
            while padding > 0 {
                let chunk = padding.min(SPACES.len());
                out.write_all(&SPACES[..chunk])?;
                padding -= chunk;
            }
        }
    }
    out.write_all(b"\n")
}

pub(super) fn write_table_rule<W: Write>(
    out: &mut W,
    widths: &[usize],
    style: TableStyle,
) -> io::Result<()> {
    let glyphs = style.glyphs();
    if glyphs.none {
        return Ok(());
    }
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            out.write_all(glyphs.horizontal.as_bytes())?;
            out.write_all(glyphs.cross.as_bytes())?;
            out.write_all(glyphs.horizontal.as_bytes())?;
        }
        for _ in 0..*width {
            out.write_all(glyphs.horizontal.as_bytes())?;
        }
    }
    out.write_all(b"\n")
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
}
