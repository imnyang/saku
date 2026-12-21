# saku

A package manager for openSUSE, built on libzypp.

> [!WARNING]
> saku is an experimental project under active development. Use it at your own risk.
> It performs real system package transactions through libzypp and may contain bugs,
> including ones that could leave packages in a broken state. Prefer testing it in a
> container or virtual machine first, and keep `zypper` available as a fallback.

saku uses the same repositories, package database, locks and dependency solver as zypper, so there is
nothing to migrate and you can switch between the two at any time. Downloading and terminal output
are rewritten in Rust.

```console
$ saku install ripgrep --dry-run
Transaction plan: 3 installs

Requested installs (1)
  + ripgrep 16.0.0-1.2 (repo-oss)

Dependencies & recommendations (2)
  + ripgrep-bash-completion 16.0.0-1.2
  + ripgrep-fish-completion 16.0.0-1.2

Download 1.5 MiB · Disk 5.3 MiB
Dry run: no changes made.
```

This is version 0.5.0. It is developed and primarily tested on openSUSE Tumbleweed; CI
also builds and runs the offline libzypp and mock tests on openSUSE Leap.

## Benchmarks

Median of 5 runs in a fresh rootless podman container, limited to 4 vCPUs (AMD Ryzen 5 8500G (12) @ 3.54 GHz) and 4 GiB RAM. Each
measurement uses a fresh container and alternates which tool runs first. The update and dup cases
start from the Tumbleweed `20261216` snapshot; everything else uses the current snapshot.

| saku command | zypper | saku | speedup |
| --- | --- | --- | --- |
| `repos` | 17 ms (16 ms – 19 ms) | 14 ms (13 ms – 15 ms) | 1.2x |
| `addrepo` | 52 ms (49 ms – 55 ms) | 16 ms (15 ms – 16 ms) | 3.3x |
| `rmrepo` | 17 ms (17 ms – 19 ms) | 14 ms (13 ms – 15 ms) | 1.3x |
| `locks` | 17 ms (15 ms – 19 ms) | 12 ms (12 ms – 15 ms) | 1.4x |
| `addlock` | 16 ms (15 ms – 18 ms) | 13 ms (13 ms – 15 ms) | 1.3x |
| `removelock` | 16 ms (15 ms – 18 ms) | 14 ms (12 ms – 16 ms) | 1.1x |
| `clean` | 21 ms (21 ms – 23 ms) | 19 ms (18 ms – 23 ms) | 1.1x |
| `search vim` | 344 ms (339 ms – 364 ms) | 143 ms (138 ms – 150 ms) | 2.4x |
| `search -d editor` | 408 ms (395 ms – 421 ms) | 180 ms (176 ms – 185 ms) | 2.3x |
| `search -i bash` | 342 ms (338 ms – 347 ms) | 18 ms (17 ms – 22 ms) | 18.5x |
| `info git` | 347 ms (339 ms – 349 ms) | 142 ms (139 ms – 144 ms) | 2.4x |
| `info (2 packages)` | 353 ms (347 ms – 489 ms) | 146 ms (143 ms – 155 ms) | 2.4x |
| `packages` | 781 ms (772 ms – 795 ms) | 279 ms (278 ms – 290 ms) | 2.8x |
| `packages --installed` | 427 ms (423 ms – 442 ms) | 17 ms (17 ms – 21 ms) | 24.9x |
| `packages --updates` | 354 ms (342 ms – 393 ms) | 208 ms (206 ms – 219 ms) | 1.7x |
| `list-updates -a` | 349 ms (342 ms – 365 ms) | 193 ms (192 ms – 216 ms) | 1.8x |
| `patches` | 302 ms (294 ms – 312 ms) | 258 ms (245 ms – 264 ms) | 1.2x |
| `list-patches --all` | 301 ms (297 ms – 321 ms) | 250 ms (244 ms – 261 ms) | 1.2x |
| `locales` | 52 ms (48 ms – 53 ms) | 13 ms (12 ms – 14 ms) | 4.0x |
| `services` | 17 ms (17 ms – 23 ms) | 17 ms (15 ms – 17 ms) | 1.0x |
| `licenses` | 412 ms (408 ms – 426 ms) | 19 ms (17 ms – 20 ms) | 21.9x |
| `refresh (unchanged)` | 2.68 s (2.41 s – 3.10 s) | 588 ms (566 ms – 1.17 s) | 4.6x |
| `refresh --force` | 13.15 s (12.70 s – 13.66 s) | 1.20 s (1.17 s – 2.17 s) | 10.9x |
| `refresh (no cache)` | 14.82 s (14.41 s – 15.15 s) | 3.59 s (3.50 s – 4.67 s) | 4.1x |
| `install --dry-run git` | 373 ms (369 ms – 390 ms) | 263 ms (257 ms – 327 ms) | 1.4x |
| `update --dry-run` | 391 ms (382 ms – 408 ms) | 269 ms (266 ms – 283 ms) | 1.5x |
| `dup --dry-run` | 433 ms (417 ms – 444 ms) | 305 ms (302 ms – 317 ms) | 1.4x |
| `install sl` | 646 ms (447 ms – 1.18 s) | 396 ms (385 ms – 411 ms) | 1.6x |
| `install (3 packages)` | 4.35 s (4.00 s – 5.88 s) | 3.77 s (3.68 s – 4.50 s) | 1.2x |
| `install --download-only (3 packages)` | 2.63 s (2.57 s – 3.09 s) | 2.53 s (2.06 s – 3.25 s) | 1.0x |
| `install (3 packages, already downloaded)` | 2.04 s (2.00 s – 2.15 s) | 1.90 s (1.90 s – 1.92 s) | 1.1x |
| `reinstall sl` | 452 ms (450 ms – 477 ms) | 390 ms (376 ms – 458 ms) | 1.2x |
| `remove git` | 113 ms (111 ms – 116 ms) | 103 ms (95 ms – 105 ms) | 1.1x |
| `update` | 3.87 s (3.02 s – 4.46 s) | 3.86 s (3.73 s – 4.13 s) | 1.0x |
| `dup` | 4.20 s (4.06 s – 5.64 s) | 4.04 s (3.86 s – 5.05 s) | 1.0x |

