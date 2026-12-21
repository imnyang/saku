use std::process::ExitCode;

use serde_json::json;

use super::Ctx;
use crate::cli::Command;
use crate::error::Result;

pub(super) fn dispatch(ctx: &mut Ctx<'_>, command: Command) -> Result<ExitCode> {
    match command {
        Command::Locks => {
            let locks = ctx.backend.locks()?;
            ctx.out.locks(&locks);
        }

        Command::Addlock { spec, kind } => {
            ctx.backend.add_lock(&spec, kind)?;
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({ "added": spec, "kind": kind }));
            } else {
                ctx.out
                    .xml_message("info", format!("Lock added: {} ({})", spec, kind));
                ctx.out.note(format!("Lock added: {} ({})", spec, kind));
            }
        }

        Command::Removelock { spec, kind } => {
            ctx.backend.remove_lock(&spec, kind)?;
            if ctx.out.json_mode() {
                ctx.out.emit_json(&json!({ "removed": spec, "kind": kind }));
            } else {
                ctx.out
                    .xml_message("info", format!("Lock removed: {} ({})", spec, kind));
                ctx.out.note(format!("Lock removed: {} ({})", spec, kind));
            }
        }

        Command::CleanLocks {
            only_duplicates,
            only_empty,
        } => {
            let removed = ctx.backend.clean_locks(only_duplicates, only_empty)?;
            if ctx.out.json_mode() {
                ctx.out
                    .emit_json(&json!({ "cleanlocks": { "removed": removed } }));
            } else {
                ctx.out.xml_cleanlocks(removed);
                ctx.out.line(format!("Removed {removed} locks."));
            }
        }

        _ => unreachable!("lock dispatch received unexpected command"),
    }
    Ok(ExitCode::SUCCESS)
}
