use std::io::{self, Write};

use super::helpers::{human_bytes, human_signed_bytes, push_count};
use super::input::{InputEvent, InputReader, PromptSession, query_cursor_position, terminal_size};
use super::printer::Printer;
use super::prompt::PROMPT_INST_REMOVE_CONTINUE;
use super::table::display_cols;
use crate::backend::{PlanAction, PlanActionKind, TransactionPlan};
use crate::error::Result;
use crate::xmlout;

const ACTION_PREVIEW_LIMIT: usize = 12;

struct PlanGroup<'a> {
    title: &'static str,
    actions: Vec<&'a PlanAction>,
    limit: usize,
    show_repo: bool,
}

pub(super) struct InlinePlanState {
    show_all: Vec<bool>,
    selected: Option<usize>,
}

struct PlanLine {
    styled: String,
    plain: String,
    click_group: Option<usize>,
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
        self.plain
            .split('\n')
            .map(|segment| {
                let cols = display_cols(segment);
                if cols == 0 { 1 } else { cols.div_ceil(width) }
            })
            .sum()
    }
}

struct ClickTarget {
    group: usize,
}

fn move_selection(selected: &mut Option<usize>, toggleable: &[usize], delta: isize) {
    if toggleable.is_empty() {
        return;
    }
    let current = selected
        .and_then(|group| toggleable.iter().position(|&item| item == group))
        .unwrap_or(0) as isize;
    let length = toggleable.len() as isize;
    let next = (current + delta).rem_euclid(length) as usize;
    *selected = Some(toggleable[next]);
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
                return Some(ClickTarget { group });
            }
        }
        rows_below = total;
    }
    None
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
            let groups = self.inline_groups(plan);
            let selected = groups
                .iter()
                .position(|group| group.actions.len() > group.limit);
            let state = InlinePlanState {
                show_all: vec![false; groups.len()],
                selected,
            };
            let lines = self.inline_plan_lines(plan, &summary, &state.show_all, state.selected);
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
                    "Download {} {} Disk {}",
                    human_bytes(plan.download_bytes),
                    self.dot(),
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
        selected: Option<usize>,
    ) -> Vec<PlanLine> {
        let mut lines = Vec::new();
        let header_plain = format!("Transaction plan: {summary}");
        lines.push(PlanLine::plain(
            self.bold(&header_plain),
            header_plain.clone(),
        ));
        lines.push(PlanLine::blank());

        let groups = self.inline_groups(plan);
        let has_toggleable = groups.iter().any(|group| group.actions.len() > group.limit);
        for (group_index, group) in groups.iter().enumerate() {
            let toggleable = group.actions.len() > group.limit;
            let is_selected = toggleable && selected == Some(group_index);
            let plain_prefix = if is_selected {
                format!("{} ", self.pointer())
            } else {
                "  ".to_string()
            };
            let styled_prefix = if is_selected {
                format!("{} ", self.bold_cyan(self.pointer()))
            } else {
                "  ".to_string()
            };
            let group_header = format!("{plain_prefix}{} ({})", group.title, group.actions.len());
            let styled_header = format!(
                "{styled_prefix}{} {}",
                if is_selected {
                    self.bold_cyan(group.title)
                } else {
                    self.bold(group.title)
                },
                self.dim(&format!("({})", group.actions.len()))
            );
            lines.push(if toggleable {
                PlanLine::clickable(styled_header, group_header, group_index)
            } else {
                PlanLine::plain(styled_header, group_header)
            });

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
                    "  {} and {} more (click to expand)",
                    self.ellipsis(),
                    group.actions.len() - shown
                );
                let styled = self.paint_styled(self.color, "36", &plain);
                lines.push(PlanLine::clickable(styled, plain, group_index));
            }
            lines.push(PlanLine::blank());
        }

        if plan.download_bytes > 0 || plan.install_bytes != 0 {
            let plain = format!(
                "Download {} {} Disk {}",
                human_bytes(plan.download_bytes),
                self.dot(),
                human_signed_bytes(plan.install_bytes)
            );
            lines.push(PlanLine::plain(self.dim(&plain), plain));
        }
        for warning in &plan.warnings {
            let plain = format!("warning: {warning}");
            lines.push(PlanLine::plain(plain.clone(), plain));
        }
        if has_toggleable {
            let arrows = if self.unicode() { "↑/↓" } else { "Up/Down" };
            let plain = format!(
                "{} Click or {arrows} + Space toggles groups {} a toggles all {} q cancels {} y/N confirms",
                self.pointer(),
                self.dot(),
                self.dot(),
                self.dot()
            );
            lines.push(PlanLine::plain(self.dim(&plain), plain));
        }
        lines
    }

    fn inline_rows(lines: &[PlanLine], width: usize) -> usize {
        lines.iter().map(|line| line.rows(width)).sum()
    }

    fn redraw_inline_lines(prev_rows: usize, lines: &[PlanLine]) -> Result<()> {
        let mut out = String::new();
        if prev_rows > 0 {
            out.push_str(&format!("\x1b[{prev_rows}A"));
        }
        out.push_str("\r\x1b[J");
        for line in lines {
            out.push_str(&line.styled);
            out.push('\n');
        }
        print!("{out}");
        io::stdout().flush()?;
        Ok(())
    }

    fn toggleable_groups(&self, plan: &TransactionPlan) -> Vec<usize> {
        self.inline_groups(plan)
            .iter()
            .enumerate()
            .filter(|(_, group)| group.actions.len() > group.limit)
            .map(|(index, _)| index)
            .collect()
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
        let toggleable = self.toggleable_groups(plan);
        let mut lines = self.inline_plan_lines(plan, &summary, &state.show_all, state.selected);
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
                    if input.is_empty() && ch == ' ' {
                        if let Some(group) = state.selected {
                            let prev_rows = Self::inline_rows(&lines, terminal_size().0);
                            state.show_all[group] = !state.show_all[group];
                            lines = self.inline_plan_lines(
                                plan,
                                &summary,
                                &state.show_all,
                                state.selected,
                            );
                            Self::redraw_inline_lines(prev_rows, &lines)?;
                            prompt_row = None;
                        }
                        continue;
                    }
                    if input.is_empty() && ch == 'a' {
                        let prev_rows = Self::inline_rows(&lines, terminal_size().0);
                        let expand = !state.show_all.iter().all(|expanded| *expanded);
                        state.show_all.fill(expand);
                        lines =
                            self.inline_plan_lines(plan, &summary, &state.show_all, state.selected);
                        Self::redraw_inline_lines(prev_rows, &lines)?;
                        prompt_row = None;
                        continue;
                    }
                    if input.is_empty() && ch == 'j' {
                        let prev_rows = Self::inline_rows(&lines, terminal_size().0);
                        move_selection(&mut state.selected, &toggleable, 1);
                        lines =
                            self.inline_plan_lines(plan, &summary, &state.show_all, state.selected);
                        Self::redraw_inline_lines(prev_rows, &lines)?;
                        prompt_row = None;
                        continue;
                    }
                    if input.is_empty() && ch == 'k' {
                        let prev_rows = Self::inline_rows(&lines, terminal_size().0);
                        move_selection(&mut state.selected, &toggleable, -1);
                        lines =
                            self.inline_plan_lines(plan, &summary, &state.show_all, state.selected);
                        Self::redraw_inline_lines(prev_rows, &lines)?;
                        prompt_row = None;
                        continue;
                    }
                    if input.is_empty() && ch == 'q' {
                        print!("\r\n");
                        io::stdout().flush()?;
                        return Ok(Some(false));
                    }
                    input.push(ch);
                }
                InputEvent::Backspace => {
                    input.pop();
                }
                InputEvent::Up if input.is_empty() => {
                    let prev_rows = Self::inline_rows(&lines, terminal_size().0);
                    move_selection(&mut state.selected, &toggleable, -1);
                    lines = self.inline_plan_lines(plan, &summary, &state.show_all, state.selected);
                    Self::redraw_inline_lines(prev_rows, &lines)?;
                    prompt_row = None;
                }
                InputEvent::Down if input.is_empty() => {
                    let prev_rows = Self::inline_rows(&lines, terminal_size().0);
                    move_selection(&mut state.selected, &toggleable, 1);
                    lines = self.inline_plan_lines(plan, &summary, &state.show_all, state.selected);
                    Self::redraw_inline_lines(prev_rows, &lines)?;
                    prompt_row = None;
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
                            let prev_rows = Self::inline_rows(&lines, width);
                            state.show_all[target.group] = !state.show_all[target.group];
                            state.selected = Some(target.group);
                            lines = self.inline_plan_lines(
                                plan,
                                &summary,
                                &state.show_all,
                                state.selected,
                            );
                            Self::redraw_inline_lines(prev_rows, &lines)?;
                            prompt_row = None;
                        }
                    }
                }
                InputEvent::Resize => {
                    let prev_rows = Self::inline_rows(&lines, terminal_size().0);
                    Self::redraw_inline_lines(prev_rows, &lines)?;
                    prompt_row = None;
                }
                InputEvent::MouseRelease
                | InputEvent::Other
                | InputEvent::Up
                | InputEvent::Down => {}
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
                    "{} and {} more (use --details to show all)",
                    self.ellipsis(),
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
            (Some(before), Some(after)) if before != after => {
                format!("{before} {} {after}", self.version_arrow())
            }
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

        let lines = printer.inline_plan_lines(&plan, &summary, &[false], Some(0));
        assert!(lines.iter().any(|line| {
            line.plain
                .contains(&format!("{} and 3 more", printer.ellipsis()))
        }));
        assert!(lines.iter().any(|line| line.click_group == Some(0)));

        let lines = printer.inline_plan_lines(&plan, &summary, &[true], Some(0));
        assert!(!lines.iter().any(|line| line.plain.contains("more")));
        assert!(lines.iter().any(|line| line.plain.contains("dep14")));
    }
    #[test]
    fn moves_inline_selection_among_toggleable_groups() {
        let mut selected = Some(0);
        move_selection(&mut selected, &[0, 2], 1);
        assert_eq!(selected, Some(2));
        move_selection(&mut selected, &[0, 2], 1);
        assert_eq!(selected, Some(0));
        move_selection(&mut selected, &[0, 2], -1);
        assert_eq!(selected, Some(2));
    }

    #[test]
    fn inline_plan_marks_toggleable_group_and_hint() {
        let printer = Printer::new(false, 0, false);
        let plan = dependency_plan(15);
        let summary = plan_summary(&plan);
        let lines = printer.inline_plan_lines(&plan, &summary, &[false], Some(0));
        let header = lines
            .iter()
            .find(|line| line.plain.contains("Dependencies & recommendations"))
            .expect("group header");
        assert!(
            header.plain.starts_with(printer.pointer()),
            "{}",
            header.plain
        );
        assert!(header.click_group.is_some());
        assert!(
            lines
                .iter()
                .any(|line| line.plain.contains("Space toggles"))
        );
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
        assert_eq!(target.group, 0);
        assert!(click_target_at(&lines, 10, 8, 80).is_none());
    }

    #[test]
    fn counts_multiline_and_wrapped_plan_rows() {
        let line = PlanLine::plain(
            "warning: first\nsecond".into(),
            "warning: first\nsecond".into(),
        );
        assert_eq!(line.rows(80), 2);
        assert_eq!(line.rows(10), 3);
    }
}
