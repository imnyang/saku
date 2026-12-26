use std::time::{Duration, Instant};

use serde::Serialize;

use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};

use super::helpers::{capitalize, human_bytes, human_signed_bytes};
use super::printer::Printer;
use super::table::{display_cols, pad_to_width};
use crate::backend::{
    CommitReport, Event, EventSink, KeyTrust, PlanActionKind, RefreshReport, RepoRefresh,
    SigningKey,
};
use crate::xmlout;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProgressKind {
    Download,
    Install,
    Remove,
    Refresh,
}

/// State of a running refresh.
pub(super) struct RefreshView {
    started: Instant,
    pending: Vec<String>,
    total: usize,
    alias_width: usize,
    downloaded: Option<(u64, u64)>,
}

impl RefreshView {
    /// What is still being worked on, for the status line.
    fn message(&self, dot: &str) -> String {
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
                " {dot} {} / {}",
                human_bytes(received),
                human_bytes(total)
            ));
        }
        message
    }
}

#[derive(Serialize)]
struct RefreshOut<'a> {
    refresh: &'a RefreshReport,
}

fn action_progress_label(kind: PlanActionKind) -> (&'static str, &'static str) {
    match kind {
        PlanActionKind::Install => ("Installing", "36"),
        PlanActionKind::Upgrade => ("Upgrading", "36"),
        PlanActionKind::Downgrade => ("Downgrading", "33"),
        PlanActionKind::Reinstall => ("Reinstalling", "36"),
        PlanActionKind::Remove => ("Removing", "31"),
    }
}

fn format_reboot_banner(unicode: bool, color: bool) -> String {
    let icon = if unicode { "⚠" } else { "[!]" };
    let text = format!(
        "{icon} Reboot required to complete the update (kernel or core libraries were updated)."
    );
    if color {
        format!("\x1b[1;33m{text}\x1b[0m")
    } else {
        text
    }
}

