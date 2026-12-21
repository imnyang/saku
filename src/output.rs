use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::io::{self, BufWriter, IsTerminal, Write};
use std::time::{Duration, Instant};

use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use serde::{Deserialize, Serialize};
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::backend::{
    CleanReport, CommitReport, Event, EventSink, KeyTrust, LicenseAgreement, LicensePackage,
    Package, PackageKind, PackageLicense, Patch, PlanAction, PlanActionKind, ProcessFile,
    ProcessInfo, RefreshReport, Repo, RepoRefresh, ResolverProblem, Service, SigningKey,
    TransactionPlan,
};
use crate::error::{Error, Result};
use crate::xmlout;

const ACTION_PREVIEW_LIMIT: usize = 12;

/// zypper's prompt identifiers (`PROMPT_*` in `output/prompt.h`).
///
/// These are the names and numbers printed by `zypper --promptids` and used
/// in machine-readable prompt output.
pub const PROMPT_IDS: &[(&str, u8)] = &[
    ("PROMPT_YN_INST_REMOVE_CONTINUE", 0),
    ("PROMPT_DEP_RESOLVE", 1),
    ("PROMPT_AUTH_USERNAME", 2),
    ("PROMPT_AUTH_PASSWORD", 3),
    ("PROMPT_ARI_RPM_DOWNLOAD_PROBLEM", 4),
    ("PROMPT_ARI_REPO_PROBLEM", 5),
    ("PROMPT_ARI_RPM_REMOVE_PROBLEM", 6),
    ("PROMPT_ARI_RPM_INSTALL_PROBLEM", 7),
    ("PROMPT_ARI_MEDIA_PROBLEM", 8),
    ("PROMPT_YN_MEDIA_CHANGE", 9),
    ("PROMPT_YN_LICENSE_AGREE", 10),
    ("PROMPT_YN_GPG_UNSIGNED_FILE_ACCEPT", 11),
    ("PROMPT_YN_GPG_UNKNOWN_KEY_ACCEPT", 13),
    ("PROMPT_YN_GPG_KEY_TRUST", 14),
    ("PROMPT_YN_GPG_CHECK_FAILED_IGNORE", 15),
    ("PROMPT_GPG_NO_DIGEST_ACCEPT", 16),
    ("PROMPT_GPG_UNKNOWN_DIGEST_ACCEPT", 17),
    ("PROMPT_GPG_WRONG_DIGEST_ACCEPT", 18),
    ("PROMPT_YN_REMOVE_LOCK", 19),
    ("PROMPT_PATCH_MESSAGE_CONTINUE", 20),
    ("PROMPT_ARI_PATCH_SCRIPT_PROBLEM", 21),
    ("PROMPT_MEDIA_EJECT", 22),
    ("PROMPT_PACKAGEKIT_QUIT", 23),
    ("PROMPT_YN_CONTINUE_ON_FILECONFLICT", 24),
    ("PROMPT_YN_RUN_SEARCH_PACKAGES", 25),
];

pub const PROMPT_INST_REMOVE_CONTINUE: &str = "PROMPT_YN_INST_REMOVE_CONTINUE";
pub const PROMPT_DEP_RESOLVE: &str = "PROMPT_DEP_RESOLVE";
pub const PROMPT_LICENSE_AGREE: &str = "PROMPT_YN_LICENSE_AGREE";
pub const PROMPT_GPG_KEY_TRUST: &str = "PROMPT_YN_GPG_KEY_TRUST";

/// Print the same `PROMPT_NAME=id` listing as `zypper --promptids`.
pub fn print_prompt_ids() {
    for (name, id) in PROMPT_IDS {
        println!("{name}={id}");
    }
}

fn prompt_id(name: &str) -> u8 {
    PROMPT_IDS
        .iter()
        .find_map(|(candidate, id)| (*candidate == name).then_some(*id))
        .expect("known prompt id")
}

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
    json: bool,
    xml: bool,
    xml_fragments: RefCell<String>,
    xml_finished: Cell<bool>,
    verbose: u8,
    details: bool,
    quiet: bool,
    terse: bool,
    no_abbrev: bool,
    table_style: TableStyle,
    prompt_ids: bool,
    terminal: bool,
    color: bool,
    progress_bar: Option<ProgressBar>,
    progress_kind: Option<ProgressKind>,
    progress_position: u64,
    active_downloads: Vec<String>,
    download_multi: Option<MultiProgress>,
    download_rows: Vec<(String, ProgressBar)>,
    inline_plan: Option<InlinePlanState>,
    commit_started: Option<Instant>,
    refresh: Option<RefreshView>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProgressKind {
    Download,
    Install,
    Remove,
    Refresh,
}

/// State of a running refresh.
struct RefreshView {
    started: Instant,
    pending: Vec<String>,
    total: usize,
    alias_width: usize,
    downloaded: Option<(u64, u64)>,
}

impl RefreshView {
    /// What is still being worked on, for the status line.
    fn message(&self) -> String {
        const SHOWN: usize = 2;
        let mut names = self.pending.iter().take(SHOWN).cloned().collect::<Vec<_>>();
        if self.pending.len() > SHOWN {
            names.push(format!("+{}", self.pending.len() - SHOWN));
        }
        let mut message = names.join(", ");
        if let Some((received, total)) = self.downloaded
            && received < total
        {
            message.push_str(&format!(
                " · {} / {}",
                human_bytes(received),
                human_bytes(total)
            ));
        }
        message
    }
}

struct PlanGroup<'a> {
    title: &'static str,
    actions: Vec<&'a PlanAction>,
    limit: usize,
    show_repo: bool,
}

struct InlinePlanState {
    show_all: Vec<bool>,
}

struct PlanLine {
    styled: String,
    plain: String,
    click_group: Option<usize>,
}

/// Borrowed view of a package list returned by the backend as JSON. Avoids
/// allocating a `String` per field for large result sets.
#[derive(Deserialize)]
struct PackagesDoc<'a> {
    #[serde(borrow)]
    packages: Vec<PackageView<'a>>,
}

#[derive(Deserialize)]
struct PackageView<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(borrow)]
    version: Cow<'a, str>,
    #[serde(borrow)]
    installed_version: Option<Cow<'a, str>>,
    #[serde(borrow)]
    arch: Cow<'a, str>,
    #[serde(borrow)]
    repo: Cow<'a, str>,
    #[serde(borrow)]
    summary: Cow<'a, str>,
    #[serde(default)]
    kind: PackageKind,
}

impl PackageView<'_> {
    fn to_package(&self) -> Package {
        Package {
            name: self.name.to_string(),
            version: self.version.to_string(),
            installed_version: self.installed_version.as_ref().map(ToString::to_string),
            arch: self.arch.to_string(),
            repo: self.repo.to_string(),
            summary: self.summary.to_string(),
            kind: self.kind,
        }
    }
}

struct PackageRow<'a> {
    installed: bool,
    name: &'a str,
    version: &'a str,
    arch: &'a str,
    repo: &'a str,
    summary: &'a str,
}

struct UpdateRow<'a> {
    installed: bool,
    repo: &'a str,
    name: &'a str,
    current: &'a str,
    available: &'a str,
    arch: &'a str,
}

#[derive(Serialize)]
struct PackagesOut<'a> {
    packages: &'a [Package],
}

#[derive(Serialize)]
struct PatchesOut<'a> {
    patches: &'a [Patch],
}

#[derive(Serialize)]
struct ReposOut<'a> {
    repos: &'a [Repo],
}

#[derive(Serialize)]
struct LocksOut<'a> {
    locks: &'a [String],
}

#[derive(Serialize)]
struct RefreshOut<'a> {
    refresh: &'a RefreshReport,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocaleRow {
    pub code: String,
    pub requested: bool,
    pub packages: Vec<String>,
}

impl PlanLine {
    fn plain(styled: String, plain: String) -> Self {
        Self {
            styled,
            plain,
            click_group: None,
        }
    }

    fn clickable(styled: String, plain: String, group: usize) -> Self {
        Self {
            styled,
            plain,
            click_group: Some(group),
        }
    }

    fn blank() -> Self {
        Self::plain(String::new(), String::new())
    }

    fn rows(&self, width: usize) -> usize {
        let width = width.max(1);
        let chars = display_cols(&self.plain);
        if chars == 0 { 1 } else { chars.div_ceil(width) }
    }
}

fn display_cols(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.width()
    }
}

fn pad_to_width(text: &str, width: usize) -> String {
    let padding = width.saturating_sub(display_cols(text));
    format!("{text}{}", " ".repeat(padding))
}

impl Printer {
    pub fn new(json: bool, verbose: u8, details: bool) -> Self {
        Self::with_options(json, verbose, details, OutputOptions::default())
    }

