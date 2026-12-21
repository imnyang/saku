//! zypper-style external subcommand support (`saku-*` helpers).
//!
//! Like zypper's `zypper-*` subcommands, a helper is an executable named
//! `saku-<name>`. It is looked up first in `saku_execdir`
//! (`/usr/lib/saku/commands`, or `$SAKU_SUBCOMMAND_DIR`) and then, unless
//! `SAKU_SUBCOMMAND_SEARCH_PATH` disables it, in `$PATH`. Built-in commands
//! take precedence over helpers with the same name.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// Default directory for `saku-*` helper executables.
pub const EXEC_DIR: &str = "/usr/lib/saku/commands";

/// zypper's `ZYPPER_EXIT_ERR_INVALID_ARGS`, used when a helper is invoked with
/// global options or from the shell.
pub const EXIT_INVALID_ARGS: u8 = 3;

const PREFIX: &str = "saku-";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subcommand {
    /// Name as invoked (`saku <name>`), i.e. the executable name without `saku-`.
    pub name: String,
    /// Executable file name (`saku-<name>`).
    pub file_name: String,
    /// Directory containing the executable.
    pub dir: PathBuf,
    /// Full path to the executable.
    pub path: PathBuf,
}

#[derive(Debug, Default)]
pub struct Discovery {
    /// Helpers in the configured subcommand directory.
    pub execdir: Vec<Subcommand>,
    /// Helpers found elsewhere on `$PATH` that are not shadowed by `execdir`.
    pub path: Vec<Subcommand>,
}

#[derive(Debug)]
pub enum Lookup {
    Executable(Subcommand),
    /// A helper with this name exists but is not a regular executable file.
    NotExecutable(PathBuf),
    NotFound,
}

/// Directory searched first for `saku-*` helpers.
pub fn exec_dir(root: &Path) -> PathBuf {
    if let Some(dir) = env::var_os("SAKU_SUBCOMMAND_DIR") {
        return PathBuf::from(dir);
    }
    if root == Path::new("/") {
        PathBuf::from(EXEC_DIR)
    } else {
        root.join(EXEC_DIR.trim_start_matches('/'))
    }
}

/// Whether `$PATH` is searched for helpers (default: true).
pub fn search_path_enabled() -> bool {
    match env::var("SAKU_SUBCOMMAND_SEARCH_PATH") {
        Ok(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        Err(_) => true,
    }
}

fn executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn collect_dir(dir: &Path, out: &mut BTreeMap<String, Subcommand>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        let Some(name) = file_name.strip_prefix(PREFIX) else {
            continue;
        };
        if name.is_empty() || name.contains('/') {
            continue;
        }
        let path = entry.path();
        if !executable_file(&path) {
            continue;
        }
        out.entry(name.to_string()).or_insert_with(|| Subcommand {
            name: name.to_string(),
            file_name: file_name.to_string(),
            dir: dir.to_path_buf(),
            path,
        });
    }
}

fn path_dirs() -> Vec<PathBuf> {
    env::var_os("PATH")
        .map(|value| env::split_paths(&value).collect())
        .unwrap_or_default()
}

/// Discover helper executables in the subcommand directory and on `$PATH`.
///
/// Helpers in the subcommand directory shadow equally named helpers on `$PATH`,
/// and the first entry on `$PATH` wins, matching zypper.
pub fn discover(root: &Path) -> Discovery {
    let mut exec = BTreeMap::new();
    collect_dir(&exec_dir(root), &mut exec);

    let mut path_commands = BTreeMap::new();
    if search_path_enabled() {
        for dir in path_dirs() {
            let mut found = BTreeMap::new();
            collect_dir(&dir, &mut found);
            for (name, command) in found {
                if !exec.contains_key(&name) {
                    path_commands.entry(name).or_insert(command);
                }
            }
        }
    }

    Discovery {
        execdir: exec.into_values().collect(),
        path: path_commands.into_values().collect(),
    }
}

/// Look up one helper by the name used on the command line.
pub fn find(root: &Path, name: &str) -> Lookup {
    if name.is_empty() || name.contains('/') {
        return Lookup::NotFound;
    }
    let file_name = format!("{PREFIX}{name}");
    let mut not_executable = None;
    let mut consider = |dir: &Path| -> Option<Lookup> {
        let path = dir.join(&file_name);
        let metadata = match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => return None,
        };
        if metadata.permissions().mode() & 0o111 != 0 {
            return Some(Lookup::Executable(Subcommand {
                name: name.to_string(),
                file_name: file_name.clone(),
                dir: dir.to_path_buf(),
                path,
            }));
        }
        if not_executable.is_none() {
            not_executable = Some(path);
        }
        None
    };

    if let Some(found) = consider(&exec_dir(root)) {
        return found;
    }
    if search_path_enabled() {
        for dir in path_dirs() {
            if let Some(found) = consider(&dir) {
                return found;
            }
        }
    }
    match not_executable {
        Some(path) => Lookup::NotExecutable(path),
        None => Lookup::NotFound,
    }
}