impl Printer {
    pub fn commit(&mut self, report: &CommitReport) {
        let elapsed = self.commit_started.take().map(|start| start.elapsed());
        self.flush_pending_install();
        self.flush_pending_remove();
        self.finish_progress();
        self.active_downloads.clear();
        self.reset_commit_progress();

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
            self.note(format_reboot_banner(self.unicode, self.color));
        }
    }

    /// Set up the install progress bar before a commit.
    pub fn commit_started(&mut self, total: usize) {
        if !self.quiet && !self.xml {
            self.commit_started = Some(Instant::now());
        }
        self.active_downloads.clear();
        self.reset_commit_progress();
        self.commit_total = total;
    }

    fn reset_commit_progress(&mut self) {
        self.commit_total = 0;
        self.commit_action_current = 0;
        self.finished_downloads.clear();
        self.commit_install_last = None;
        self.commit_install_started = None;
        self.commit_remove_last = None;
        self.commit_remove_started = None;
    }

    fn flush_pending_install(&mut self) {
        if let (Some((current, name)), Some(started)) = (
            self.commit_install_last.as_ref(),
            self.commit_install_started.take(),
        ) {
            let detail = if name.is_empty() { "package" } else { name };
            let elapsed = format!(" ({:.1}s)", started.elapsed().as_secs_f64());
            let progress = if self.commit_total > 0 {
                format!(" ({current}/{})", self.commit_total)
            } else {
                String::new()
            };
            let line = format!(
                "{}: {detail}{progress}{}",
                self.paint("32", "Installed"),
                self.dim(&elapsed)
            );
            self.print_above_progress(&line);
        }
    }

    fn flush_pending_remove(&mut self) {
        if let (Some((current, name)), Some(started)) = (
            self.commit_remove_last.as_ref(),
            self.commit_remove_started.take(),
        ) {
            let detail = if name.is_empty() { "package" } else { name };
            let elapsed = format!(" ({:.1}s)", started.elapsed().as_secs_f64());
            let progress = if self.commit_total > 0 {
                format!(" ({current}/{})", self.commit_total)
            } else {
                String::new()
            };
            let line = format!(
                "{}: {detail}{progress}{}",
                self.paint("31", "Removed"),
                self.dim(&elapsed)
            );
            self.print_above_progress(&line);
        }
    }

    fn print_above_progress(&self, line: &str) {
        if let Some(multi) = &self.download_multi {
            multi.suspend(|| eprintln!("{line}"));
        } else if let Some(bar) = &self.progress_bar {
            bar.suspend(|| eprintln!("{line}"));
        } else {
            eprintln!("{line}");
        }
    }

    fn commit_action_line(
        &self,
        action: &str,
        detail: &str,
        current: usize,
        total: usize,
        color: &str,
    ) {
        let progress = if total > 0 {
            format!(" ({current}/{total})")
        } else {
            String::new()
        };
        let line = format!("{}: {detail}{progress}", self.paint(color, action));
        self.print_above_progress(&line);
    }

    pub(crate) fn finish_progress(&mut self) {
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

    fn download_row_style(&self, with_bar: bool) -> ProgressStyle {
        let template = match (with_bar, self.color) {
            (true, true) => "{spinner:.green}   {msg} [{bar:20.green/blue}] {bytes}/{total_bytes}",
            (true, false) => "{spinner}   {msg} [{bar:20}] {bytes}/{total_bytes}",
            (false, true) => "{spinner:.green}   {msg}",
            (false, false) => "{spinner}   {msg}",
        };
        ProgressStyle::with_template(template)
            .expect("valid progress row template")
            .progress_chars("=>-")
    }

    fn add_download_row(&mut self, name: &str) {
        let Some(multi) = &self.download_multi else {
            return;
        };
        if self.progress_kind != Some(ProgressKind::Download) {
            return;
        }
        if self.download_rows.iter().any(|(active, _)| active == name) {
            return;
        }
        let row = ProgressBar::with_draw_target(None, ProgressDrawTarget::hidden());
        row.set_style(self.download_row_style(false));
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
        if self.progress {
            let bar = ProgressBar::new(view.total as u64);
            let template = if self.color {
                "{spinner:.cyan} {pos}/{len} {wide_msg:.dim}"
            } else {
                "{spinner} {pos}/{len} {wide_msg}"
            };
            bar.set_style(ProgressStyle::with_template(template).expect("valid progress template"));
            bar.set_message(view.message(self.dot()));
            bar.enable_steady_tick(Duration::from_millis(100));
            self.progress_bar = Some(bar);
            self.progress_kind = Some(ProgressKind::Refresh);
        }
        self.refresh = Some(view);
    }

    fn refreshed(&mut self, repo: &RepoRefresh) {
        let (width, total, pending_len) = match &mut self.refresh {
            Some(view) => {
                view.pending.retain(|alias| *alias != repo.alias);
                (view.alias_width, view.total, view.pending.len())
            }
            None => (0, 0, 0),
        };
        let alias = pad_to_width(&repo.alias, width);

        let packages = match repo.packages {
            1 => "1 package".to_string(),
            count => format!("{count} packages"),
        };
        let delta = match repo.updated_packages {
            1 => "(1 updated)".to_string(),
            count => format!("({count} updated)"),
        };

        let marker_width =
            display_cols(self.success_marker()).max(display_cols(self.failure_marker()));
        let status_width = 10; // width of "up to date"
        let (marker, status, detail, color) = match &repo.error {
            Some(_) => (self.failure_marker(), "failed", String::new(), Some("31")),
            None if repo.updated => (
                self.success_marker(),
                "updated",
                format!("{packages} {}", self.green(&delta)),
                Some("32"),
            ),
            None => (
                self.success_marker(),
                "up to date",
                self.dim(&format!("{packages} {delta}")),
                None,
            ),
        };
        let marker_padded = format!(
            "{marker}{}",
            " ".repeat(marker_width.saturating_sub(display_cols(marker)))
        );
        let marker = match color {
            Some(code) => self.paint(code, &marker_padded),
            None => self.dim(&marker_padded),
        };
        let status_padded = pad_to_width(status, status_width);
        let status = match color {
            Some(code) => self.paint(code, &status_padded),
            None => self.dim(&status_padded),
        };
        let mut line = if repo.error.is_some() {
            format!("{marker} {alias}  {status}")
        } else {
            format!("{marker} {alias}  {status}  {detail}")
        };
        if let Some(error) = &repo.error {
            let indent = " ".repeat(marker_width + 1 + width + 2 + status_width + 2);
            let error = error.trim().replace('\n', &format!("\n{indent}"));
            line.push_str(&format!("\n{indent}{}", self.paint("31", &error)));
        }
        match (&self.progress_bar, &self.refresh) {
            (Some(bar), Some(view)) => {
                bar.suspend(|| println!("{line}"));
                bar.set_position((total - pending_len) as u64);
                bar.set_message(view.message(self.dot()));
            }
            _ => println!("{line}"),
        }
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
        let dot = self.dot();
        if let (Some(bar), Some(view)) = (&self.progress_bar, &mut self.refresh) {
            match event {
                Event::DownloadProgress {
                    received, total, ..
                } => {
                    view.downloaded = Some((*received, *total));
                    bar.set_message(view.message(dot));
                    return;
                }
                Event::DownloadFileStarted { .. }
                | Event::DownloadFileFinished { .. }
                | Event::DownloadFileProgress { .. } => return,
                _ => {}
            }
        }

        match event {
            Event::RefreshStarted { aliases } => self.refresh_started(aliases),
            Event::Refreshed(repo) => self.refreshed(repo),
            Event::DownloadFileStarted { name } => {
                if !self.progress {
                    return;
                }
                self.active_downloads.push(name.clone());
                self.add_download_row(name);
            }
            Event::DownloadFileProgress {
                name,
                received,
                total,
            } => {
                if !self.progress {
                    return;
                }
                let Some(index) = self
                    .download_rows
                    .iter()
                    .rposition(|(active, _)| active == name)
                else {
                    return;
                };
                let row = &self.download_rows[index].1;
                if *total > 0 {
                    if row.length().is_none() {
                        row.set_style(self.download_row_style(true));
                    }
                    row.set_length(*total);
                    row.set_position((*received).min(*total));
                } else {
                    row.set_message(format!("{name} ({})", human_bytes(*received)));
                }
            }
            Event::DownloadFileFinished { name } => {
                if self.progress {
                    if let Some(index) = self
                        .active_downloads
                        .iter()
                        .rposition(|active| active == name)
                    {
                        self.active_downloads.remove(index);
                    }
                    self.remove_download_row(name);
                }
                if self.commit_started.is_some() && self.finished_downloads.insert(name.clone()) {
                    let line = format!("{}: {name}", self.paint("32", "Downloaded"));
                    self.print_above_progress(&line);
                }
            }
            Event::DownloadProgress {
                received, total, ..
            } => {
                if !self.progress || *total == 0 {
                    return;
                }
                if self.progress_kind != Some(ProgressKind::Download) {
                    self.finish_progress();
                    let multi = MultiProgress::new();
                    let bar =
                        ProgressBar::with_draw_target(Some(*total), ProgressDrawTarget::hidden());
                    let template = if self.color {
                        "{spinner:.green} downloading [{bar:30.green/blue}] \
                         {bytes}/{total_bytes} ({bytes_per_sec}, eta {eta})"
                    } else {
                        "{spinner} downloading [{bar:30}] \
                         {bytes}/{total_bytes} ({bytes_per_sec}, eta {eta})"
                    };
                    bar.set_style(
                        ProgressStyle::with_template(template)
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
                if *total > 0 {
                    self.commit_total = *total;
                }
                let new_action =
                    self.commit_install_last.as_ref() != Some(&(*current, name.clone()));
                if new_action {
                    self.flush_pending_install();
                    self.commit_install_last = Some((*current, name.clone()));
                    self.commit_install_started = Some(Instant::now());
                }
                if self.progress_kind != Some(ProgressKind::Install) {
                    self.finish_progress();
                }
                if !self.progress {
                    if new_action {
                        let detail = if name.is_empty() { "package" } else { name };
                        self.commit_action_line("Installing", detail, *current, *total, "36");
                    }
                    if *percent >= 100 {
                        self.flush_pending_install();
                    }
                    return;
                }
                if self.progress_kind != Some(ProgressKind::Install) {
                    let bar = ProgressBar::new((*total).max(1) as u64);
                    let template = if self.color {
                        "{spinner:.cyan} installing{msg} [{bar:30.cyan/blue}] {pos}/{len} ({elapsed})"
                    } else {
                        "{spinner} installing{msg} [{bar:30}] {pos}/{len} ({elapsed})"
                    };
                    bar.set_style(
                        ProgressStyle::with_template(template)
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
                if *percent >= 100 {
                    self.flush_pending_install();
                }
            }
            Event::RemoveProgress {
                percent,
                current,
                total,
                name,
            } => {
                if *total > 0 {
                    self.commit_total = *total;
                }
                let new_action =
                    self.commit_remove_last.as_ref() != Some(&(*current, name.clone()));
                if new_action {
                    self.flush_pending_remove();
                    self.commit_remove_last = Some((*current, name.clone()));
                    self.commit_remove_started = Some(Instant::now());
                }
                if self.progress_kind != Some(ProgressKind::Remove) {
                    self.finish_progress();
                }
                if !self.progress {
                    if new_action {
                        let detail = if name.is_empty() { "package" } else { name };
                        self.commit_action_line("Removing", detail, *current, *total, "31");
                    }
                    if *percent >= 100 {
                        self.flush_pending_remove();
                    }
                    return;
                }
                if self.progress_kind != Some(ProgressKind::Remove) {
                    let bar = ProgressBar::new((*total).max(1) as u64);
                    let template = if self.color {
                        "{spinner:.red} removing{msg} [{bar:30.red/blue}] {pos}/{len} ({elapsed})"
                    } else {
                        "{spinner} removing{msg} [{bar:30}] {pos}/{len} ({elapsed})"
                    };
                    bar.set_style(
                        ProgressStyle::with_template(template)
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
                if *percent >= 100 {
                    self.flush_pending_remove();
                }
            }
            Event::Committing {
                kind,
                name,
                version,
            } => {
                self.commit_action_current += 1;
                let current = self.commit_action_current;
                let total = self.commit_total;
                let (action, color) = action_progress_label(*kind);
                let detail = if version.is_empty() {
                    name.clone()
                } else {
                    format!("{name} {version}")
                };
                self.commit_action_line(action, &detail, current, total, color);
                if self.verbose > 0 {
                    eprintln!("{} {name} {version}...", capitalize(kind.verb()));
                }
            }
            Event::Committed { kind, name } => {
                if self.verbose > 0 {
                    eprintln!("{} {name} done.", capitalize(kind.verb()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_complete_progress_events_do_not_restart_action() {
        let mut printer = Printer::new(false, 0, false);
        printer.commit_started(1);

        let install_done = Event::InstallProgress {
            percent: 100,
            current: 1,
            total: 1,
            name: "saku".to_string(),
        };
        printer.emit(&install_done);
        assert_eq!(printer.commit_install_last, Some((1, "saku".to_string())));
        assert!(printer.commit_install_started.is_none());

        printer.emit(&install_done);
        assert_eq!(printer.commit_install_last, Some((1, "saku".to_string())));
        assert!(printer.commit_install_started.is_none());

        let remove_done = Event::RemoveProgress {
            percent: 100,
            current: 1,
            total: 1,
            name: "saku".to_string(),
        };
        printer.emit(&remove_done);
        assert_eq!(printer.commit_remove_last, Some((1, "saku".to_string())));
        assert!(printer.commit_remove_started.is_none());

        printer.emit(&remove_done);
        assert_eq!(printer.commit_remove_last, Some((1, "saku".to_string())));
        assert!(printer.commit_remove_started.is_none());
    }

    #[test]
    fn formats_reboot_banner_with_unicode_and_ascii_fallback() {
        assert!(format_reboot_banner(true, false).starts_with("⚠ "));
        assert!(format_reboot_banner(false, false).starts_with("[!] "));
        assert!(format_reboot_banner(true, true).starts_with("\x1b[1;33m"));
    }
}
