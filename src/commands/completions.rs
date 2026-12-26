use std::collections::BTreeSet;

use clap::CommandFactory;
use clap_complete::Shell;

use crate::backend::{Backend, PackageFilter, PackageKind, SearchOptions};
use crate::cli::Cli;
use crate::error::Result;

const MAX_COMPLETIONS: usize = 200;

const BASH_DYNAMIC_HOOK: &str = r#"
# saku dynamic completions for packages and repository aliases
_saku_dynamic() {
    local cur prev cmd
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"
    if [[ "$prev" == "-r" || "$prev" == "--repo" ]]; then
        COMPREPLY=( $(compgen -W "$(saku __complete repos "$cur" 2>/dev/null)" -- "$cur") )
        return 0
    fi
    cmd=""
    for ((i=1; i<COMP_CWORD; i++)); do
        if [[ "${COMP_WORDS[i]}" != -* ]]; then
            cmd="${COMP_WORDS[i]}"
            break
        fi
    done
    if [[ "$cur" != -* ]]; then
        case "$cmd" in
            rm|remove|up|update)
                COMPREPLY=( $(compgen -W "$(saku __complete installed "$cur" 2>/dev/null)" -- "$cur") )
                return 0
                ;;
            in|install|if|info|show|download)
                COMPREPLY=( $(compgen -W "$(saku __complete packages "$cur" 2>/dev/null)" -- "$cur") )
                return 0
                ;;
            mr|modifyrepo|rr|rmrepo|removerepo|ref|refresh)
                COMPREPLY=( $(compgen -W "$(saku __complete repos "$cur" 2>/dev/null)" -- "$cur") )
                return 0
                ;;
        esac
    fi
    _saku "$@"
}
complete -F _saku_dynamic -o bashdefault -o default saku
"#;

const ZSH_DYNAMIC_HOOK: &str = r#"
# saku dynamic completions for packages and repository aliases
_saku_dynamic_complete() {
    local prev="${words[CURRENT-1]}"
    local cur="${words[CURRENT]}"
    local cmd=""
    local w
    for w in "${words[@]:1:$((CURRENT-2))}"; do
        if [[ "$w" != -* ]]; then
            cmd="$w"
            break
        fi
    done
    if [[ "$prev" == "-r" || "$prev" == "--repo" ]]; then
        local -a repos
        repos=(${(f)"$(saku __complete repos "$cur" 2>/dev/null)"})
        compadd -a repos && return 0
    fi
    if [[ "$cur" != -* ]]; then
        local kind=""
        case "$cmd" in
            rm|remove|up|update) kind="installed" ;;
            in|install|if|info|show|download) kind="packages" ;;
            mr|modifyrepo|rr|rmrepo|removerepo|ref|refresh) kind="repos" ;;
        esac
        if [[ -n "$kind" ]]; then
            local -a items
            items=(${(f)"$(saku __complete "$kind" "$cur" 2>/dev/null)"})
            compadd -a items && return 0
        fi
    fi
    _saku "$@"
}
compdef _saku_dynamic_complete saku
"#;

const FISH_DYNAMIC_HOOK: &str = r#"
# saku dynamic completions for packages and repository aliases
complete -c saku -n "__fish_seen_subcommand_from rm remove up update" -a "(saku __complete installed (commandline -ct) 2>/dev/null)"
complete -c saku -n "__fish_seen_subcommand_from in install if info show download" -a "(saku __complete packages (commandline -ct) 2>/dev/null)"
complete -c saku -n "__fish_seen_subcommand_from mr modifyrepo rr rmrepo removerepo ref refresh" -a "(saku __complete repos (commandline -ct) 2>/dev/null)"
"#;

pub(crate) fn render_dynamic_completions(shell: Shell) -> String {
    let mut buf = Vec::new();
    let mut cmd = Cli::command();
    clap_complete::generate(shell, &mut cmd, "saku", &mut buf);
    let mut script = String::from_utf8_lossy(&buf).into_owned();
    match shell {
        Shell::Bash => script.push_str(BASH_DYNAMIC_HOOK),
        Shell::Zsh => script.push_str(ZSH_DYNAMIC_HOOK),
        Shell::Fish => script.push_str(FISH_DYNAMIC_HOOK),
        _ => {}
    }
    script
}

pub(crate) fn print_dynamic_completions(shell: Shell) {
    print!("{}", render_dynamic_completions(shell));
}

pub(crate) fn run_complete(backend: &dyn Backend, kind: &str, prefix: &str) -> Result<()> {
    let prefix_lower = prefix.to_lowercase();
    let mut results = BTreeSet::new();

    match kind {
        "repos" => {
            for repo in backend.repos()? {
                if repo.alias.to_lowercase().starts_with(&prefix_lower) {
                    results.insert(repo.alias);
                }
            }
        }
        "installed" => {
            let filter = PackageFilter {
                installed_only: true,
                ..PackageFilter::default()
            };
            for pkg in backend.packages(&filter)? {
                if pkg.name.to_lowercase().starts_with(&prefix_lower) {
                    results.insert(pkg.name);
                }
            }
        }
        "packages" => {
            let options = SearchOptions {
                descriptions: false,
                installed_only: false,
                match_exact: false,
                case_sensitive: false,
                file_list: false,
            };
            for pkg in backend.search(prefix, PackageKind::Package, &options)? {
                if pkg.name.to_lowercase().starts_with(&prefix_lower) {
                    results.insert(pkg.name);
                }
            }
        }
        _ => {}
    }

    for item in results.into_iter().take(MAX_COMPLETIONS) {
        println!("{item}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_dynamic_completion_hooks_for_bash_zsh_and_fish() {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
                    let script = render_dynamic_completions(shell);
                    assert!(!script.is_empty(), "{shell:?} script should not be empty");
                    assert!(
                        script.contains("__complete"),
                        "{shell:?} script should contain __complete hook"
                    );
                }
            })
            .expect("spawn test thread")
            .join()
            .expect("test thread panicked");
    }
}