## Installation

On openSUSE Tumbleweed, x86_64 or aarch64:

```sh
curl -fsSL https://imnya.ng/saku.sh | sh
```

This installs the latest release to `/usr` — openSUSE's sudo `secure_path` leaves out `/usr/local/bin`,
so a copy installed there would be invisible to `sudo saku`. The man page and completions for bash,
zsh and fish are installed too. Set `PREFIX` to install somewhere else, or `VERSION` to pick a
release. To update an installed copy, run `saku self-update --check` and then `sudo saku self-update`.
To remove saku, run `./install.sh --uninstall` (or `curl -fsSL https://imnya.ng/saku.sh | sh -s -- --uninstall`).

saku is linked against libzypp, so a libzypp update may occasionally require a newer release.

To build from source instead:

```sh
sudo zypper install rust cargo gcc-c++ cmake pkg-config libzypp-devel
cargo build --release
sudo install -m755 target/release/saku /usr/bin/
```

## Usage

```sh
saku search vim                 # add -d to search descriptions too
saku info vim
sudo saku refresh
sudo saku install vim git
sudo saku install ./foo.rpm
sudo saku remove vim --clean-deps
sudo saku dup
sudo saku patch                  # install needed patches
saku list-patches --all          # list applicable or all patches
saku self-update --check         # check whether a newer release exists
sudo saku self-update
```

