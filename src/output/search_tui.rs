use std::collections::BTreeSet;
use std::io::{self, Write};

use super::input::{InputEvent, InputReader, RawMode, terminal_size};
use super::printer::Printer;
use super::table::{display_cols, truncate_to_width};
use crate::backend::Package;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SearchPick {
    Install(Vec<String>),
    Info(String),
    Cancel,
}

fn viewport_window(total: usize, cursor: usize, max_visible: usize) -> (usize, usize) {
    if total <= max_visible {
        return (0, total);
    }
    let half = max_visible / 2;
    let start = cursor.saturating_sub(half).min(total - max_visible);
    (start, start + max_visible)
}

fn selected_package_names(
    packages: &[Package],
    selected: &BTreeSet<usize>,
    cursor: usize,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut names = Vec::new();
    if selected.is_empty() {
        if let Some(pkg) = packages.get(cursor) {
            names.push(pkg.name.clone());
        }
        return names;
    }
    for &idx in selected {
        if let Some(pkg) = packages.get(idx)
            && seen.insert(pkg.name.clone())
        {
            names.push(pkg.name.clone());
        }
    }
    names
}

struct SearchLine {
    plain: String,
    styled: String,
}

fn render_search_list(
    printer: &Printer,
    packages: &[Package],
    cursor: usize,
    selected: &BTreeSet<usize>,
    width: usize,
    max_visible: usize,
) -> Vec<SearchLine> {
    let (start, end) = viewport_window(packages.len(), cursor, max_visible);
    let mut lines = Vec::new();

    let header_plain = format!(
        "Select packages ({}/{} shown, {} selected):",
        end - start,
        packages.len(),
        selected.len()
    );
    lines.push(SearchLine {
        styled: printer.bold(&header_plain),
        plain: header_plain,
    });

    for (idx, pkg) in packages.iter().enumerate().take(end).skip(start) {
        let pointer = if idx == cursor {
            printer.pointer()
        } else {
            " "
        };
        let check = if selected.contains(&idx) {
            "[x]"
        } else {
            "[ ]"
        };
        let status = if pkg.is_installed() { "i" } else { " " };
        let summary = if pkg.summary.is_empty() {
            String::new()
        } else {
            format!(" — {}", pkg.summary)
        };
        let raw = format!(
            "{pointer} {check} [{status}] {} {}{summary}",
            pkg.name, pkg.version
        );
        let plain = truncate_to_width(&raw, width.saturating_sub(1).max(10), printer.unicode());
        let styled = if idx == cursor {
            printer.bold_cyan(&plain)
        } else if selected.contains(&idx) {
            printer.green(&plain)
        } else {
            plain.clone()
        };
        lines.push(SearchLine { plain, styled });
    }

    let controls = if printer.unicode() {
        format!(
            "↑/↓/j/k move {} Space toggle {} i info {} Enter install {} q cancel",
            printer.dot(),
            printer.dot(),
            printer.dot(),
            printer.dot()
        )
    } else {
        format!(
            "Up/Down/j/k move {} Space toggle {} i info {} Enter install {} q cancel",
            printer.dot(),
            printer.dot(),
            printer.dot(),
            printer.dot()
        )
    };
    lines.push(SearchLine {
        plain: format!("  {controls}"),
        styled: format!("  {}", printer.dim(&controls)),
    });
    lines
}

fn rendered_rows(lines: &[SearchLine], width: usize) -> usize {
    let width = width.max(1);
    lines
        .iter()
        .map(|line| {
            let cols = display_cols(&line.plain);
            if cols == 0 { 1 } else { cols.div_ceil(width) }
        })
        .sum()
}

pub(crate) fn pick_search_results(
    printer: &Printer,
    packages: &[Package],
) -> io::Result<SearchPick> {
    if packages.is_empty() {
        return Ok(SearchPick::Cancel);
    }
    let _raw = RawMode::enter()?;
    let mut reader = InputReader::new();
    let mut err = io::stderr();
    let mut cursor = 0usize;
    let mut selected = BTreeSet::new();

    let (width, height) = terminal_size();
    let max_visible = height.saturating_sub(6).max(5);
    let mut lines = render_search_list(printer, packages, cursor, &selected, width, max_visible);
    for line in &lines {
        writeln!(err, "{}", line.styled)?;
    }
    let mut rows = rendered_rows(&lines, width);
    err.flush()?;

    loop {
        match reader.next_event()? {
            InputEvent::Up => {
                cursor = (cursor + packages.len().saturating_sub(1)) % packages.len();
            }
            InputEvent::Down => {
                cursor = (cursor + 1) % packages.len();
            }
            InputEvent::Char(ch) => match ch.to_ascii_lowercase() {
                'q' => return Ok(SearchPick::Cancel),
                'j' => cursor = (cursor + 1) % packages.len(),
                'k' => cursor = (cursor + packages.len().saturating_sub(1)) % packages.len(),
                ' ' => {
                    if !selected.remove(&cursor) {
                        selected.insert(cursor);
                    }
                }
                'i' => {
                    if let Some(pkg) = packages.get(cursor) {
                        return Ok(SearchPick::Info(pkg.name.clone()));
                    }
                }
                _ => continue,
            },
            InputEvent::Enter => {
                let names = selected_package_names(packages, &selected, cursor);
                if names.is_empty() {
                    return Ok(SearchPick::Cancel);
                }
                return Ok(SearchPick::Install(names));
            }
            InputEvent::Interrupt => return Ok(SearchPick::Cancel),
            InputEvent::Resize => {}
            _ => continue,
        }

        if rows > 0 {
            write!(err, "\x1b[{rows}A")?;
        }
        write!(err, "\r\x1b[J")?;
        let (width, height) = terminal_size();
        let max_visible = height.saturating_sub(6).max(5);
        lines = render_search_list(printer, packages, cursor, &selected, width, max_visible);
        for line in &lines {
            writeln!(err, "{}", line.styled)?;
        }
        rows = rendered_rows(&lines, width);
        err.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_package(name: &str) -> Package {
        Package {
            name: name.to_string(),
            version: "1.0-1".to_string(),
            arch: "x86_64".to_string(),
            repo: "repo-oss".to_string(),
            summary: format!("Summary for {name}"),
            installed_version: None,
            kind: crate::backend::PackageKind::Package,
        }
    }

    #[test]
    fn computes_scrolling_viewport() {
        assert_eq!(viewport_window(3, 1, 10), (0, 3));
        assert_eq!(viewport_window(20, 0, 5), (0, 5));
        assert_eq!(viewport_window(20, 10, 5), (8, 13));
        assert_eq!(viewport_window(20, 19, 5), (15, 20));
    }

    #[test]
    fn renders_list_and_extracts_selected_names() {
        let printer = Printer::new(false, 0, false);
        let pkgs = vec![sample_package("ripgrep"), sample_package("fd")];
        let mut selected = BTreeSet::new();
        selected.insert(1);

        let lines = render_search_list(&printer, &pkgs, 0, &selected, 80, 10);
        assert_eq!(lines.len(), 4);
        assert!(lines[1].plain.contains("ripgrep"));
        assert!(lines[2].plain.contains("[x]"));
        assert_eq!(selected_package_names(&pkgs, &selected, 0), vec!["fd"]);
        assert_eq!(
            selected_package_names(&pkgs, &BTreeSet::new(), 0),
            vec!["ripgrep"]
        );
    }
}