    pub fn with_options(json: bool, verbose: u8, details: bool, options: OutputOptions) -> Self {
        let xml = options.xml;
        let terminal = !json && !xml && io::stdout().is_terminal();
        let color = !json
            && !xml
            && !options.terse
            && match options.color {
                Some(value) => value,
                None => terminal && std::env::var_os("NO_COLOR").is_none(),
            };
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
            table_style: options.table_style.unwrap_or_default(),
            prompt_ids: options.prompt_ids,
            terminal,
            color,
            progress_bar: None,
            progress_kind: None,
            progress_position: 0,
            active_downloads: Vec::new(),
            download_multi: None,
            download_rows: Vec::new(),
            inline_plan: None,
            commit_started: None,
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

    fn push_xml(&self, fragment: String) {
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

    /// Print a table using the configured `--table-style`.
    pub fn table(&self, headers: &[&str], rows: &[Vec<String>]) {
        if self.json || self.quiet {
            return;
        }
        self.print_table(headers, rows);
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

    pub fn repos(&self, repos: &[Repo]) {
        if self.xml {
            self.push_xml(xmlout::repos(repos));
            return;
        }
        if self.json {
            self.emit_json(&ReposOut { repos });
            return;
        }
        if self.quiet {
            return;
        }
        if self.terse {
            for repo in repos {
                println!(
                    "{}|{}|{}|{}|{}",
                    repo.alias,
                    yes_no(repo.enabled),
                    yes_no(repo.gpg_check),
                    repo.priority,
                    repo.url
                );
            }
            return;
        }

        let headers = ["Alias", "Enabled", "GPG", "Priority", "URL"];
        let rows: Vec<Vec<String>> = repos
            .iter()
            .map(|repo| {
                vec![
                    repo.alias.clone(),
                    yes_no(repo.enabled),
                    yes_no(repo.gpg_check),
                    repo.priority.to_string(),
                    repo.url.clone(),
                ]
            })
            .collect();
        self.print_table(&headers, &rows);
    }

    pub fn packages(&self, packages: &[Package]) {
        if self.xml {
            self.push_xml(xmlout::search_result(packages));
            return;
        }
        if self.json {
            self.emit_json(&PackagesOut { packages });
            return;
        }
        if self.quiet {
            return;
        }

        let rows: Vec<PackageRow<'_>> = packages
            .iter()
            .map(|package| PackageRow {
                installed: package.is_installed(),
                name: &package.name,
                version: &package.version,
                arch: &package.arch,
                repo: &package.repo,
                summary: &package.summary,
            })
            .collect();
        self.print_package_rows(&rows);
    }

    pub fn packages_for_kind(&self, packages: &[Package], kind: PackageKind) {
        if self.xml {
            self.push_xml(match kind {
                PackageKind::Pattern => xmlout::patterns(packages),
                PackageKind::Product => xmlout::products(packages),
                PackageKind::Patch => xmlout::search_result(packages),
                PackageKind::Package => xmlout::search_result(packages),
            });
            return;
        }
        self.packages(packages);
    }

    pub fn list_updates(&self, packages: &[Package]) {
        if self.xml {
            self.push_xml(xmlout::updates(packages));
            return;
        }
        if self.json {
            self.emit_json(&PackagesOut { packages });
            return;
        }
        if self.quiet {
            return;
        }
        let rows: Vec<UpdateRow<'_>> = packages
            .iter()
            .map(|package| UpdateRow {
                installed: package.is_installed(),
                repo: &package.repo,
                name: &package.name,
                current: package.installed_version.as_deref().unwrap_or("-"),
                available: &package.version,
                arch: &package.arch,
            })
            .collect();
        self.print_update_rows(&rows);
    }

    /// Print a `list-updates` table from the backend's JSON response.
    pub fn list_updates_json(&self, raw: &str) -> Result<()> {
        if self.json {
            return self.emit_raw_json(raw);
        }
        if self.xml {
            let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
            let packages: Vec<Package> = doc.packages.iter().map(PackageView::to_package).collect();
            self.push_xml(xmlout::updates(&packages));
            return Ok(());
        }
        if self.quiet {
            return Ok(());
        }
        let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
        let rows: Vec<UpdateRow<'_>> = doc
            .packages
            .iter()
            .map(|package| UpdateRow {
                installed: package.installed_version.is_some(),
                repo: package.repo.as_ref(),
                name: package.name.as_ref(),
                current: package.installed_version.as_deref().unwrap_or("-"),
                available: package.version.as_ref(),
                arch: package.arch.as_ref(),
            })
            .collect();
        self.print_update_rows(&rows);
        Ok(())
    }

    fn print_update_rows(&self, packages: &[UpdateRow<'_>]) {
        if self.quiet {
            return;
        }
        if packages.is_empty() {
            println!("No updates found.");
            return;
        }
        if self.terse {
            for package in packages {
                let status = if package.installed { "v" } else { "-" };
                println!(
                    "{status}|{}|{}|{}|{}|{}",
                    package.repo, package.name, package.current, package.available, package.arch
                );
            }
            return;
        }

        let headers = [
            "S",
            "Repository",
            "Name",
            "Current Version",
            "Available Version",
            "Arch",
        ];
        let rows: Vec<Vec<String>> = packages
            .iter()
            .map(|package| {
                vec![
                    if package.installed { "v" } else { " " }.to_string(),
                    package.repo.to_string(),
                    package.name.to_string(),
                    package.current.to_string(),
                    package.available.to_string(),
                    package.arch.to_string(),
                ]
            })
            .collect();
        self.print_table(&headers, &rows);
    }

    /// Print a package list from the backend's JSON response without
    /// allocating owned strings for every field.
    pub fn packages_json(&self, raw: &str) -> Result<()> {
        self.packages_json_for_kind(raw, PackageKind::Package)
    }

    pub fn packages_json_for_kind(&self, raw: &str, kind: PackageKind) -> Result<()> {
        if self.json {
            return self.emit_raw_json(raw);
        }
        if self.xml {
            let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
            let packages: Vec<Package> = doc.packages.iter().map(PackageView::to_package).collect();
            self.push_xml(match kind {
                PackageKind::Pattern => xmlout::patterns(&packages),
                PackageKind::Product => xmlout::products(&packages),
                PackageKind::Patch | PackageKind::Package => xmlout::search_result(&packages),
            });
            return Ok(());
        }
        if self.quiet {
            return Ok(());
        }
        let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
        let rows: Vec<PackageRow<'_>> = doc
            .packages
            .iter()
            .map(|package| PackageRow {
                installed: package.installed_version.is_some(),
                name: package.name.as_ref(),
                version: package.version.as_ref(),
                arch: package.arch.as_ref(),
                repo: package.repo.as_ref(),
                summary: package.summary.as_ref(),
            })
            .collect();
        self.print_package_rows(&rows);
        Ok(())
    }

    fn print_package_rows(&self, packages: &[PackageRow<'_>]) {
        if self.quiet {
            return;
        }
        if packages.is_empty() {
            println!("No packages found.");
            return;
        }
        if self.terse {
            for package in packages {
                let status = if package.installed { "i" } else { "-" };
                println!(
                    "{status}|{}|{}|{}|{}|{}",
                    package.name, package.version, package.arch, package.repo, package.summary
                );
            }
            return;
        }

        let headers = ["S", "Name", "Version", "Arch", "Repo", "Summary"];
        let mut widths: [usize; 6] = [1, 4, 7, 4, 4, 7];
        for package in packages {
            widths[1] = widths[1].max(display_cols(package.name));
            widths[2] = widths[2].max(display_cols(package.version));
            widths[3] = widths[3].max(display_cols(package.arch));
            widths[4] = widths[4].max(display_cols(package.repo));
            widths[5] = widths[5].max(display_cols(package.summary));
        }

        let stdout = io::stdout();
        let mut out = BufWriter::with_capacity(64 * 1024, stdout.lock());
        let _ = write_table_row(&mut out, &headers, &widths, self.table_style);
        let _ = write_table_rule(&mut out, &widths, self.table_style);
        for package in packages {
            let status = if package.installed { "i" } else { " " };
            let cells: [&str; 6] = [
                status,
                package.name,
                package.version,
                package.arch,
                package.repo,
                package.summary,
            ];
            let _ = write_table_row(&mut out, &cells, &widths, self.table_style);
        }
        let _ = out.flush();
    }

    pub fn patches(&self, patches: &[Patch]) {
        if self.xml {
            self.push_xml(xmlout::patch_updates(patches));
            return;
        }
        if self.json {
            self.emit_json(&PatchesOut { patches });
            return;
        }
        if self.quiet {
            return;
        }

        if patches.is_empty() {
            println!("No patches found.");
            return;
        }
        if self.terse {
            for patch in patches {
                println!(
                    "{}|{}|{}|{}|{}|{}|{}",
                    patch.repo,
                    patch.name,
                    patch.category,
                    patch.severity,
                    patch.status,
                    patch.version,
                    patch.summary
                );
            }
            return;
        }

        let headers = [
            "Repository",
            "Name",
            "Category",
            "Severity",
            "Status",
            "Version",
            "Summary",
        ];
        let rows: Vec<Vec<String>> = patches
            .iter()
            .map(|patch| {
                vec![
                    patch.repo.clone(),
                    patch.name.clone(),
                    patch.category.clone(),
                    patch.severity.clone(),
                    patch.status.clone(),
                    patch.version.clone(),
                    patch.summary.clone(),
                ]
            })
            .collect();
        self.print_table(&headers, &rows);
    }

    pub fn package_details(&self, packages: &[Package]) {
        if self.xml {
            self.push_xml(xmlout::details(packages));
            return;
        }
        if self.json {
            self.emit_json(&PackagesOut { packages });
            return;
        }
        if self.quiet {
            return;
        }
        if self.terse {
            for package in packages {
                println!(
                    "{}|{}|{}|{}|{}|{}",
                    package.name,
                    package.version,
                    package.arch,
                    package.repo,
                    package.installed_version.is_some(),
                    package.summary
                );
            }
            return;
        }

        for (index, package) in packages.iter().enumerate() {
            if index > 0 {
                println!();
            }
            println!("Information for {}:", package.kind);
            println!("Name:        {}", package.name);
            println!("Version:     {}", package.version);
            println!("Arch:        {}", package.arch);
            println!("Repository:  {}", package.repo);
            match &package.installed_version {
                Some(version) if version == &package.version => {
                    println!("Installed:   Yes");
                }
                Some(version) => {
                    println!("Installed:   Yes ({version})");
                }
                None => println!("Installed:   No"),
            }
            println!("Summary:     {}", package.summary);
        }
    }

    pub fn package_details_json(&self, raw: &str) -> Result<()> {
        if self.json {
            return self.emit_raw_json(raw);
        }
        if self.xml {
            let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
            let packages: Vec<Package> = doc.packages.iter().map(PackageView::to_package).collect();
            self.push_xml(xmlout::details(&packages));
            return Ok(());
        }
        if self.quiet {
            return Ok(());
        }
        if self.terse {
            let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
            for package in &doc.packages {
                println!(
                    "{}|{}|{}|{}|{}|{}",
                    package.name,
                    package.version,
                    package.arch,
                    package.repo,
                    package.installed_version.is_some(),
                    package.summary
                );
            }
            return Ok(());
        }
        let doc: PackagesDoc<'_> = serde_json::from_str(raw)?;
        for (index, package) in doc.packages.iter().enumerate() {
            if index > 0 {
                println!();
            }
            println!("Information for {}:", package.kind);
            println!("Name:        {}", package.name);
            println!("Version:     {}", package.version);
            println!("Arch:        {}", package.arch);
            println!("Repository:  {}", package.repo);
            match package.installed_version.as_deref() {
                Some(version) if version == package.version.as_ref() => {
                    println!("Installed:   Yes");
                }
                Some(version) => {
                    println!("Installed:   Yes ({version})");
                }
                None => println!("Installed:   No"),
            }
            println!("Summary:     {}", package.summary);
        }
        Ok(())
    }

    pub fn plan(&mut self, plan: &TransactionPlan, interactive: bool) {
        self.inline_plan = None;

        if self.xml {
            self.push_xml(xmlout::install_summary(plan));
            return;
        }
        if self.json || self.quiet {
            return;
        }

        if plan.is_empty() {
            println!("Nothing to do.");
            for warning in &plan.warnings {
                self.note(format!("warning: {warning}"));
            }
            return;
        }

        let summary = plan_summary(plan);
        let limit = if self.details || self.no_abbrev {
            usize::MAX
        } else {
            ACTION_PREVIEW_LIMIT
        };
        let groups = self.plan_groups(plan, limit);
        let has_hidden_actions = groups.iter().any(|group| group.actions.len() > group.limit);

        if interactive && self.terminal && has_hidden_actions {
            let group_count = self.inline_groups(plan).len();
            let state = InlinePlanState {
                show_all: vec![false; group_count],
            };
            let lines = self.inline_plan_lines(plan, &summary, &state.show_all);
            for line in &lines {
                println!("{}", line.styled);
            }
            self.inline_plan = Some(state);
            return;
        }

        println!("{}", self.bold(&format!("Transaction plan: {summary}")));
        println!();

        for group in &groups {
            self.print_action_group(group);
        }

        self.print_plan_sizes(plan);
        for warning in &plan.warnings {
            self.note(format!("warning: {warning}"));
        }
    }

    fn print_plan_sizes(&self, plan: &TransactionPlan) {
        if plan.download_bytes > 0 || plan.install_bytes != 0 {
            println!(
                "{}",
                self.dim(&format!(
                    "Download {} · Disk {}",
                    human_bytes(plan.download_bytes),
                    human_signed_bytes(plan.install_bytes)
                ))
            );
        }
    }

    /// Confirmation prompt that summarizes the plan instead of a bare y/N.
    pub fn confirm_plan(&mut self, plan: &TransactionPlan) -> Result<bool> {
        let installs = plan
            .actions
            .iter()
            .filter(|a| a.kind == PlanActionKind::Install)
            .count();
        let upgrades = plan
            .actions
            .iter()
            .filter(|a| a.kind == PlanActionKind::Upgrade)
            .count();
        let removals = plan
            .actions
            .iter()
            .filter(|a| a.kind == PlanActionKind::Remove)
            .count();

        let mut parts = Vec::new();
        push_count(&mut parts, installs, "install", "installs");
        push_count(&mut parts, upgrades, "upgrade", "upgrades");
        push_count(&mut parts, removals, "removal", "removals");
        let what = if parts.is_empty() {
            "transaction".to_string()
        } else {
            parts.join(", ")
        };

        let prompt = format!(
            "Proceed with {} (download {}, disk {})? [y/N] ",
            what,
            human_bytes(plan.download_bytes),
            human_signed_bytes(plan.install_bytes)
        );

        self.prompt_marker(PROMPT_INST_REMOVE_CONTINUE, false);
        if let Some(mut state) = self.inline_plan.take()
            && self.terminal
            && let Some(answer) = self.confirm_inline(plan, &prompt, &mut state)?
        {
            return Ok(answer);
        }

        self.confirm(&prompt)
    }

    fn actions<'a>(
        &self,
        plan: &'a TransactionPlan,
        kind: PlanActionKind,
        requested: Option<bool>,
    ) -> Vec<&'a PlanAction> {
        plan.actions
            .iter()
            .filter(|action| {
                action.kind == kind && requested.is_none_or(|value| action.requested == value)
            })
            .collect()
    }

    fn plan_groups<'a>(&self, plan: &'a TransactionPlan, limit: usize) -> Vec<PlanGroup<'a>> {
        vec![
            PlanGroup {
                title: "Requested installs",
                actions: self.actions(plan, PlanActionKind::Install, Some(true)),
                limit: usize::MAX,
                show_repo: true,
            },
            PlanGroup {
                title: "Requested upgrades",
                actions: self.actions(plan, PlanActionKind::Upgrade, Some(true)),
                limit: usize::MAX,
                show_repo: true,
            },
            PlanGroup {
                title: "Requested downgrades",
                actions: self.actions(plan, PlanActionKind::Downgrade, Some(true)),
                limit: usize::MAX,
                show_repo: true,
            },
            PlanGroup {
                title: "Requested reinstalls",
                actions: self.actions(plan, PlanActionKind::Reinstall, Some(true)),
                limit: usize::MAX,
                show_repo: true,
            },
            PlanGroup {
                title: "Dependencies & recommendations",
                actions: self.actions(plan, PlanActionKind::Install, Some(false)),
                limit,
                show_repo: false,
            },
            PlanGroup {
                title: "Upgrades",
                actions: self.actions(plan, PlanActionKind::Upgrade, Some(false)),
                limit,
                show_repo: false,
            },
            PlanGroup {
                title: "Downgrades",
                actions: self.actions(plan, PlanActionKind::Downgrade, Some(false)),
                limit,
                show_repo: true,
            },
            PlanGroup {
                title: "Reinstalls",
                actions: self.actions(plan, PlanActionKind::Reinstall, Some(false)),
                limit,
                show_repo: true,
            },
            PlanGroup {
                title: "Removals",
                actions: self.actions(plan, PlanActionKind::Remove, None),
                limit: usize::MAX,
                show_repo: false,
            },
        ]
    }

    fn inline_groups<'a>(&self, plan: &'a TransactionPlan) -> Vec<PlanGroup<'a>> {
        self.plan_groups(plan, ACTION_PREVIEW_LIMIT)
            .into_iter()
            .filter(|group| !group.actions.is_empty())
            .collect()
    }

    fn inline_plan_lines(
        &self,
        plan: &TransactionPlan,
        summary: &str,
        show_all: &[bool],
    ) -> Vec<PlanLine> {
        let mut lines = Vec::new();
        let header_plain = format!("Transaction plan: {summary}");
        lines.push(PlanLine::plain(
            self.bold(&header_plain),
            header_plain.clone(),
        ));
        lines.push(PlanLine::blank());

        for (group_index, group) in self.inline_groups(plan).iter().enumerate() {
            let group_header = format!("{} ({})", group.title, group.actions.len());
            lines.push(PlanLine::plain(
                format!(
                    "{} {}",
                    self.bold(group.title),
                    self.dim(&format!("({})", group.actions.len()))
                ),
                group_header,
            ));

            let expanded = show_all.get(group_index).copied().unwrap_or(false);
            let shown = if expanded {
                group.actions.len()
            } else {
                group.actions.len().min(group.limit)
            };
            for action in &group.actions[..shown] {
                lines.push(PlanLine::plain(
                    format!(
                        "  {}",
                        self.action_line_styled(action, group.show_repo, self.color)
                    ),
                    format!(
                        "  {}",
                        self.action_line_styled(action, group.show_repo, false)
                    ),
                ));
            }
            if shown < group.actions.len() {
                let plain = format!(
                    "  … and {} more (click to expand)",
                    group.actions.len() - shown
                );
                let styled = self.paint_styled(self.color, "36", &plain);
                lines.push(PlanLine::clickable(styled, plain, group_index));
            }
            lines.push(PlanLine::blank());
        }

        if plan.download_bytes > 0 || plan.install_bytes != 0 {
            let plain = format!(
                "Download {} · Disk {}",
                human_bytes(plan.download_bytes),
                human_signed_bytes(plan.install_bytes)
            );
            lines.push(PlanLine::plain(self.dim(&plain), plain));
        }
        for warning in &plan.warnings {
            let plain = format!("warning: {warning}");
            lines.push(PlanLine::plain(plain.clone(), plain));
        }
        lines
    }

    fn confirm_inline(
        &self,
        plan: &TransactionPlan,
        prompt: &str,
        state: &mut InlinePlanState,
    ) -> Result<Option<bool>> {
        let _session = match PromptSession::enter() {
            Ok(session) => session,
            Err(_) => return Ok(None),
        };
        let mut reader = InputReader::new();
        let summary = plan_summary(plan);
        let mut lines = self.inline_plan_lines(plan, &summary, &state.show_all);
        let mut input = String::new();
        let mut prompt_row: Option<usize> = None;

        loop {
            print!("\r\x1b[K{prompt}{input}");
            io::stdout().flush()?;
            if prompt_row.is_none() {
                prompt_row = query_cursor_position(&mut reader);
            }

            match reader.next_event()? {
                InputEvent::Char(ch) => {
                    input.push(ch);
                }
                InputEvent::Backspace => {
                    input.pop();
                }
                InputEvent::Enter => {
                    print!("\r\n");
                    io::stdout().flush()?;
                    let answer = matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes");
                    return Ok(Some(answer));
                }
                InputEvent::Interrupt => {
                    print!("^C\r\n");
                    io::stdout().flush()?;
                    return Ok(Some(false));
                }
                InputEvent::CursorPosition { row } => {
                    prompt_row = Some(row);
                }
                InputEvent::MousePress { button, y } => {
                    if button & 32 == 0
                        && button & 64 == 0
                        && button & 3 == 0
                        && let Some(row) = prompt_row
                    {
                        let (width, _) = terminal_size();
                        if let Some(target) = click_target_at(&lines, row, y, width) {
                            state.show_all[target.group] = true;
                            let new_lines = self.inline_plan_lines(plan, &summary, &state.show_all);
                            let up = row.saturating_sub(target.row_start);
                            if up > 0 {
                                print!("\x1b[{up}A");
                            }
                            print!("\r\x1b[J");
                            if let Some(remaining) = new_lines.get(target.line_index..) {
                                let mut out = String::new();
                                for line in remaining {
                                    out.push_str(&line.styled);
                                    out.push('\n');
                                }
                                print!("{out}");
                            }
                            io::stdout().flush()?;
                            lines = new_lines;
                            prompt_row = None;
                        }
                    }
                }
                InputEvent::MouseRelease | InputEvent::Other => {}
            }
        }
    }

    fn print_action_group(&self, group: &PlanGroup<'_>) {
        if group.actions.is_empty() {
            return;
        }

        println!(
            "{} {}",
            self.bold(group.title),
            self.dim(&format!("({})", group.actions.len()))
        );
        let shown = group.actions.len().min(group.limit);
        for action in &group.actions[..shown] {
            println!("  {}", self.action_line(action, group.show_repo));
        }
        if shown < group.actions.len() {
            println!(
                "  {}",
                self.dim(&format!(
                    "… and {} more (use --details to show all)",
                    group.actions.len() - shown
                ))
            );
        }
        println!();
    }

    fn action_line(&self, action: &PlanAction, show_repo: bool) -> String {
        self.action_line_styled(action, show_repo, self.color)
    }

    fn action_line_styled(&self, action: &PlanAction, show_repo: bool, color: bool) -> String {
        let versions = match (&action.version_before, &action.version_after) {
            (Some(before), Some(after)) if before != after => format!("{before} → {after}"),
            (Some(_before), Some(after)) => after.clone(),
            (None, Some(after)) => after.clone(),
            (Some(before), None) => before.clone(),
            _ => String::new(),
        };

        let mut line = format!(
            "{} {}",
            self.action_symbol_styled(action.kind, color),
            self.paint_styled(color, "1", &action.name)
        );
        if !versions.is_empty() {
            line.push(' ');
            line.push_str(&versions);
        }
        if show_repo && !action.repo.is_empty() {
            line.push(' ');
            line.push_str(&self.paint_styled(color, "2", &format!("({})", action.repo)));
        }
        line
    }

    fn action_symbol_styled(&self, kind: PlanActionKind, color: bool) -> String {
        let (code, symbol) = match kind {
            PlanActionKind::Install => ("32", "+"),
            PlanActionKind::Upgrade => ("36", "^"),
            PlanActionKind::Downgrade => ("33", "v"),
            PlanActionKind::Reinstall => ("33", "~"),
            PlanActionKind::Remove => ("31", "-"),
        };
        self.paint_styled(color, code, symbol)
    }

    fn paint(&self, code: &str, text: &str) -> String {
        self.paint_styled(self.color, code, text)
    }

    fn paint_styled(&self, enabled: bool, code: &str, text: &str) -> String {
        if enabled && self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }

    fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }

    pub fn commit(&mut self, report: &CommitReport) {
        let elapsed = self.commit_started.take().map(|start| start.elapsed());
        self.finish_progress();
        self.active_downloads.clear();

        if self.xml {
            self.push_xml(xmlout::commit_summary(report));
            return;
        }
        if self.json || self.quiet {
            return;
        }
        let time = elapsed
            .map(|duration| format!(" in {:.1}s", duration.as_secs_f64()))
            .unwrap_or_default();
        println!(
            "Committed {} action(s): downloaded {}, installed size {}{}.",
            report.actions,
            human_bytes(report.download_bytes),
            human_signed_bytes(report.install_bytes),
            time
        );
        if report.reboot_required {
            self.note("Reboot required to complete the update.");
        }
    }

    /// Set up the install progress bar before a real zypp commit.
    pub fn commit_started(&mut self, _total: usize) {
        if !self.quiet && !self.xml {
            self.commit_started = Some(Instant::now());
        }
        self.active_downloads.clear();
    }

    fn finish_progress(&mut self) {
        if let Some(multi) = self.download_multi.take() {
            let _ = multi.clear();
            if let Some(bar) = self.progress_bar.take() {
                multi.remove(&bar);
                bar.finish_and_clear();
            }
            for (_, row) in self.download_rows.drain(..) {
                multi.remove(&row);
                row.finish_and_clear();
            }
        } else if let Some(bar) = self.progress_bar.take() {
            bar.finish_and_clear();
        }
        self.active_downloads.clear();
        self.progress_kind = None;
        self.progress_position = 0;
    }

    fn add_download_row(&mut self, name: &str) {
        let Some(multi) = &self.download_multi else {
            return;
        };
        if self.progress_kind != Some(ProgressKind::Download) {
            return;
        }
        let row = ProgressBar::with_draw_target(None, ProgressDrawTarget::hidden());
        row.set_style(
            ProgressStyle::with_template("{spinner:.green}   {msg}")
                .expect("valid progress row template"),
        );
        row.set_message(name.to_string());
        let row = multi.add(row);
        row.enable_steady_tick(Duration::from_millis(100));
        self.download_rows.push((name.to_string(), row));
    }

    fn remove_download_row(&mut self, name: &str) {
        let Some(index) = self
            .download_rows
            .iter()
            .rposition(|(active, _)| active == name)
        else {
            return;
        };
        let (_, row) = self.download_rows.remove(index);
        if let Some(multi) = &self.download_multi {
            multi.remove(&row);
        }
        row.finish_and_clear();
    }

    /// Summary after a refresh; the repositories were printed as they finished.
    /// Finish an automatic refresh that ran before a transaction command.
    /// It never emits a JSON document; failures become warnings and the
    /// command continues with whatever metadata is cached.
    pub fn auto_refresh(&mut self, report: &RefreshReport) {
        self.finish_progress();
        self.refresh = None;
        if self.quiet {
            return;
        }
        for repo in &report.repos {
            if let Some(error) = &repo.error {
                let error = error.trim().replace('\n', "\n    ");
                self.note(format!(
                    "warning: repository '{}' could not be refreshed: {error}; continuing",
                    repo.alias
                ));
            }
        }
    }

    pub fn refresh(&mut self, report: &RefreshReport) {
        self.finish_progress();
        let elapsed = self.refresh.take().map(|view| view.started.elapsed());
        if self.xml {
            self.push_xml(xmlout::refresh_report(report));
            return;
        }
        if self.json {
            self.emit_json(&RefreshOut { refresh: report });
            return;
        }
        if self.quiet {
            return;
        }
        let count = |matches: fn(&RepoRefresh) -> bool| {
            report.repos.iter().filter(|repo| matches(repo)).count()
        };
        let failed = count(|repo| repo.error.is_some());
        let updated = count(|repo| repo.updated);
        let mut parts = Vec::new();
        for (number, label) in [
            (updated, "updated"),
            (report.repos.len() - updated - failed, "up to date"),
            (failed, "failed"),
        ] {
            if number > 0 {
                parts.push(format!("{number} {label}"));
            }
        }
        let time = elapsed
            .map(|elapsed| format!(" in {:.1}s", elapsed.as_secs_f64()))
            .unwrap_or_default();
        println!("{}{}", parts.join(", "), self.dim(&time));
    }

    fn refresh_started(&mut self, aliases: &[String]) {
        self.finish_progress();
        let view = RefreshView {
            started: Instant::now(),
            pending: aliases.to_vec(),
            total: aliases.len(),
            alias_width: aliases
                .iter()
                .map(|alias| display_cols(alias))
                .max()
                .unwrap_or(0),
            downloaded: None,
        };
        if self.color {
            let bar = ProgressBar::new(view.total as u64);
            bar.set_style(
                ProgressStyle::with_template("{spinner:.cyan} {pos}/{len} {wide_msg:.dim}")
                    .expect("valid progress template"),
            );
            bar.set_message(view.message());
            bar.enable_steady_tick(Duration::from_millis(100));
            self.progress_bar = Some(bar);
            self.progress_kind = Some(ProgressKind::Refresh);
        }
        self.refresh = Some(view);
    }

    fn refreshed(&mut self, repo: &RepoRefresh) {
        let width = match &mut self.refresh {
            Some(view) => {
                view.pending.retain(|alias| *alias != repo.alias);
                view.alias_width
            }
            None => 0,
        };
        let alias = pad_to_width(&repo.alias, width);
        let packages = match repo.packages {
            1 => "1 package".to_string(),
            count => format!("{count} packages"),
        };
        let line = match &repo.error {
            Some(error) => format!(
                "{} {alias}  {}\n    {}",
                self.paint("31", "✗"),
                self.paint("31", "failed"),
                error.trim().replace('\n', "\n    ")
            ),
            None if repo.updated => format!(
                "{} {alias}  {}     {}",
                self.paint("32", "✓"),
                self.paint("32", "updated"),
                self.dim(&packages)
            ),
            None => format!(
                "{} {alias}  {}  {}",
                self.dim("✓"),
                self.dim("up to date"),
                self.dim(&packages)
            ),
        };
        match (&self.progress_bar, &self.refresh) {
            (Some(bar), Some(view)) => {
                bar.suspend(|| println!("{line}"));
                bar.set_position((view.total - view.pending.len()) as u64);
                bar.set_message(view.message());
            }
            _ => println!("{line}"),
        }
    }

    pub fn clean(&self, report: &CleanReport) {
        if self.xml {
            self.push_xml(xmlout::clean(report));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "clean": report }));
            return;
        }
        if self.quiet {
            return;
        }
        println!("Freed {}.", human_bytes(report.freed_bytes));
    }

    pub fn locks(&self, locks: &[String]) {
        if self.xml {
            self.push_xml(xmlout::locks(locks));
            return;
        }
        if self.json {
            self.emit_json(&LocksOut { locks });
            return;
        }
        if self.quiet {
            return;
        }
        if locks.is_empty() {
            println!("No locks.");
            return;
        }
        for lock in locks {
            println!("{}", lock.replace('\n', " ").trim());
        }
    }

    pub fn ps(
        &self,
        processes: &[ProcessInfo],
        short: u8,
        print_format: Option<&str>,
        reboot_required: bool,
    ) {
        if self.xml {
            self.push_xml(xmlout::ps(processes, short, print_format, reboot_required));
            return;
        }
        if short >= 3 || print_format.is_some() {
            let services = process_services(processes);
            if self.json {
                self.emit_json(&json!({
                    "services": services,
                    "reboot_required": reboot_required,
                }));
                return;
            }
            if self.quiet {
                return;
            }
            for service in &services {
                match print_format {
                    Some(format) => println!("{}", format.replace("%s", service)),
                    None => println!("{service}"),
                }
            }
            return;
        }

        let selected: Vec<&ProcessInfo> = if short >= 2 {
            processes
                .iter()
                .filter(|process| !process.service.is_empty())
                .collect()
        } else {
            processes.iter().collect()
        };

        if self.json {
            self.emit_json(&json!({
                "processes": selected,
                "reboot_required": reboot_required,
            }));
            return;
        }
        if self.quiet {
            return;
        }

        if selected.is_empty() {
            println!("No processes using deleted files found.");
            if reboot_required {
                println!();
                print_reboot_required();
            }
            return;
        }

        println!("The following running processes use deleted files:");
        println!();

        let show_files = short == 0;
        let headers: Vec<&str> = if show_files {
            vec!["PID", "PPID", "UID", "User", "Command", "Service", "Files"]
        } else {
            vec!["PID", "PPID", "UID", "User", "Command", "Service"]
        };

        let mut rows = Vec::new();
        for process in &selected {
            let base = vec![
                process.pid.to_string(),
                process.ppid.to_string(),
                process.uid.to_string(),
                process.user.clone(),
                process.command.clone(),
                process.service.clone(),
            ];
            if !show_files {
                rows.push(base);
                continue;
            }
            let files: Vec<String> = process.files.iter().map(file_label).collect();
            if files.is_empty() {
                let mut row = base;
                row.push(String::new());
                rows.push(row);
            } else {
                for (index, file) in files.into_iter().enumerate() {
                    let mut row = if index == 0 {
                        base.clone()
                    } else {
                        vec![String::new(); 6]
                    };
                    row.push(file);
                    rows.push(row);
                }
            }
        }

        self.print_table(&headers, &rows);
        println!();
        println!("You may wish to restart these processes.");
        println!(
            "See 'man zypper' for information about the meaning of values in the above table."
        );
        if reboot_required {
            println!();
            print_reboot_required();
        }
    }

    pub fn needs_rebooting(&self, reboot_required: bool) {
        if self.xml {
            self.push_xml(xmlout::needs_rebooting(reboot_required));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "reboot_required": reboot_required }));
            return;
        }
        if self.quiet {
            return;
        }
        if reboot_required {
            print_reboot_required();
        } else {
            println!("No core libraries or services have been updated since the last system boot.");
            println!("Reboot is probably not necessary.");
        }
    }

    pub fn licenses(&self, licenses: &[PackageLicense]) {
        if self.xml {
            self.push_xml(xmlout::licenses(licenses));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "packages": licenses }));
            return;
        }
        if self.quiet {
            return;
        }
        if licenses.is_empty() {
            println!("No installed packages with license information found.");
            return;
        }
        for license in licenses {
            println!("{}-{} (package)", license.name, license.version);
            let text = if license.license.is_empty() {
                "-"
            } else {
                &license.license
            };
            println!("License: {text}");
            if license.eula.is_empty() {
                println!("-");
            } else {
                println!("{}", license.eula);
            }
        }
    }

    pub fn locales(&self, locales: &[LocaleRow]) {
        if self.xml {
            self.push_xml(xmlout::locales(locales));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "locales": locales }));
            return;
        }
        if self.quiet {
            return;
        }
        if locales.is_empty() {
            println!("No locales requested.");
            return;
        }
        let any_packages = locales.iter().any(|locale| !locale.packages.is_empty());
        let mut headers = vec!["Code", "Requested"];
        if any_packages {
            headers.push("Packages");
        }
        let rows: Vec<Vec<String>> = locales
            .iter()
            .map(|locale| {
                let mut row = vec![
                    locale.code.clone(),
                    if locale.requested { "Yes" } else { "No" }.to_string(),
                ];
                if any_packages {
                    row.push(locale.packages.join(", "));
                }
                row
            })
            .collect();
        if self.terse {
            for row in &rows {
                println!("{}", row.join("|"));
            }
            return;
        }
        self.print_table(&headers, &rows);
    }

    pub fn services(
        &self,
        services: &[Service],
        show_uri: bool,
        show_priority: bool,
        show_details: bool,
    ) {
        if self.xml {
            self.push_xml(xmlout::services(services, &[]));
            return;
        }
        if self.json {
            self.emit_json(&json!({ "services": services }));
            return;
        }
        if self.quiet {
            return;
        }
        if services.is_empty() {
            println!("No services defined.");
            return;
        }
        if self.terse {
            for service in services {
                println!(
                    "{}|{}|{}|{}|{}|{}",
                    service.alias,
                    service.name,
                    yes_no(service.enabled),
                    yes_no(service.autorefresh),
                    service.service_type,
                    service.url
                );
            }
            return;
        }
        let mut headers = vec!["#", "Alias", "Name", "Enabled", "Refresh", "Type"];
        if show_uri || show_details {
            headers.push("URI");
        }
        if show_priority {
            headers.push("Priority");
        }
        let rows: Vec<Vec<String>> = services
            .iter()
            .enumerate()
            .map(|(index, service)| {
                let mut row = vec![
                    (index + 1).to_string(),
                    service.alias.clone(),
                    service.name.clone(),
                    yes_no(service.enabled).to_string(),
                    yes_no(service.autorefresh).to_string(),
                    service.service_type.clone(),
                ];
                if show_uri || show_details {
                    row.push(service.url.clone());
                }
                if show_priority {
                    row.push("99".to_string());
                }
                row
            })
            .collect();
        self.print_table(&headers, &rows);
    }

    pub fn services_with_repos(&self, services: &[Service], repos: &[Repo]) {
        if self.xml {
            self.push_xml(xmlout::services(services, repos));
            return;
        }
    }

    /// Interactive dependency-conflict prompt. Problems/solutions are printed
    /// to stderr so JSON stdout stays clean.
    pub fn choose_solution(
        &self,
        problem: &ResolverProblem,
        allowed: bool,
    ) -> Result<Option<usize>> {
        eprintln!("Dependency problem:");
        eprintln!("  {}", problem.description);
        for line in problem
            .details
            .lines()
            .filter(|line| !line.trim().is_empty())
        {
            eprintln!("  {line}");
        }
        if !problem.solutions.is_empty() {
            eprintln!("Solutions:");
            for (index, solution) in problem.solutions.iter().enumerate() {
                eprintln!("  {}) {}", index + 1, solution.description);
                for line in solution
                    .details
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                {
                    eprintln!("     {line}");
                }
            }
            eprintln!("  c) cancel");
        }

        if !allowed || problem.solutions.is_empty() {
            eprintln!(
                "Dependency resolution aborted. Use --force-resolution, adjust locks, \
                 or run interactively to choose a solution."
            );
            return Ok(None);
        }

        self.prompt_marker(PROMPT_DEP_RESOLVE, true);
        loop {
            eprint!("Choose solution [1-{} / c]: ", problem.solutions.len());
            io::stderr().flush()?;

            let mut line = String::new();
            if io::stdin().read_line(&mut line)? == 0 {
                return Ok(None);
            }

            let choice = line.trim().to_ascii_lowercase();
            if matches!(choice.as_str(), "c" | "cancel" | "q") {
                return Ok(None);
            }
            if let Ok(number) = choice.parse::<usize>()
                && number >= 1
                && number <= problem.solutions.len()
            {
                return Ok(Some(number - 1));
            }
            eprintln!("Invalid choice.");
        }
    }

    /// Show the license agreements required by a transaction and ask for
    /// acceptance. Returns `Ok(false)` when the user declines interactively.
    ///
    /// Non-interactive and JSON invocations fail unless the matching
    /// `--auto-agree-with-*` option accepts every agreement that needs
    /// acceptance. `--yes` deliberately does not bypass this.
    pub fn confirm_licenses(
        &mut self,
        licenses: &[LicenseAgreement],
        auto_agree_with_licenses: bool,
        auto_agree_with_product_licenses: bool,
    ) -> Result<bool> {
        let interactive = !self.json && !self.xml && io::stdin().is_terminal();

        for agreement in licenses {
            let mut shown: Vec<&LicensePackage> = Vec::new();
            let mut pending: Vec<&LicensePackage> = Vec::new();
            for package in &agreement.packages {
                if package.requires_acceptance
                    && license_auto_agreed(
                        package,
                        auto_agree_with_licenses,
                        auto_agree_with_product_licenses,
                    )
                {
                    self.note(format!(
                        "Automatically agreeing with {} {} license.",
                        package.label(),
                        package.kind
                    ));
                    continue;
                }
                shown.push(package);
                if package.requires_acceptance {
                    pending.push(package);
                }
            }
            if shown.is_empty() {
                continue;
            }

            let mut text = String::new();
            for package in &shown {
                if package.requires_acceptance {
                    let kind = if package.kind == PackageKind::Package {
                        String::new()
                    } else {
                        format!(" ({})", package.kind)
                    };
                    text.push_str(&format!(
                        "In order to install '{}'{} you must agree to the terms of the following license agreement:\n",
                        package.label(),
                        kind
                    ));
                }
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&agreement.text);
            if !text.ends_with('\n') {
                text.push('\n');
            }

            if self.json || self.xml {
                eprint!("{text}");
            } else {
                println!();
                print!("{text}");
            }

            if pending.is_empty() {
                continue;
            }

            let names = pending
                .iter()
                .map(|package| format!("'{}'", package.label()))
                .collect::<Vec<_>>()
                .join(", ");

            if !interactive {
                return Err(Error::Backend(format!(
                    "license agreement required for {names}; run interactively or pass \
                     --auto-agree-with-licenses (or --auto-agree-with-product-licenses for products)"
                )));
            }

            let prompt =
                format!("Do you agree with the terms of the license agreement for {names}? [y/N] ");
            self.prompt_marker(PROMPT_LICENSE_AGREE, false);
            if !self.confirm(&prompt)? {
                self.note(format!(
                    "Aborting installation due to user disagreement with {names} license."
                ));
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Ask the user to reject, temporarily trust, or always trust a new
    /// signing key. Prompts go to stderr so `--json` stdout stays clean.
    pub fn prompt_key_trust(&self, key: &SigningKey) -> KeyTrust {
        let allow_temporary = key.allow_temporary;
        if self.json || self.xml || !io::stdin().is_terminal() {
            eprintln!(
                "Signing key '{}' ({}) is not trusted; pass --gpg-auto-import-keys to import it automatically.",
                key.name, key.fingerprint
            );
            return KeyTrust::Reject;
        }

        let mut text = String::new();
        text.push_str("New repository or package signing key received:\n\n");
        if let Some(repo) = &key.repo {
            text.push_str(&format!("  Repository:      {}\n", repo.label()));
        }
        if !key.fingerprint.is_empty() {
            text.push_str(&format!(
                "  Key Fingerprint: {}\n",
                group_fingerprint(&key.fingerprint)
            ));
        }
        if !key.name.is_empty() {
            text.push_str(&format!("  Key Name:        {}\n", key.name));
        }
        if !key.algorithm.is_empty() {
            text.push_str(&format!("  Key Algorithm:   {}\n", key.algorithm));
        }
        if !key.created.is_empty() {
            text.push_str(&format!("  Key Created:     {}\n", key.created));
        }
        if !key.expires.is_empty() {
            text.push_str(&format!("  Key Expires:     {}\n", key.expires));
        }
        if !key.rpm_name.is_empty() {
            text.push_str(&format!("  Rpm Name:        {}\n", key.rpm_name));
        }
        text.push_str("\nA GPG key is identified by its fingerprint, not its name. ");
        text.push_str("Only trust keys you can verify with the repository provider.\n\n");

        let prompt = if allow_temporary {
            "Do you want to reject the key, trust temporarily, or trust always? [r/t/a] "
        } else {
            "Do you want to reject the key, or trust always? [r/a] "
        };

        self.prompt_marker(PROMPT_GPG_KEY_TRUST, true);
        let ask = || -> KeyTrust {
            let mut err = io::stderr();
            let _ = write!(err, "{text}");
            loop {
                let _ = write!(err, "{prompt}");
                let _ = err.flush();

                let mut line = String::new();
                match io::stdin().read_line(&mut line) {
                    Ok(0) | Err(_) => return KeyTrust::Reject,
                    Ok(_) => {}
                }
                if let Some(choice) = parse_key_choice(&line, allow_temporary) {
                    return choice;
                }
                let _ = writeln!(err, "Invalid choice.");
            }
        };

        match &self.progress_bar {
            Some(bar) => bar.suspend(ask),
            None => ask(),
        }
    }

    /// Ask for confirmation on an interactive terminal. Returns `false` when
    /// stdin is not a terminal, which makes non-interactive invocations safe.
    pub fn confirm(&self, prompt: &str) -> Result<bool> {
        if self.xml {
            return Err(Error::Backend(
                "refusing to prompt in XML output mode; pass --yes for non-interactive use".into(),
            ));
        }
        if !io::stdin().is_terminal() {
            return Err(Error::Backend(
                "refusing to commit without confirmation; pass --yes for non-interactive use"
                    .into(),
            ));
        }

        print!("{prompt}");
        io::stdout().flush()?;

        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        Ok(matches!(
            line.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    }
}

impl EventSink for Printer {
    fn ask_key_trust(&mut self, key: &SigningKey) -> KeyTrust {
        self.prompt_key_trust(key)
    }

    fn emit(&mut self, event: &Event) {
        if self.json || self.xml || self.quiet {
            return;
        }

        // A refresh shows its downloads in its own status line.
        if let (Some(bar), Some(view)) = (&self.progress_bar, &mut self.refresh) {
            match event {
                Event::DownloadProgress {
                    received, total, ..
                } => {
                    view.downloaded = Some((*received, *total));
                    bar.set_message(view.message());
                    return;
                }
                Event::DownloadFileStarted { .. } | Event::DownloadFileFinished { .. } => return,
                _ => {}
            }
        }

        match event {
            Event::RefreshStarted { aliases } => self.refresh_started(aliases),
            Event::Refreshed(repo) => self.refreshed(repo),
            Event::DownloadFileStarted { name } => {
                if !self.color {
                    return;
                }
                self.active_downloads.push(name.clone());
                self.add_download_row(name);
            }
            Event::DownloadFileFinished { name } => {
                if !self.color {
                    return;
                }
                if let Some(index) = self
                    .active_downloads
                    .iter()
                    .rposition(|active| active == name)
                {
                    self.active_downloads.remove(index);
                }
                self.remove_download_row(name);
            }
            Event::DownloadProgress {
                received, total, ..
            } => {
                if !self.color || *total == 0 {
                    return;
                }
                if self.progress_kind != Some(ProgressKind::Download) {
                    self.finish_progress();
                    let multi = MultiProgress::new();
                    let bar =
                        ProgressBar::with_draw_target(Some(*total), ProgressDrawTarget::hidden());
                    bar.set_style(
                        ProgressStyle::with_template(
                            "{spinner:.green} downloading [{bar:30.green/blue}] \
                             {bytes}/{total_bytes} ({bytes_per_sec}, eta {eta})",
                        )
                        .expect("valid progress template")
                        .progress_chars("=>-"),
                    );
                    let bar = multi.add(bar);
                    bar.enable_steady_tick(Duration::from_millis(100));
                    self.progress_bar = Some(bar);
                    self.download_multi = Some(multi);
                    self.progress_kind = Some(ProgressKind::Download);
                    let names = self.active_downloads.clone();
                    for name in names {
                        self.add_download_row(&name);
                    }
                }
                if let Some(bar) = &self.progress_bar {
                    bar.set_length((*total).max(*received));
                    let position = (*received).max(self.progress_position);
                    self.progress_position = position;
                    bar.set_position(position);
                }
            }
            Event::InstallProgress {
                percent,
                current,
                total,
                name,
            } => {
                if !self.color {
                    return;
                }
                if self.progress_kind != Some(ProgressKind::Install) {
                    self.finish_progress();
                    let bar = ProgressBar::new((*total).max(1) as u64);
                    bar.set_style(
                        ProgressStyle::with_template(
                            "{spinner:.cyan} installing{msg} [{bar:30.cyan/blue}] {pos}/{len} packages",
                        )
                        .expect("valid progress template")
                        .progress_chars("=>-"),
                    );
                    bar.enable_steady_tick(Duration::from_millis(100));
                    if !name.is_empty() {
                        bar.set_message(format!(" {name}"));
                    }
                    self.progress_bar = Some(bar);
                    self.progress_kind = Some(ProgressKind::Install);
                }
                if let Some(bar) = &self.progress_bar {
                    if !name.is_empty() {
                        bar.set_message(format!(" {name}"));
                    }
                    bar.set_length((*total).max(1) as u64);
                    let position = if *percent >= 100 {
                        *current as u64
                    } else {
                        current.saturating_sub(1) as u64
                    };
                    let position = position.max(self.progress_position);
                    self.progress_position = position;
                    bar.set_position(position);
                }
            }
            Event::RemoveProgress {
                percent,
                current,
                total,
                name,
            } => {
                if !self.color {
                    return;
                }
                if self.progress_kind != Some(ProgressKind::Remove) {
                    self.finish_progress();
                    let bar = ProgressBar::new((*total).max(1) as u64);
                    bar.set_style(
                        ProgressStyle::with_template(
                            "{spinner:.red} removing{msg} [{bar:30.red/blue}] {pos}/{len} packages",
                        )
                        .expect("valid progress template")
                        .progress_chars("=>-"),
                    );
                    bar.enable_steady_tick(Duration::from_millis(100));
                    if !name.is_empty() {
                        bar.set_message(format!(" {name}"));
                    }
                    self.progress_bar = Some(bar);
                    self.progress_kind = Some(ProgressKind::Remove);
                }
                if let Some(bar) = &self.progress_bar {
                    if !name.is_empty() {
                        bar.set_message(format!(" {name}"));
                    }
                    bar.set_length((*total).max(1) as u64);
                    let position = if *percent >= 100 {
                        *current as u64
                    } else {
                        current.saturating_sub(1) as u64
                    };
                    let position = position.max(self.progress_position);
                    self.progress_position = position;
                    bar.set_position(position);
                }
            }
            _ => {
                if self.verbose == 0 {
                    return;
                }
                match event {
                    Event::Committing {
                        kind,
                        name,
                        version,
                    } => eprintln!("{} {name} {version}...", capitalize(kind.verb())),
                    Event::Committed { kind, name } => {
                        eprintln!("{} {name} done.", capitalize(kind.verb()))
                    }
                    Event::RefreshStarted { .. }
                    | Event::Refreshed(_)
                    | Event::DownloadFileStarted { .. }
                    | Event::DownloadFileFinished { .. }
                    | Event::DownloadProgress { .. }
                    | Event::InstallProgress { .. }
                    | Event::RemoveProgress { .. } => {}
                }
            }
        }
    }
}

impl Drop for Printer {
    fn drop(&mut self) {
        self.finish_xml();
    }
}

fn license_auto_agreed(
    package: &LicensePackage,
    auto_agree_with_licenses: bool,
    auto_agree_with_product_licenses: bool,
) -> bool {
    auto_agree_with_licenses
        || (auto_agree_with_product_licenses
            && (package.product || package.kind == PackageKind::Product))
}

fn parse_key_choice(input: &str, allow_temporary: bool) -> Option<KeyTrust> {
    match input.trim().to_ascii_lowercase().as_str() {
        "r" | "reject" | "n" | "no" => Some(KeyTrust::Reject),
        "t" | "temp" | "temporary" | "once" if allow_temporary => Some(KeyTrust::Temporarily),
        "a" | "always" | "import" | "y" | "yes" => Some(KeyTrust::Always),
        _ => None,
    }
}

fn group_fingerprint(fingerprint: &str) -> String {
    fingerprint
        .as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

fn terminal_size() -> (usize, usize) {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
    if ok == 0 && size.ws_col > 0 && size.ws_row > 0 {
        return (size.ws_col as usize, size.ws_row as usize);
    }
    let width = std::env::var("COLUMNS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(80);
    let height = std::env::var("LINES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(24);
    (width, height)
}

struct PromptSession {
    original: libc::termios,
}

impl PromptSession {
    fn enter() -> io::Result<Self> {
        let fd = libc::STDIN_FILENO;
        let mut original: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }

        let mut raw = original;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        raw.c_iflag &= !(libc::IXON | libc::ICRNL | libc::BRKINT | libc::INPCK | libc::ISTRIP);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }

        let session = Self { original };
        print!("\x1b[?1000h\x1b[?1006h");
        io::stdout().flush()?;
        Ok(session)
    }
}

impl Drop for PromptSession {
    fn drop(&mut self) {
        print!("\x1b[?1006l\x1b[?1000l");
        let _ = io::stdout().flush();
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.original);
        }
    }
}

enum InputEvent {
    Char(char),
    Enter,
    Backspace,
    Interrupt,
    CursorPosition { row: usize },
    MousePress { button: u8, y: usize },
    MouseRelease,
    Other,
}

enum ParseResult {
    Event(InputEvent, usize),
    Incomplete,
    Invalid(usize),
}

struct InputReader {
    pending: Vec<u8>,
}

impl InputReader {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    fn next_event(&mut self) -> io::Result<InputEvent> {
        let mut buffer = [0u8; 64];
        loop {
            if self.pending.is_empty() {
                let count = read_input(&mut buffer, -1)?;
                if count == 0 {
                    return Ok(InputEvent::Interrupt);
                }
                self.pending.extend_from_slice(&buffer[..count]);
                continue;
            }

            match parse_event(&self.pending) {
                ParseResult::Event(event, used) => {
                    self.pending.drain(..used);
                    return Ok(event);
                }
                ParseResult::Invalid(used) => {
                    self.pending.drain(..used.max(1));
                }
                ParseResult::Incomplete => {
                    let timeout = if self.pending.first() == Some(&0x1b) {
                        30
                    } else {
                        -1
                    };
                    let count = read_input(&mut buffer, timeout)?;
                    if count == 0 {
                        if self.pending.first() == Some(&0x1b) {
                            self.pending.remove(0);
                            return Ok(InputEvent::Other);
                        }
                        self.pending.clear();
                        continue;
                    }
                    self.pending.extend_from_slice(&buffer[..count]);
                }
            }
        }
    }
}

fn read_input(buffer: &mut [u8], timeout_ms: i32) -> io::Result<usize> {
    let fd = libc::STDIN_FILENO;
    loop {
        if timeout_ms >= 0 {
            let mut pollfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let result = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if result == 0 {
                return Ok(0);
            }
        }

        let count =
            unsafe { libc::read(fd, buffer.as_mut_ptr().cast::<libc::c_void>(), buffer.len()) };
        if count < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        return Ok(count as usize);
    }
}

fn query_cursor_position(reader: &mut InputReader) -> Option<usize> {
    print!("\x1b[6n");
    let _ = io::stdout().flush();
    let deadline = Instant::now() + Duration::from_millis(150);
    let mut buffer = [0u8; 64];
    loop {
        if let Some((start, end, row)) = find_cursor_report(&reader.pending) {
            reader.pending.drain(start..end);
            return Some(row);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let remaining = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
        match read_input(&mut buffer, remaining.max(1)) {
            Ok(0) | Err(_) => return None,
            Ok(count) => reader.pending.extend_from_slice(&buffer[..count]),
        }
    }
}

fn find_cursor_report(bytes: &[u8]) -> Option<(usize, usize, usize)> {
    let mut index = 0;
    while index + 3 < bytes.len() {
        if bytes[index] == 0x1b && bytes[index + 1] == b'[' {
            let row_start = index + 2;
            let mut cursor = row_start;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor > row_start && cursor < bytes.len() && bytes[cursor] == b';' {
                let col_start = cursor + 1;
                let mut col_end = col_start;
                while col_end < bytes.len() && bytes[col_end].is_ascii_digit() {
                    col_end += 1;
                }
                if col_end > col_start && col_end < bytes.len() && bytes[col_end] == b'R' {
                    let row = std::str::from_utf8(&bytes[row_start..cursor])
                        .ok()
                        .and_then(|text| text.parse().ok())?;
                    return Some((index, col_end + 1, row));
                }
            }
        }
        index += 1;
    }
    None
}

struct ClickTarget {
    line_index: usize,
    group: usize,
    row_start: usize,
}

fn click_target_at(
    lines: &[PlanLine],
    prompt_row: usize,
    click_y: usize,
    width: usize,
) -> Option<ClickTarget> {
    let mut rows_below = 0usize;
    for index in (0..lines.len()).rev() {
        let line_rows = lines[index].rows(width);
        let total = rows_below + line_rows;
        if total < prompt_row {
            let start = prompt_row - total;
            let end = start + line_rows - 1;
            if (start..=end).contains(&click_y)
                && let Some(group) = lines[index].click_group
            {
                return Some(ClickTarget {
                    line_index: index,
                    group,
                    row_start: start,
                });
            }
        }
        rows_below = total;
    }
    None
}

fn parse_event(bytes: &[u8]) -> ParseResult {
    if bytes.is_empty() {
        return ParseResult::Incomplete;
    }

    if bytes[0] != 0x1b {
        let event = match bytes[0] {
            3 => InputEvent::Interrupt,
            b'\r' | b'\n' => InputEvent::Enter,
            8 | 127 => InputEvent::Backspace,
            byte if (32..=126).contains(&byte) => InputEvent::Char(byte as char),
            _ => InputEvent::Other,
        };
        return ParseResult::Event(event, 1);
    }

    if bytes.len() < 2 {
        return ParseResult::Incomplete;
    }

    match bytes[1] {
        b'[' => parse_csi(bytes),
        b'O' => {
            if bytes.len() < 3 {
                return ParseResult::Incomplete;
            }
            ParseResult::Event(InputEvent::Other, 3)
        }
        _ => ParseResult::Event(InputEvent::Other, 1),
    }
}

fn parse_csi(bytes: &[u8]) -> ParseResult {
    let mut end = 2;
    while end < bytes.len() && !(0x40..=0x7e).contains(&bytes[end]) {
        end += 1;
    }
    if end >= bytes.len() {
        return ParseResult::Incomplete;
    }

    let final_byte = bytes[end];
    let sequence = &bytes[2..end];
    let used = end + 1;

    if (final_byte == b'M' || final_byte == b'm') && sequence.first() == Some(&b'<') {
        let Ok(text) = std::str::from_utf8(&sequence[1..]) else {
            return ParseResult::Invalid(used);
        };
        let numbers: Vec<u32> = text
            .split(';')
            .filter_map(|part| part.parse().ok())
            .collect();
        if numbers.len() < 3 {
            return ParseResult::Invalid(used);
        }
        let event = if final_byte == b'M' {
            InputEvent::MousePress {
                button: numbers[0].min(u32::from(u8::MAX)) as u8,
                y: numbers[2] as usize,
            }
        } else {
            InputEvent::MouseRelease
        };
        return ParseResult::Event(event, used);
    }

    if final_byte == b'R'
        && let Ok(text) = std::str::from_utf8(sequence)
        && let Some(row) = text
            .split(';')
            .next()
            .and_then(|part| part.parse::<usize>().ok())
    {
        return ParseResult::Event(InputEvent::CursorPosition { row }, used);
    }

    ParseResult::Event(InputEvent::Other, used)
}

fn plan_summary(plan: &TransactionPlan) -> String {
    let installs = plan
        .actions
        .iter()
        .filter(|action| action.kind == PlanActionKind::Install)
        .count();
    let upgrades = plan
        .actions
        .iter()
        .filter(|action| action.kind == PlanActionKind::Upgrade)
        .count();
    let downgrades = plan
        .actions
        .iter()
        .filter(|action| action.kind == PlanActionKind::Downgrade)
        .count();
    let reinstalls = plan
        .actions
        .iter()
        .filter(|action| action.kind == PlanActionKind::Reinstall)
        .count();
    let removals = plan
        .actions
        .iter()
        .filter(|action| action.kind == PlanActionKind::Remove)
        .count();

    let mut summary = Vec::new();
    push_count(&mut summary, installs, "install", "installs");
    push_count(&mut summary, upgrades, "upgrade", "upgrades");
    push_count(&mut summary, downgrades, "downgrade", "downgrades");
    push_count(&mut summary, reinstalls, "reinstall", "reinstalls");
    push_count(&mut summary, removals, "removal", "removals");
    summary.join(", ")
}

impl Printer {
    fn print_table(&self, headers: &[&str], rows: &[Vec<String>]) {
        print_table_with_style(self.table_style, headers, rows);
    }

    fn prompt_marker(&self, name: &str, stderr: bool) {
        if !self.prompt_ids {
            return;
        }
        let marker = format!("{name}={}", prompt_id(name));
        if stderr {
            eprintln!("{marker}");
        } else {
            println!("{marker}");
        }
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

fn write_table_row<W: Write>(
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

fn write_table_rule<W: Write>(out: &mut W, widths: &[usize], style: TableStyle) -> io::Result<()> {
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

fn process_services(processes: &[ProcessInfo]) -> Vec<String> {
    let mut services: Vec<String> = processes
        .iter()
        .map(|process| process.service.trim())
        .filter(|service| !service.is_empty())
        .map(str::to_string)
        .collect();
    services.sort();
    services.dedup();
    services
}

fn file_label(file: &ProcessFile) -> String {
    let mut label = file.path.clone();
    if file.deleted {
        label.push_str(" (deleted)");
    }
    if let Some(package) = &file.package {
        label.push_str(&format!(" [{package}]"));
    }
    label
}

fn print_reboot_required() {
    println!("Since the last system boot core libraries or services have been updated.");
    println!("Reboot is suggested to ensure that your system benefits from these updates.");
}

fn push_count(parts: &mut Vec<String>, count: usize, singular: &str, plural: &str) {
    if count > 0 {
        parts.push(format!(
            "{count} {}",
            if count == 1 { singular } else { plural }
        ));
    }
}

fn yes_no(value: bool) -> String {
    if value { "Yes".into() } else { "No".into() }
}

fn capitalize(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn human_signed_bytes(bytes: i64) -> String {
    if bytes < 0 {
        format!("-{}", human_bytes(bytes.unsigned_abs()))
    } else {
        human_bytes(bytes as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependency_plan(count: usize) -> TransactionPlan {
        let actions = (0..count)
            .map(|index| PlanAction {
                kind: PlanActionKind::Install,
                name: format!("dep{index}"),
                arch: "x86_64".to_string(),
                repo: "repo-oss".to_string(),
                version_before: None,
                version_after: Some("1.0-1".to_string()),
                requested: false,
            })
            .collect();
        TransactionPlan {
            id: "plan-1".to_string(),
            actions,
            download_bytes: 0,
            install_bytes: 0,
            warnings: Vec::new(),
            licenses: Vec::new(),
        }
    }

    #[test]
    fn inline_plan_lines_collapse_and_expand_dependency_group() {
        let printer = Printer::new(false, 0, false);
        let plan = dependency_plan(15);
        let summary = plan_summary(&plan);

        let lines = printer.inline_plan_lines(&plan, &summary, &[false]);
        assert!(lines.iter().any(|line| line.plain.contains("… and 3 more")));
        assert!(lines.iter().any(|line| line.click_group == Some(0)));

        let lines = printer.inline_plan_lines(&plan, &summary, &[true]);
        assert!(!lines.iter().any(|line| line.plain.contains("more")));
        assert!(lines.iter().any(|line| line.plain.contains("dep14")));
    }

    #[test]
    fn auto_agrees_with_licenses_only_when_requested() {
        let package = LicensePackage {
            name: "demo".to_string(),
            kind: PackageKind::Package,
            product: false,
            requires_acceptance: true,
            display_name: String::new(),
        };
        assert!(!license_auto_agreed(&package, false, false));
        assert!(license_auto_agreed(&package, true, false));
        assert!(!license_auto_agreed(&package, false, true));

        let product = LicensePackage {
            name: "openSUSE".to_string(),
            kind: PackageKind::Product,
            product: true,
            requires_acceptance: true,
            display_name: "openSUSE Tumbleweed".to_string(),
        };
        assert!(license_auto_agreed(&product, false, true));
        assert!(license_auto_agreed(&product, true, false));
        assert!(!license_auto_agreed(&product, false, false));
    }

    #[test]
    fn parses_signing_key_choices() {
        assert_eq!(parse_key_choice("r", true), Some(KeyTrust::Reject));
        assert_eq!(parse_key_choice("reject", true), Some(KeyTrust::Reject));
        assert_eq!(parse_key_choice("t", true), Some(KeyTrust::Temporarily));
        assert_eq!(
            parse_key_choice("temporary", true),
            Some(KeyTrust::Temporarily)
        );
        assert_eq!(parse_key_choice("a", true), Some(KeyTrust::Always));
        assert_eq!(parse_key_choice("always", true), Some(KeyTrust::Always));
        assert_eq!(parse_key_choice(" t ", true), Some(KeyTrust::Temporarily));
        assert_eq!(parse_key_choice("t", false), None);
        assert_eq!(parse_key_choice("a", false), Some(KeyTrust::Always));
        assert_eq!(parse_key_choice("", true), None);
        assert_eq!(parse_key_choice("maybe", true), None);
    }

    #[test]
    fn groups_key_fingerprints() {
        assert_eq!(group_fingerprint("ABCDEF01"), "ABCD EF01");
        assert_eq!(group_fingerprint("ABCDEF"), "ABCD EF");
    }

    #[test]
    fn maps_click_row_to_inline_expand_target() {
        let lines = vec![
            PlanLine::plain("header".into(), "header".into()),
            PlanLine::clickable("… 3 more".into(), "… 3 more".into(), 0),
            PlanLine::blank(),
            PlanLine::plain("size".into(), "size".into()),
        ];
        let target = click_target_at(&lines, 10, 7, 80).expect("clicked row maps to line");
        assert_eq!(target.line_index, 1);
        assert_eq!(target.group, 0);
        assert_eq!(target.row_start, 7);
        assert!(click_target_at(&lines, 10, 8, 80).is_none());
    }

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

    #[test]
    fn prompt_ids_match_zypper() {
        assert_eq!(PROMPT_IDS.len(), 25);
        assert_eq!(prompt_id(PROMPT_INST_REMOVE_CONTINUE), 0);
        assert_eq!(prompt_id(PROMPT_DEP_RESOLVE), 1);
        assert_eq!(prompt_id(PROMPT_LICENSE_AGREE), 10);
        assert_eq!(prompt_id(PROMPT_GPG_KEY_TRUST), 14);
        assert_eq!(prompt_id("PROMPT_YN_RUN_SEARCH_PACKAGES"), 25);
    }

    #[test]
    fn parses_sgr_mouse_and_cursor_report_events() {
        let ParseResult::Event(InputEvent::MousePress { button, y }, used) =
            parse_event(b"\x1b[<0;12;5M")
        else {
            panic!("expected mouse press");
        };
        assert_eq!(button, 0);
        assert_eq!(y, 5);
        assert_eq!(used, b"\x1b[<0;12;5M".len());

        let ParseResult::Event(InputEvent::CursorPosition { row }, used) =
            parse_event(b"\x1b[12;1R")
        else {
            panic!("expected cursor position");
        };
        assert_eq!(row, 12);
        assert_eq!(used, b"\x1b[12;1R".len());
    }
}
