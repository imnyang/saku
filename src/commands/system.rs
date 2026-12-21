use std::process::ExitCode;

use serde_json::json;

use super::{Ctx, EXIT_REBOOT_NEEDED};
use crate::cli::Command;
use crate::error::Result;

pub(super) fn dispatch(ctx: &mut Ctx<'_>, command: Command) -> Result<ExitCode> {
    match command {
        Command::Ps { short, print } => {
            let processes = ctx.backend.processes()?;
            let reboot_required = ctx.backend.needs_rebooting()?;
            ctx.out
                .ps(&processes, short, print.as_deref(), reboot_required);
            if reboot_required {
                return Ok(ExitCode::from(EXIT_REBOOT_NEEDED));
            }
        }

        Command::NeedsRebooting => {
            let reboot_required = ctx.backend.needs_rebooting()?;
            ctx.out.needs_rebooting(reboot_required);
            if reboot_required {
                return Ok(ExitCode::from(EXIT_REBOOT_NEEDED));
            }
        }

        Command::VersionCmp {
            match_release,
            version1,
            version2,
        } => {
            use std::cmp::Ordering;
            let order = crate::version::compare(&version1, &version2, match_release);
            let result = match order {
                Ordering::Less => "older",
                Ordering::Equal => "same",
                Ordering::Greater => "newer",
            };
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({
                    "versioncmp": {
                        "version1": version1,
                        "version2": version2,
                        "result": result,
                    }
                }));
            } else {
                ctx.out.xml_versioncmp(&version1, &version2, result);
                match order {
                    Ordering::Less => ctx.out.line(format!("{version1} is older than {version2}")),
                    Ordering::Equal => ctx.out.line(format!("{version1} matches {version2}")),
                    Ordering::Greater => {
                        ctx.out.line(format!("{version1} is newer than {version2}"))
                    }
                }
            }
            return Ok(match order {
                Ordering::Less => ExitCode::from(12),
                Ordering::Equal => ExitCode::SUCCESS,
                Ordering::Greater => ExitCode::from(11),
            });
        }

        Command::TargetOs => {
            let target_os = ctx.backend.target_os()?;
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({ "target_os": target_os }));
            } else {
                ctx.out.xml_key_value("target-os", &target_os);
                ctx.out.line(target_os);
            }
        }

        Command::SystemArchitecture => {
            let architecture = ctx.backend.system_architecture()?;
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({ "architecture": architecture }));
            } else {
                ctx.out.xml_key_value("system-architecture", &architecture);
                ctx.out.line(architecture);
            }
        }

        Command::Licenses => {
            let licenses = ctx.backend.licenses()?;
            ctx.out.licenses(&licenses);
        }

        _ => unreachable!("system dispatch received unexpected command"),
    }
    Ok(ExitCode::SUCCESS)
}