/// Execute a helper with the remaining command-line arguments and forward its
/// exit status. Spawn failures use the shell conventions 126/127.
pub fn execute(subcommand: &Subcommand, args: &[OsString]) -> ExitCode {
    match Command::new(&subcommand.path).args(args).status() {
        Ok(status) => match status.code() {
            Some(code) => ExitCode::from(code as u8),
            None => ExitCode::from(128u8.saturating_add(status.signal().unwrap_or(0) as u8)),
        },
        Err(err) => {
            eprintln!(
                "saku: failed to execute subcommand '{}': {err}",
                subcommand.path.display()
            );
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                ExitCode::from(126)
            } else {
                ExitCode::from(127)
            }
        }
    }
}

/// Show the manual page for a helper, as `zypper help <subcommand>` does.
pub fn show_manual(subcommand: &Subcommand) -> ExitCode {
    match Command::new("man").arg(&subcommand.file_name).status() {
        Ok(status) => match status.code() {
            Some(code) => ExitCode::from(code as u8),
            None => ExitCode::from(128u8.saturating_add(status.signal().unwrap_or(0) as u8)),
        },
        Err(err) => {
            eprintln!(
                "saku: cannot show manual entry for {}: {err}",
                subcommand.file_name
            );
            ExitCode::from(1)
        }
    }
}

/// Short description from `man -f`, like zypper's subcommand overview.
pub fn summary(subcommand: &Subcommand) -> String {
    let output = Command::new("man")
        .args(["-f", &subcommand.file_name])
        .stderr(Stdio::null())
        .output();
    if let Ok(output) = output
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        if let Some(line) = text.lines().next() {
            let line = line.trim();
            if !line.is_empty() {
                return match line.split_once(" - ") {
                    Some((_, description)) => description.to_string(),
                    None => line.to_string(),
                };
            }
        }
    }
    format!("<No manual entry for {}>", subcommand.file_name)
}

/// zypper-style description of all discovered subcommands.
pub fn render_listing(root: &Path, discovery: &Discovery) -> String {
    use std::fmt::Write;
    let execdir = exec_dir(root);
    let mut out = String::new();
    let _ = writeln!(out, "<subcommand> [--command-options] [arguments]\n");
    let _ = writeln!(
        out,
        "Saku subcommands are standalone executables that live in the\n\
         saku_execdir ('{}').\n\
         \n\
         For subcommands saku provides a wrapper that knows where the\n\
         subcommands live, and runs them by passing command-line arguments\n\
         to them.\n\
         \n\
         If a subcommand is not found in the saku_execdir, the wrapper\n\
         will look in the rest of your $PATH for it. Thus, it's possible\n\
         to write local saku extensions that don't live in system space.\n",
        execdir.display()
    );
    let _ = writeln!(
        out,
        "Using saku global-options together with subcommands, as well as\n\
         executing subcommands in 'saku shell' is currently not supported.\n"
    );
    let _ = writeln!(
        out,
        "Available saku subcommands in '{}':\n",
        execdir.display()
    );
    if discovery.execdir.is_empty() {
        let _ = writeln!(out, "<none>\n");
    } else {
        for command in &discovery.execdir {
            let _ = writeln!(out, "{:<18} {}", command.name, summary(command));
        }
        out.push('\n');
    }
    if search_path_enabled() {
        let _ = writeln!(
            out,
            "Saku subcommands available from elsewhere on your $PATH:\n"
        );
        if discovery.path.is_empty() {
            let _ = writeln!(out, "<none>\n");
        } else {
            for command in &discovery.path {
                let _ = writeln!(
                    out,
                    "{:<18} {}\n                  ({})",
                    command.name,
                    summary(command),
                    command.path.display()
                );
            }
            out.push('\n');
        }
    } else {
        let _ = writeln!(
            out,
            "Using saku subcommands available from elsewhere on your $PATH is disabled.\n"
        );
    }
    let _ = writeln!(
        out,
        "Type 'saku help <subcommand>' to get subcommand-specific help if available."
    );
    out
}