| Command | Alias | |
| --- | --- | --- |
| `install` | `in` | Install packages |
| `reinstall` | `ri` | Reinstall packages |
| `remove` | `rm` | Remove packages |
| `update` | `up` | Update installed packages |
| `list-updates` | `lu` | List available updates (`-a` for all) |
| `patch` | `p` | Install needed patches |
| `list-patches` | `lp` | List applicable patches (`--all` for every patch) |
| `patches` | `pch` | List all available patches |
| `patch-check` | `pchk` | Report needed patches (exit 100/101 like zypper) |
| `dup` | `dist-upgrade` | Upgrade the distribution |
| `search` | `se` | Search packages |
| `info` | `if`, `show` | Show package details |
| `patch-info`, `pattern-info`, `product-info` | | Show details for patches, patterns or products |
| `what-provides` | `wp` | Find packages providing a capability |
| `packages` | `pa` | List packages (`--installed`, `--available`, `--updates`) |
| `patterns` | `pt` | List available patterns |
| `products` | `pd` | List available products |
| `refresh` | `ref` | Refresh repository metadata |
| `repos` | `lr` | List repositories, or save them with `--export` |
| `addrepo`, `modifyrepo`, `rmrepo`, `renamerepo` | `ar`, `mr`, `rr`, `nr` | Add, modify, remove or rename a repository |
| `services`, `addservice`, `modifyservice`, `removeservice`, `refresh-services` | `ls`, `as`, `ms`, `rs`, `refs` | List and manage repository index services |
| `locks` | `ll` | List package locks |
| `addlock`, `removelock`, `cleanlocks` | `al`, `rl`, `cl` | Add, remove or clean package locks |
| `locales`, `addlocale`, `removelocale` | `lloc`, `aloc`, `rloc` | List and manage requested locales |
| `verify` | `ve` | Verify and repair installed package dependencies |
| `source-install` | `si` | Install source packages and their build dependencies |
| `source-download` | | Download source RPMs for all installed packages |
| `install-new-recommends` | `inr` | Install newly recommended packages |
| `removeptf` | `rmptf` | Remove PTFs, preferring to replace dependent packages |
| `purge-kernels` | | Remove old kernels according to `multiversion.kernels` |
| `download` | | Download RPMs to the package cache (`--directory` copies elsewhere) |
| `licenses` | | Report licenses and EULAs of installed packages |
| `shell` | `sh` | Read commands from stdin or an interactive prompt |
| `ps` | | List running processes using deleted files (`-s`, `--print`) |
| `needs-rebooting` | | Check for the reboot-needed flag (exit code 102 when set) |
| `versioncmp` | `vcmp` | Compare two version strings (exit 0/11/12) |
| `targetos` | `tos` | Print the target operating system ID |
| `system-architecture` | | Print the detected system architecture |
| `clean` | `cc` | Delete downloaded packages (`-m`, `-M`, `-a` for metadata) |
| `subcommand` | | List available `saku-*` helper subcommands |
| `self-update` | `selfupdate` | Update saku itself from GitHub releases |

Commands that change packages accept `--dry-run` (`-D`) and `--yes` (`-y`, alias
`--no-confirm`). The top-level `-n`/`--non-interactive` flag behaves like `--yes`, and `-R` is
accepted as a shortcut for `--root`; `-r`/`--repo` filters commands to repositories. Global output
options include `-q`/`--quiet`, `--json`, `-x`/`--xmlout`, `--color`/`--no-color`, `--terse`/`-t`,
`--ignore-unknown`/`-i`, `-A`/`--no-abbrev`, `-s`/`--table-style` (0-11, like zypper: 0 ASCII,
1-9 line-drawing sets, 10 colons, 11 no lines), `--promptids`, `-v`/`--verbose`, `--details`,
`--no-gpg-checks`, `--gpg-auto-import-keys`, `--no-refresh`, `--config`/`-c`, `--reposd-dir`/`-D`,
`--servicesd-dir DIR`, `--cache-dir`/`-C`, `--raw-cache-dir DIR`, `--solv-cache-dir DIR`,
`--pkg-cache-dir DIR`, `--plus-content TAG` (repeatable; temporarily enables matching disabled
repositories by alias/spec or content keyword), `--disable-repositories`,
`--disable-system-resolvables`, `--no-cd`, `--no-remote`, `--userdata`,
`--non-interactive-include-reboot-patches`, `--releasever VERSION` (sets `$releasever` in repository
variables for this command, including `$releasever_major`/`$releasever_minor`) and
`--plus-repo`/`-p URI` (repeatable temporary repository, aliased `~plus-repo-1`, `~plus-repo-2`,
..., named by its URI, enabled with autorefresh and removed when the command ends). `?` is accepted
as a help alias. See `saku help <command>` for the rest.

`-p` keeps its command-specific meaning after `modifyrepo`, `locales` and `services`; elsewhere it
is accepted as the global `--plus-repo` short form. `-s` is accepted as `--table-style` in global
positions and after commands, except that `info -s` and `ps -s` keep their command-specific meanings
(use `--table-style` after those commands). Similarly, `-t` means global `--terse` except on
commands that define their own `-t` (package/service type and similar options), and `-i` means
global `--ignore-unknown` except on commands with their own `-i` (`search`, `packages`, `patterns`,
`products`, `modifyservice`). The new directory and repository-filter long options are also
accepted after the command.

