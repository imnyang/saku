use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::time::Instant;

use indicatif::{MultiProgress, ProgressBar};
use serde::Serialize;

use super::plan::InlinePlanState;
use super::table::TableStyle;
use super::transaction::{ProgressKind, RefreshView};
use crate::error::Result;
use crate::xmlout;

/// All user-facing output goes through this type.
///
/// JSON mode is kept strictly machine-readable: progress and diagnostics go to
/// stderr, and each command emits exactly one JSON document to stdout.
#[derive(Debug, Clone, Copy, Default)]
pub struct OutputOptions {
    pub quiet: bool,
    /// `Some(true)` forces colors (like `--color`), `Some(false)` disables
    /// them (`--no-color`), and `None` auto-detects a terminal.
    pub color: Option<bool>,
    pub terse: bool,
    pub no_abbrev: bool,
    pub xml: bool,
    pub table_style: Option<TableStyle>,
    pub prompt_ids: bool,
}

pub struct Printer {
    pub(super) json: bool,
    pub(super) xml: bool,
    pub(super) xml_fragments: RefCell<String>,
    pub(super) xml_finished: Cell<bool>,
    pub(super) verbose: u8,
    pub(super) details: bool,
    pub(super) quiet: bool,
    pub(super) terse: bool,
    pub(super) no_abbrev: bool,
    pub(super) table_style: TableStyle,
    pub(super) prompt_ids: bool,
    pub(super) terminal: bool,
    pub(super) color: bool,
    pub(super) progress: bool,
    pub(super) unicode: bool,
    pub(super) progress_bar: Option<ProgressBar>,
    pub(super) progress_kind: Option<ProgressKind>,
    pub(super) progress_position: u64,
    pub(super) active_downloads: Vec<String>,
    pub(super) finished_downloads: HashSet<String>,
    pub(super) download_multi: Option<MultiProgress>,
    pub(super) download_rows: Vec<(String, ProgressBar)>,
    pub(super) inline_plan: Option<InlinePlanState>,
    pub(super) commit_started: Option<Instant>,
    pub(super) commit_total: usize,
    pub(super) commit_action_current: usize,
    pub(super) commit_install_last: Option<(usize, String)>,
    pub(super) commit_install_started: Option<Instant>,
    pub(super) commit_remove_last: Option<(usize, String)>,
    pub(super) commit_remove_started: Option<Instant>,
    pub(super) refresh: Option<RefreshView>,
}

impl Printer {
    pub fn new(json: bool, verbose: u8, details: bool) -> Self {
        Self::with_options(json, verbose, details, OutputOptions::default())
    }

    pub fn with_options(json: bool, verbose: u8, details: bool, options: OutputOptions) -> Self {
        let xml = options.xml;
        let terminal = !json && !xml && io::stdout().is_terminal();
        let stderr_terminal = io::stderr().is_terminal();
        let term_dumb = std::env::var("TERM").is_ok_and(|term| term == "dumb");
        let unicode = locale_uses_utf8();
        let color = !json
            && !xml
            && !options.terse
            && match options.color {
                Some(value) => value,
                None => {
                    if term_dumb || std::env::var_os("NO_COLOR").is_some() || clicolor_disabled() {
                        false
                    } else if clicolor_force() {
                        true
                    } else {
                        terminal
                    }
                }
            };
        let progress =
            !json && !xml && !options.quiet && !options.terse && stderr_terminal && !term_dumb;
        let table_style = options.table_style.unwrap_or_else(|| {
            if terminal && unicode && !term_dumb {
                TableStyle::from_u8(1).expect("valid table style")
            } else {
                TableStyle::default()
            }
        });
        Self {
            json,
            xml,
            xml_fragments: RefCell::new(String::new()),
            xml_finished: Cell::new(false),
            verbose,
            details,
            quiet: options.quiet,
            terse: options.terse,
            no_abbrev: options.no_abbrev || options.terse,
            table_style,
            prompt_ids: options.prompt_ids,
            terminal,
            color,
            progress,
            unicode,
            progress_bar: None,
            progress_kind: None,
            progress_position: 0,
            active_downloads: Vec::new(),
            finished_downloads: HashSet::new(),
            download_multi: None,
            download_rows: Vec::new(),
            inline_plan: None,
            commit_started: None,
            commit_total: 0,
            commit_action_current: 0,
            commit_install_last: None,
            commit_install_started: None,
            commit_remove_last: None,
            commit_remove_started: None,
            refresh: None,
        }
    }

    pub fn quiet(&self) -> bool {
        self.quiet
    }

    pub fn json_mode(&self) -> bool {
        self.json
    }

    pub fn xml_mode(&self) -> bool {
        self.xml
    }

    pub(super) fn push_xml(&self, fragment: String) {
        if self.xml {
            self.xml_fragments.borrow_mut().push_str(&fragment);
        }
    }

    /// Append a structured XML message (only in XML mode).
    pub fn xml_message(&self, kind: &str, message: impl AsRef<str>) {
        if self.xml {
            self.push_xml(xmlout::message(kind, message.as_ref()));
        }
    }

