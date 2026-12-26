use std::io::{self, IsTerminal, Write};

use super::input::{InputEvent, InputReader, RawMode, terminal_size};
use super::printer::Printer;
use super::table::display_cols;
use crate::backend::{
    KeyTrust, LicenseAgreement, LicensePackage, PackageKind, ResolverProblem, SigningKey,
};
use crate::error::{Error, Result};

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

impl Printer {
    pub(super) fn prompt_marker(&self, name: &str, stderr: bool) {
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

struct MenuOption {
    label: String,
    shortcuts: Vec<char>,
    details: Vec<String>,
}

struct MenuLine {
    plain: String,
    styled: String,
}

fn style_solution_text(printer: &Printer, text: &str, selected: bool) -> String {
    if selected {
        return printer.bold_cyan(text);
    }
    if !printer.color {
        return text.to_string();
    }
    const PATTERNS: [(&str, &str); 5] = [
        ("architecture change", "33"),
        ("deinstallation", "31"),
        ("keep obsolete", "33"),
        ("install", "32"),
        ("vendor", "33"),
    ];
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(text.len() + 16);
    let mut i = 0;
    while i < text.len() {
        let mut matched = None;
        for (pat, code) in PATTERNS {
            if lower[i..].starts_with(pat) {
                let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let after = i + pat.len();
                let after_ok = after == bytes.len() || !bytes[after].is_ascii_alphanumeric();
                if before_ok && after_ok {
                    matched = Some((pat.len(), code));
                    break;
                }
            }
        }
        if let Some((len, code)) = matched {
            out.push_str(&printer.paint(code, &text[i..i + len]));
            i += len;
        } else {
            let ch = text[i..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn render_menu_options(
    printer: &Printer,
    options: &[MenuOption],
    selected: usize,
) -> Vec<MenuLine> {
    let mut lines = Vec::new();
    for (index, option) in options.iter().enumerate() {
        let pointer = if index == selected {
            printer.pointer()
        } else {
            " "
        };
        for (line_index, part) in option.label.split('\n').enumerate() {
            let plain = if line_index == 0 {
                format!("{pointer} {part}")
            } else {
                format!("  {part}")
            };
            let styled = style_solution_text(printer, &plain, index == selected);
            lines.push(MenuLine { plain, styled });
        }
        for detail in &option.details {
            for part in detail.split('\n') {
                lines.push(MenuLine {
                    plain: format!("    {part}"),
                    styled: format!("    {}", printer.dim(part)),
                });
            }
        }
    }
    let controls = if printer.unicode() {
        format!(
            "↑/↓ select {} Enter confirm {} q cancel",
            printer.dot(),
            printer.dot()
        )
    } else {
        format!(
            "Up/Down select {} Enter confirm {} q cancel",
            printer.dot(),
            printer.dot()
        )
    };
    lines.push(MenuLine {
        plain: format!("  {controls}"),
        styled: format!("  {}", printer.dim(&controls)),
    });
    lines
}

fn rendered_row_count(lines: &[MenuLine], width: usize) -> usize {
    let width = width.max(1);
    lines
        .iter()
        .map(|line| {
            let cols = display_cols(&line.plain);
            if cols == 0 { 1 } else { cols.div_ceil(width) }
        })
        .sum()
}

fn run_menu(
    printer: &Printer,
    intro: &[String],
    options: &[MenuOption],
) -> io::Result<Option<usize>> {
    if options.is_empty() {
        return Ok(None);
    }
    let _raw = RawMode::enter()?;
    let mut reader = InputReader::new();
    let mut err = io::stderr();
    for line in intro {
        writeln!(err, "{line}")?;
    }
    let mut selected = 0usize;
    let mut lines = render_menu_options(printer, options, selected);
    for line in &lines {
        writeln!(err, "{}", line.styled)?;
    }
    let mut rendered_rows = rendered_row_count(&lines, terminal_size().0);
    err.flush()?;

    loop {
        match reader.next_event()? {
            InputEvent::Up => {
                selected = (selected + options.len().saturating_sub(1)) % options.len();
            }
            InputEvent::Down => {
                selected = (selected + 1) % options.len();
            }
            InputEvent::Char(ch) => {
                let lower = ch.to_ascii_lowercase();
                if lower == 'q' {
                    return Ok(None);
                }
                if let Some(index) = options
                    .iter()
                    .position(|option| option.shortcuts.contains(&lower))
                {
                    selected = index;
                } else if lower == 'j' {
                    selected = (selected + 1) % options.len();
                } else if lower == 'k' {
                    selected = (selected + options.len().saturating_sub(1)) % options.len();
                } else if let Some(digit) = lower.to_digit(10) {
                    let index = digit as usize;
                    if index > 0 && index <= options.len() {
                        selected = index - 1;
                    }
                }
            }
            InputEvent::Resize => {}
            InputEvent::Enter => {
                err.flush()?;
                return Ok(Some(selected));
            }
            InputEvent::Interrupt => {
                err.flush()?;
                return Ok(None);
            }
            _ => continue,
        }
        if rendered_rows > 0 {
            write!(err, "\x1b[{rendered_rows}A")?;
        }
        write!(err, "\r\x1b[J")?;
        lines = render_menu_options(printer, options, selected);
        for line in &lines {
            writeln!(err, "{}", line.styled)?;
        }
        rendered_rows = rendered_row_count(&lines, terminal_size().0);
        err.flush()?;
    }
}

fn dependency_intro(
    printer: &Printer,
    problem: &ResolverProblem,
    position: Option<(usize, usize)>,
) -> Vec<String> {
    let heading = match position {
        Some((index, total)) if total > 0 => format!("Dependency problem ({index}/{total}):"),
        _ => "Dependency problem:".to_string(),
    };
    let mut lines = vec![
        printer.red(&heading),
        format!("  {}", printer.bold(&problem.description)),
    ];
    for line in problem
        .details
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        lines.push(format!("  {line}"));
    }
    lines
}

impl Printer {
    /// Interactive dependency-conflict prompt. Problems/solutions are printed
    /// to stderr so JSON stdout stays clean.
    pub fn choose_solution(
        &self,
        problem: &ResolverProblem,
        allowed: bool,
    ) -> Result<Option<usize>> {
        self.choose_solution_numbered(problem, allowed, None)
    }

    /// Interactive dependency-conflict prompt with an optional `(index, total)`
    /// problem counter header.
    pub fn choose_solution_numbered(
        &self,
        problem: &ResolverProblem,
        allowed: bool,
        position: Option<(usize, usize)>,
    ) -> Result<Option<usize>> {
        if !allowed || problem.solutions.is_empty() {
            for line in dependency_intro(self, problem, position) {
                eprintln!("{line}");
            }
            if !problem.solutions.is_empty() {
                eprintln!("{}", self.bold("Solutions:"));
                for (index, solution) in problem.solutions.iter().enumerate() {
                    let text = format!("  {}) {}", index + 1, solution.description);
                    eprintln!("{}", style_solution_text(self, &text, false));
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
            eprintln!(
                "Dependency resolution aborted. Use --force-resolution, adjust locks, \
                 or run interactively to choose a solution."
            );
            return Ok(None);
        }

        let intro = dependency_intro(self, problem, position);
        if io::stdin().is_terminal() && io::stderr().is_terminal() {
            for line in &intro {
                eprintln!("{line}");
            }
            eprintln!("{}", self.bold("Solutions:"));
            let mut options: Vec<MenuOption> = problem
                .solutions
                .iter()
                .enumerate()
                .map(|(index, solution)| MenuOption {
                    label: format!("{}) {}", index + 1, solution.description),
                    shortcuts: char::from_digit(index as u32 + 1, 10).into_iter().collect(),
                    details: solution
                        .details
                        .lines()
                        .filter(|line| !line.trim().is_empty())
                        .map(str::to_string)
                        .collect(),
                })
                .collect();
            options.push(MenuOption {
                label: "c) cancel".to_string(),
                shortcuts: vec!['c'],
                details: Vec::new(),
            });
            let cancel_index = options.len() - 1;
            self.prompt_marker(PROMPT_DEP_RESOLVE, true);
            let choice = run_menu(self, &[], &options)?;
            return Ok(choice.filter(|index| *index != cancel_index));
        }

        for line in &intro {
            eprintln!("{line}");
        }
        eprintln!("{}", self.bold("Solutions:"));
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
                if !self.quiet {
                    eprint!("{text}");
                }
            } else if !self.quiet || (!pending.is_empty() && interactive) {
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

        self.prompt_marker(PROMPT_GPG_KEY_TRUST, true);
        let ask = || -> Result<KeyTrust> {
            let mut intro = vec![
                self.bold("New repository or package signing key received:"),
                String::new(),
            ];
            if let Some(repo) = &key.repo {
                intro.push(format!(
                    "  {} {}",
                    self.dim("Repository:     "),
                    repo.label()
                ));
            }
            if !key.fingerprint.is_empty() {
                intro.push(format!(
                    "  {} {}",
                    self.dim("Key Fingerprint:"),
                    self.bold(&group_fingerprint(&key.fingerprint))
                ));
            }
            if !key.name.is_empty() {
                intro.push(format!("  {} {}", self.dim("Key Name:       "), key.name));
            }
            if !key.algorithm.is_empty() {
                intro.push(format!(
                    "  {} {}",
                    self.dim("Key Algorithm:  "),
                    key.algorithm
                ));
            }
            if !key.created.is_empty() {
                intro.push(format!(
                    "  {} {}",
                    self.dim("Key Created:    "),
                    key.created
                ));
            }
            if !key.expires.is_empty() {
                intro.push(format!(
                    "  {} {}",
                    self.dim("Key Expires:    "),
                    key.expires
                ));
            }
            if !key.rpm_name.is_empty() {
                intro.push(format!(
                    "  {} {}",
                    self.dim("Rpm Name:       "),
                    key.rpm_name
                ));
            }
            intro.push(String::new());
            intro.push(self.yellow(
                "A GPG key is identified by its fingerprint, not its name. \
                 Only trust keys you can verify with the repository provider.",
            ));
            intro.push(String::new());

            let mut options = vec![MenuOption {
                label: "r) Reject - do not trust this key".to_string(),
                shortcuts: vec!['r', 'n'],
                details: Vec::new(),
            }];
            let mut choices = vec![KeyTrust::Reject];
            if allow_temporary {
                options.push(MenuOption {
                    label: "t) Trust temporarily - accept for this session".to_string(),
                    shortcuts: vec!['t'],
                    details: Vec::new(),
                });
                choices.push(KeyTrust::Temporarily);
            }
            options.push(MenuOption {
                label: "a) Always trust - import and trust this key".to_string(),
                shortcuts: vec!['a', 'y', 'i'],
                details: Vec::new(),
            });
            choices.push(KeyTrust::Always);
            let selected = run_menu(self, &intro, &options)?.unwrap_or(0);
            Ok(choices.get(selected).copied().unwrap_or(KeyTrust::Reject))
        };

        if let Some(multi) = &self.download_multi {
            multi.suspend(|| ask().unwrap_or(KeyTrust::Reject))
        } else if let Some(bar) = &self.progress_bar {
            bar.suspend(|| ask().unwrap_or(KeyTrust::Reject))
        } else {
            ask().unwrap_or(KeyTrust::Reject)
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

        let styled = self.styled_confirm_prompt(prompt);
        print!("{styled}");
        io::stdout().flush()?;

        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        Ok(matches!(
            line.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    }

    fn styled_confirm_prompt(&self, prompt: &str) -> String {
        if !self.color {
            return prompt.to_string();
        }
        if let Some(index) = prompt.rfind('[') {
            let (question, choices) = prompt.split_at(index);
            format!("{}{}", self.bold(question), self.bold_cyan(choices))
        } else {
            self.bold(prompt)
        }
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

#[cfg(test)]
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn prompt_ids_match_zypper() {
        assert_eq!(PROMPT_IDS.len(), 25);
        assert_eq!(prompt_id(PROMPT_INST_REMOVE_CONTINUE), 0);
        assert_eq!(prompt_id(PROMPT_DEP_RESOLVE), 1);
        assert_eq!(prompt_id(PROMPT_LICENSE_AGREE), 10);
        assert_eq!(prompt_id(PROMPT_GPG_KEY_TRUST), 14);
        assert_eq!(prompt_id("PROMPT_YN_RUN_SEARCH_PACKAGES"), 25);
    }

    #[test]
    fn renders_multiline_menu_labels_and_counts_wrapped_rows() {
        let printer = Printer::new(false, 0, false);
        let options = vec![
            MenuOption {
                label: "1) install niri-26.04-2.2.x86_64 from vendor openSUSE\n  replacing niri-26.04-1.x86_64 from vendor  (no vendor)".to_string(),
                shortcuts: vec!['1'],
                details: Vec::new(),
            },
            MenuOption {
                label: "2) keep obsolete niri-26.04-1.x86_64".to_string(),
                shortcuts: vec!['2'],
                details: Vec::new(),
            },
            MenuOption {
                label: "c) cancel".to_string(),
                shortcuts: vec!['c'],
                details: Vec::new(),
            },
        ];

        let lines = render_menu_options(&printer, &options, 0);
        // 2 lines for option 1 + 1 for option 2 + 1 for cancel + 1 for controls = 5
        assert_eq!(lines.len(), 5);
        assert!(lines.iter().all(|line| !line.plain.contains('\n')));
        assert_eq!(rendered_row_count(&lines, 120), 5);
        // Narrow terminal wraps long lines to additional rows.
        assert!(rendered_row_count(&lines, 30) > 5);
    }

    #[test]
    fn formats_numbered_problem_header_and_highlights_solution_actions() {
        let mut printer = Printer::new(false, 0, false);
        printer.color = true;
        let problem = ResolverProblem {
            description: "conflict".to_string(),
            details: String::new(),
            solutions: Vec::new(),
        };
        let intro = dependency_intro(&printer, &problem, Some((1, 3)));
        assert!(intro[0].contains("Dependency problem (1/3):"));

        let styled = style_solution_text(&printer, "1) deinstallation of foo", false);
        assert!(styled.contains("\x1b[31mdeinstallation\x1b[0m"));
        assert!(!styled.contains("\x1b[32minstall\x1b[0m"));

        let selected = style_solution_text(&printer, "1) install bar", true);
        assert!(selected.starts_with("\x1b[1;36m"));
    }
}