### Subcommands

Like zypper, saku supports external `saku-<name>` helper executables. `saku <name> [ARGS...]`
executes the helper when `<name>` is not a built-in command; the helper receives the remaining
arguments and its exit status is returned (`126`/`127` for an unexecutable/missing helper). Helpers
are looked up first in `/usr/lib/saku/commands` (or `$SAKU_SUBCOMMAND_DIR`) and then, unless
`$SAKU_SUBCOMMAND_SEARCH_PATH` is `0`/`false`/`no`/`off`, in `$PATH`. Built-in commands always win
over a helper of the same name. `saku subcommand` lists discovered helpers in zypper's format
(`--json` gives a machine-readable list; `--terse` prints names). `saku help <name>` shows
`saku-<name>`'s manual page with `man` from `$PATH` when available. As in zypper, global options
before a helper are rejected with the invalid-arguments exit code `3`
(`Subcommand saku-<name> does not support saku global options.`), and helpers are not available
from `saku shell` (the shell prints `shell does not support execution of subcommands.` and
returns `3`). A helper named directly with a non-executable file returns `126` in saku (zypper
treats it as an unknown command).

## Differences from zypper

Like zypper, `saku` refreshes `autorefresh` repositories before `install`, `update`, `dup` and
`patch`, following `repo.refresh.delay` in `zypp.conf` (use `--no-refresh` to skip this check;
failing repositories are reported as warnings and the command continues with cached metadata).
It also matches zypper's signing-key handling: unknown repository or package signing keys are not
trusted silently (reject the key, trust it temporarily, or trust and import it;
`--gpg-auto-import-keys` trusts and imports new keys automatically), and packages or products with
license agreements must be accepted before commit (`--yes` does not accept licenses; use
`--auto-agree-with-licenses`, or `--auto-agree-with-product-licenses` for products only).

Real differences from zypper:

- The transaction plan does not list packages that disappear because another package replaces them.
- `-x`/`--xmlout` emits a zypper-style `<stream>` XML document and conflicts with `--json` and
  `--terse`. It covers repository, package, patch, update, lock, license, locale, service,
  refresh/clean, reboot, process and transaction commands (`repos`, `search`, `info`, `packages`,
  `list-updates`, `patches`, `list-patches`, `patch-check`, `what-provides`, `patterns`,
  `products`, `locks`, `licenses`, `locales`, `services`, `refresh`, `clean`, `needs-rebooting`,
  `ps`, `download`, `versioncmp`, `targetos`, `system-architecture`, and
  install/remove/update/verify/dup/patch transactions). Query/list output follows zypper's
  `<repo-list>`, `<search-result>`, `<pattern-list>`, `<product-list>`, `<update-status>`,
  `<locks>` and `<service-list>` elements; transactions emit
  `<install-summary>`/`<commit-summary>`. Refresh XML emits zypper-style
  `<progress id="raw-refresh">` entries for repositories whose metadata was updated, which
  Ansible's `community.general.zypper` module uses to detect `update_cache` changes. Commands
  without a zypper XML schema (for example
  `refresh`, `clean`, `licenses`, `locales`, `ps` and `needs-rebooting`) use structured saku
  elements, and mutation confirmations use `<message type="info">`. XML mode is non-interactive:
  colors, progress, prompts and prose notes are suppressed (diagnostics go to stderr), and
  committing a transaction requires `--yes` (or `-n`). As in zypper, `-x` after `search` still
  means `--match-exact`; use `--xmlout` there to request XML. `completions`, `man`, `subcommand`,
  `self-update` and `shell` reject `--xmlout`. `--promptids` prints zypper's prompt IDs and exits
  when used on its own; combined with a command it emits `PROMPT_*=N` markers alongside saku's
  interactive prompts (plan confirmation, dependency conflict resolution, license acceptance and
  signing-key trust).
- `install` accepts zypper's `+`/`~` install modifiers (stripped before resolution) and
  transaction commands accept the flags emitted by Ansible's `community.general.zypper` module:
  `--recommends` (default behavior; conflicts with `--no-recommends`), `--force-resolution`
  (forwarded to the solver), and `--oldpackage`/`--replacefiles`/`--allow-vendor-change`
  (accepted; those three currently rely on libzypp's normal candidate and commit policy rather
  than changing it). `update`, `dup` and `patch` also accept `--force` for the same module
  compatibility. Negative `-`/`!` install modifiers remain unsupported.