    /// Finish the single `<stream>` XML document on stdout.
    pub fn finish_xml(&self) {
        if !self.xml || self.xml_finished.replace(true) {
            return;
        }
        let fragments = self.xml_fragments.borrow();
        let stdout = io::stdout();
        let mut out = BufWriter::with_capacity(64 * 1024, stdout.lock());
        let _ = out.write_all(b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<stream>\n");
        let _ = out.write_all(fragments.as_bytes());
        let _ = out.write_all(b"</stream>\n");
        let _ = out.flush();
    }

    pub fn xml_error(&self, message: &str) {
        if self.xml {
            self.push_xml(xmlout::message("error", message));
        }
    }

    pub fn xml_repo_export(&self, count: usize, path: &str) {
        if self.xml {
            self.push_xml(xmlout::repo_export(count, path));
        }
    }

    pub fn xml_download_result(&self, path: &str) {
        if self.xml {
            self.push_xml(xmlout::download_result(path));
        }
    }

    pub fn xml_patch_check(&self, needed: usize, security: usize) {
        if self.xml {
            self.push_xml(xmlout::patch_check(needed, security));
        }
    }

    pub fn xml_cleanlocks(&self, removed: usize) {
        if self.xml {
            self.push_xml(xmlout::cleanlocks(removed));
        }
    }

    pub fn xml_versioncmp(&self, version1: &str, version2: &str, result: &str) {
        if self.xml {
            self.push_xml(xmlout::versioncmp(version1, version2, result));
        }
    }

    pub fn xml_key_value(&self, tag: &str, value: &str) {
        if self.xml {
            self.push_xml(xmlout::key_value(tag, value));
        }
    }

    pub fn verbose(&self) -> u8 {
        self.verbose
    }

    pub fn emit_json<T: Serialize>(&self, value: &T) {
        let stdout = io::stdout();
        let mut out = BufWriter::with_capacity(64 * 1024, stdout.lock());
        if let Err(err) = serde_json::to_writer_pretty(&mut out, value) {
            eprintln!("saku: failed to serialize JSON output: {err}");
            return;
        }
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    }

    /// Write an already-serialized JSON document returned by the backend.
    pub fn emit_raw_json(&self, raw: &str) -> Result<()> {
        let stdout = io::stdout();
        let mut out = stdout.lock();
        out.write_all(raw.as_bytes())?;
        out.write_all(b"\n")?;
        out.flush()?;
        Ok(())
    }

    /// Human-readable status line (stderr, so it never pollutes `--json`).
    pub fn note(&self, message: impl AsRef<str>) {
        if self.quiet || self.xml {
            return;
        }
        eprintln!("{}", message.as_ref());
    }

    /// Print a normal human output line to stdout (unless quiet or JSON mode).
    pub fn line(&self, message: impl AsRef<str>) {
        if self.json || self.xml || self.quiet {
            return;
        }
        println!("{}", message.as_ref());
    }

    pub(super) fn paint(&self, code: &str, text: &str) -> String {
        self.paint_styled(self.color, code, text)
    }

    pub(super) fn paint_styled(&self, enabled: bool, code: &str, text: &str) -> String {
        if enabled && self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub(super) fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }

    pub(super) fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }

    pub(super) fn red(&self, text: &str) -> String {
        self.paint("31", text)
    }

    pub(super) fn green(&self, text: &str) -> String {
        self.paint("32", text)
    }

    pub(super) fn yellow(&self, text: &str) -> String {
        self.paint("33", text)
    }

    pub(super) fn bold_cyan(&self, text: &str) -> String {
        self.paint("1;36", text)
    }

    /// Whether output may use non-ASCII glyphs such as `✓`, `…` or `→`.
    pub(super) fn unicode(&self) -> bool {
        self.unicode
    }

    pub(super) fn ellipsis(&self) -> &'static str {
        if self.unicode { "…" } else { "..." }
    }

    pub(super) fn version_arrow(&self) -> &'static str {
        if self.unicode { "→" } else { "->" }
    }

    pub(super) fn dot(&self) -> &'static str {
        if self.unicode { "·" } else { "-" }
    }

    pub(super) fn pointer(&self) -> &'static str {
        if self.unicode { "❯" } else { ">" }
    }

    pub(super) fn success_marker(&self) -> &'static str {
        if self.unicode { "✓" } else { "ok" }
    }

    pub(super) fn failure_marker(&self) -> &'static str {
        if self.unicode { "✗" } else { "x" }
    }
}

/// Whether the active message locale asks for UTF-8 output.
pub(super) fn locale_uses_utf8() -> bool {
    let value = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    value.is_some_and(|value| locale_name_is_utf8(&value))
}

pub(super) fn locale_name_is_utf8(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("utf-8") || lower.contains("utf8")
}

fn clicolor_force() -> bool {
    std::env::var_os("CLICOLOR_FORCE").is_some_and(|value| !value.is_empty() && value != "0")
}

fn clicolor_disabled() -> bool {
    std::env::var_os("CLICOLOR").is_some_and(|value| value == "0")
}

impl Drop for Printer {
    fn drop(&mut self) {
        self.finish_xml();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_utf8_locale_names() {
        for name in ["en_US.UTF-8", "C.UTF-8", "de_DE.utf8", "ja_JP.UTF-8@euro"] {
            assert!(locale_name_is_utf8(name), "{name}");
        }
        for name in ["C", "POSIX", "en_US", "de_DE.ISO-8859-1"] {
            assert!(!locale_name_is_utf8(name), "{name}");
        }
    }
}
