use std::io::{self, IsTerminal, Write};

use super::printer::Printer;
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

impl Printer {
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
}