- `--config`/`-c` selects saku's zypp.conf used for settings such as `repo.refresh.delay`, not
  arbitrary libzypp internals. `-c`/`-D`/`-C` and `-n` must be given before the command (zypper's
  standard global option position); the newer `--raw-cache-dir`, `--solv-cache-dir`,
  `--pkg-cache-dir` and `--servicesd-dir` options are accepted in both positions. The directory
  options are wired into libzypp's `RepoManager`/`ZConfig` paths (and passed to refresh
  cache-builder helper processes). The mock backend observes `--pkg-cache-dir` for its fabricated
  package downloads and loads `.service` files from `--servicesd-dir`; it has no real metadata
  caches for `--raw-cache-dir`/`--solv-cache-dir`.
- `--plus-content` enables a disabled repository immediately when given its alias, name, number or
  URL. Content keywords are matched against repository metadata (`repomd.xml` `<content>` tags);
  a disabled repository without cached content information is probed during explicit `refresh`
  and during automatic refreshes before transactions, including for `install`/`update`/`dup`/
  `patch` and other transaction commands. The probe reads only the repository's `repomd.xml`
  content keywords before downloading the rest of its metadata, then selection is re-evaluated
  after metadata import; a disabled repository whose keywords do not match stays disabled.
  Volatile (`cd`/`dvd`) disabled repositories are not keyword-probed (an exact repository spec
  still enables them), and `--no-cd`/`--no-remote` filters apply to probing, refreshes and
  queries. `--no-cd` and `--no-remote` use libzypp's URL schemes (`cd`/`dvd` for CD/DVD; `http`,
  `https`, `ftp`, `sftp`, `tftp`, `nfs`, `nfs4`, `smb`, `cifs` and `plugin` as non-local) and apply
  to queries, resolving, refresh and automatic refreshes; like zypper's repository listing,
  `saku repos` still shows all configured repositories. `--disable-repositories` skips loading
  repository metadata for queries/resolution and disables automatic refresh (and `--plus-content`
  has no effect on loading) while repository management commands (including `repos` and explicit
  `refresh`) still work.
  `--disable-system-resolvables` hides installed packages from queries and the solver (the mock
  backend treats the installed set as empty for the invocation).
- Process exit codes follow zypper: `104` for unknown capabilities/packages (including errors
  reported by the libzypp bridge for `info`, transactions, `download` and `source-install`, and
  empty `search`/`info` results unless `--ignore-unknown` is given), `100`/`101` for `patch-check`,
  `102` when a reboot is suggested, `11`/`12` for `versioncmp`, `3` for invalid arguments and
  unknown repository specs, `4` for libzypp/repository errors (including explicit `refresh`
  failures and duplicate repositories/services), `5` for insufficient privileges, `6` when `repos`
  or `refresh` finds no configured/enabled repositories, `8` for commit failures, and `106` when
  an automatic refresh skipped repositories before a transaction (the transaction still runs).
  Syntax errors from the CLI parser exit `2`. Shell mode returns the last command's exit code.
- `--ignore-unknown` skips unknown package/capability arguments in `info`, transactions
  (`install`/`reinstall`/`update`/`patch`/`remove` etc.), `download --all-matches` and
  `source-install`, recording warnings in transaction plans and printing `No matching items found.`
  for `info` when nothing matches; an empty `search` also exits `0` instead of `104`.
- External `saku-*` subcommands are supported from the subcommand directory and `$PATH` (see
  **Subcommands**); `$SAKU_SUBCOMMAND_SEARCH_PATH` replaces zypper.conf's
  `subcommand.seachSubcommandInPath`, and `saku help <name>` relies on `man` from `$PATH` rather
  than the fixed `/usr/bin/man`. Global options before a helper are rejected with zypper's
  invalid-arguments exit code `3`, and helpers are rejected inside `saku shell` with the same
  code. Directly invoking a non-executable `saku-<name>` reports exit `126` instead of zypper's
  unknown-command syntax error `2`.
- `--releasever` overrides `$releasever` for repository variable expansion only (the same
  `ZYPP_REPO_RELEASEVER` mechanism zypper uses); it does not change `targetos`, the target
  distribution or the solver. `--plus-repo` repositories are temporary (`~plus-repo-N`), never
  written to `repos.d`, and are also honored by `refresh` and automatic refreshes (zypper ignores
  `--plus-repo` for repository-management commands such as `refresh` and `clean`).
- `source-download` downloads source RPMs for installed packages to
  `/var/cache/zypper/source-download` (root-relative) or `-d`/`--directory` and supports
  `--status`/`--dry-run`, `--delete` (default) and `--no-delete`. Existing source RPMs are matched
  by their `<name>-<evr>.<src|nosrc>.rpm` filename rather than by reading RPM headers, and missing
  source packages require an enabled repository providing the matching `srcpackage`.
- `download` stores RPMs in libzypp's package cache by default, like zypper:
  `/var/cache/zypp/packages` relative to `--root`, `<cache-dir>/packages` with `--cache-dir`,
  or `--pkg-cache-dir` directly. For non-root users an unwritable default cache falls back to
  `$XDG_CACHE_HOME/zypp/packages` (`$HOME/.cache/zypp/packages`), and an unusable cache exits `5`
  (privileges), matching zypper. saku additionally accepts `-d`/`--directory DIR` (alias
  `--download-dir`) to copy downloaded files to another directory; zypper has no such option.
  `--all-matches` downloads the best version per matched package and may include dependencies
  selected by the solver.
- `removelocale` removes installed language packages that support the removed locales unless a
  remaining requested locale still needs them (`--no-packages` only updates the locale list).
  Like zypper, it works from the installed package set and does not refresh repositories.
  `addlocale` installs matching packages unless `--no-packages` is given.
- `source-install` and `removeptf` use libzypp's solver on a best-effort basis.
  `source-install` looks up source packages by name or version and falls back from a
  named binary package to its source package like zypper's `source_find`.
  `-d`/`--build-deps-only` adds the source package's build requirements, `-D`/`--no-build-deps`
  installs the source package without build dependencies (installed through libzypp after the
  transaction), and the two flags conflict. With `--download-only` a standalone source package
  is retrieved without installing it. Remaining gaps: the mock backend has no source package
  metadata (every name fails with `source package not found`, or warns with
  `--ignore-unknown`), a wildcard source spec matching several packages installs only one best
  match, and local `.src.rpm` arguments are not staged as temporary repositories.
  `removeptf` deselects installed packages in the solver (using a conflict for locked packages),
  so dependants are preferably replaced by official updates rather than removed, matching
  zypper's removal semantics. Remaining gaps: only plain removal arguments are accepted
  (explicit `+`/`~` install modifiers are not implemented), install-only options such as
  `--force`, `--oldpackage`, `--from` and `--allow-unsigned-rpm` are not offered, and the mock
  backend treats `removeptf` as a plain remove because it has no dependency/PTF metadata.
- Service commands use libzypp's `.service` files; plugin services depend on installed libzypp
  plugins. Some legacy short aliases (`-r`, `-R`, `-l`) cannot be used with `modifyservice` because
  saku reserves them as global options; the long forms work.
- Repository metadata and packages are downloaded by saku's Rust downloader rather than libzypp's,
  which is why `refresh` is faster. Set `SAKU_DOWNLOADER=libzypp` to use libzypp's downloader.

## Troubleshooting

Set `SAKU_DOWNLOADER=libzypp` to let libzypp download everything itself. If that helps, the problem
is in saku's downloader. `SAKU_TIMING=1` prints how long each step took and which servers were slow.

```sh
sudo SAKU_DOWNLOADER=libzypp SAKU_TIMING=1 saku refresh
```

## Development

```sh
cargo test                                          # needs libzypp-devel
cargo test --no-default-features --features mock    # does not
```

The tests in `tests/real.rs` read the running system and are skipped unless `SAKU_REAL=1` is set. They
also need a test package; the command to build it is at the top of `tests/fixtures/saku-fixture.spec`.

The C++ code that talks to libzypp is in `bridge/`, the downloader in `src/download/`.
Release notes for a tag live in `release-notes/<tag>.md` and are used by the release workflow.

## License

GPL-3.0-or-later
