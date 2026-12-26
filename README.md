# saku

A package manager for openSUSE, built on libzypp.

![GitHub Release](https://img.shields.io/github/v/release/imnyang/saku)
![CI](https://github.com/imnyang/saku/actions/workflows/ci.yml/badge.svg)
[![build result](https://build.opensuse.org/projects/home:imnyang/packages/saku/badge.svg?type=default)](https://build.opensuse.org/package/show/home:imnyang/saku)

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

This is version 0.7.0. It is developed and primarily tested on openSUSE Tumbleweed; CI
also builds and runs the offline libzypp tests on openSUSE Leap.

## Benchmarks

Median of 5 runs in a fresh rootless podman container, limited to 4 vCPUs (AMD Ryzen 5 8500G (12) @ 3.54 GHz) and 4 GiB RAM. Each
measurement uses a fresh container and alternates which tool runs first. The update and dup cases
start from the Tumbleweed `20261216` snapshot; everything else uses the current snapshot.

| saku command | zypper | saku | speedup |
| --- | --- | --- | --- |
| `repos` | 18 ms (15 ms – 20 ms) | 13 ms (13 ms – 16 ms) | 1.3x |
| `addrepo` | 50 ms (48 ms – 56 ms) | 13 ms (13 ms – 19 ms) | 3.9x |
| `rmrepo` | 17 ms (16 ms – 19 ms) | 13 ms (12 ms – 14 ms) | 1.3x |
| `locks` | 15 ms (14 ms – 18 ms) | 11 ms (11 ms – 14 ms) | 1.3x |
| `addlock` | 17 ms (16 ms – 21 ms) | 12 ms (11 ms – 16 ms) | 1.4x |
| `removelock` | 15 ms (14 ms – 16 ms) | 12 ms (11 ms – 15 ms) | 1.3x |
| `clean` | 20 ms (20 ms – 20 ms) | 17 ms (16 ms – 17 ms) | 1.2x |
| `search vim` | 330 ms (324 ms – 331 ms) | 132 ms (131 ms – 137 ms) | 2.5x |
| `search -d editor` | 387 ms (377 ms – 388 ms) | 171 ms (169 ms – 180 ms) | 2.3x |
| `search -i bash` | 330 ms (323 ms – 344 ms) | 18 ms (16 ms – 19 ms) | 18.2x |
| `info git` | 325 ms (322 ms – 327 ms) | 132 ms (131 ms – 143 ms) | 2.5x |
| `info (2 packages)` | 332 ms (330 ms – 343 ms) | 136 ms (134 ms – 145 ms) | 2.4x |
| `packages` | 739 ms (736 ms – 774 ms) | 267 ms (261 ms – 282 ms) | 2.8x |
| `packages --installed` | 406 ms (400 ms – 423 ms) | 18 ms (17 ms – 20 ms) | 22.3x |
| `packages --updates` | 330 ms (326 ms – 348 ms) | 199 ms (196 ms – 207 ms) | 1.7x |
| `list-updates -a` | 328 ms (320 ms – 332 ms) | 194 ms (177 ms – 197 ms) | 1.7x |
| `patches` | 293 ms (283 ms – 299 ms) | 233 ms (232 ms – 246 ms) | 1.3x |
| `list-patches --all` | 289 ms (280 ms – 299 ms) | 240 ms (236 ms – 241 ms) | 1.2x |
| `locales` | 48 ms (47 ms – 49 ms) | 12 ms (11 ms – 14 ms) | 4.1x |
| `services` | 17 ms (16 ms – 20 ms) | 16 ms (12 ms – 16 ms) | 1.0x |
| `licenses` | 401 ms (390 ms – 419 ms) | 17 ms (16 ms – 20 ms) | 24.0x |
| `refresh (unchanged)` | 2.46 s (2.40 s – 3.21 s) | 586 ms (561 ms – 983 ms) | 4.2x |
| `refresh --force` | 14.80 s (13.88 s – 15.06 s) | 1.20 s (1.18 s – 1.93 s) | 12.3x |
| `refresh (no cache)` | 16.29 s (15.89 s – 16.73 s) | 4.34 s (3.84 s – 5.07 s) | 3.8x |
| `install --dry-run git` | 360 ms (352 ms – 377 ms) | 250 ms (244 ms – 252 ms) | 1.4x |
| `update --dry-run` | 380 ms (362 ms – 395 ms) | 254 ms (253 ms – 272 ms) | 1.5x |
| `dup --dry-run` | 398 ms (394 ms – 403 ms) | 287 ms (280 ms – 289 ms) | 1.4x |
| `install sl` | 445 ms (434 ms – 1.20 s) | 376 ms (368 ms – 388 ms) | 1.2x |
| `install (3 packages)` | 5.27 s (4.49 s – 6.08 s) | 4.64 s (3.11 s – 4.80 s) | 1.1x |
| `install --download-only (3 packages)` | 3.07 s (2.35 s – 3.34 s) | 1.91 s (1.79 s – 2.76 s) | 1.6x |
| `install (3 packages, already downloaded)` | 1.91 s (1.90 s – 1.97 s) | 1.82 s (1.79 s – 1.94 s) | 1.1x |
| `reinstall sl` | 426 ms (422 ms – 451 ms) | 372 ms (370 ms – 374 ms) | 1.1x |
| `remove git` | 107 ms (106 ms – 108 ms) | 102 ms (95 ms – 106 ms) | 1.0x |
| `update` | 3.60 s (2.47 s – 5.46 s) | 2.67 s (2.17 s – 3.69 s) | 1.3x |
| `dup` | 4.92 s (3.54 s – 5.11 s) | 3.48 s (3.04 s – 4.38 s) | 1.4x |

## Installation

On openSUSE Tumbleweed or Leap 16.0/16.1, x86_64 or aarch64:

```sh
curl -fsSL https://imnya.ng/saku.sh | sh
```

This adds the signed `saku` RPM repository (`https://rpm.imnya.ng/saku/tumbleweed` or
`https://rpm.imnya.ng/saku/leap/16.0` / `https://rpm.imnya.ng/saku/leap/16.1`) and installs `saku` with `zypper` (including the man page
and completions for bash, zsh and fish). From then on, update `saku` like any other package
(`sudo saku up saku` or `sudo zypper up saku`).
To remove saku and its repository, run `./install.sh --uninstall` (or `curl -fsSL https://imnya.ng/saku.sh | sh -s -- --uninstall`).

saku is also packaged on the [openSUSE Build Service (`home:imnyang/saku`)](https://build.opensuse.org/package/show/home:imnyang/saku):

```sh
# openSUSE Tumbleweed
sudo zypper addrepo https://download.opensuse.org/repositories/home:/imnyang/openSUSE_Tumbleweed/home:imnyang.repo
sudo zypper refresh
sudo zypper install saku

# openSUSE Leap 16.0
sudo zypper addrepo https://download.opensuse.org/repositories/home:/imnyang/16.0/home:imnyang.repo
sudo zypper refresh
sudo zypper install saku

# openSUSE Leap 16.1
sudo zypper addrepo https://download.opensuse.org/repositories/home:/imnyang/16.1/home:imnyang.repo
sudo zypper refresh
sudo zypper install saku
```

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
sudo saku install https://example.com/foo.rpm
sudo saku remove vim --clean-deps
sudo saku dup
sudo saku patch                  # install needed patches
saku list-patches --all          # list applicable or all patches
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
  means `--match-exact`; use `--xmlout` there to request XML. `completions`, `man`, `subcommand`
  and `shell` reject `--xmlout`. `--promptids` prints zypper's prompt IDs and exits
  when used on its own; combined with a command it emits `PROMPT_*=N` markers alongside saku's
  interactive prompts (plan confirmation, dependency conflict resolution, license acceptance and
  signing-key trust).
- `install` accepts RPM URLs (`http://`, `https://` and `file://`) in addition to local `.rpm`
  paths. Remote URLs are downloaded to a temporary directory and then staged like local rpm
  files; other URL schemes (such as `ftp://`) are not supported. `source-install` likewise accepts
  local and URL `.src.rpm` arguments.
- `install` accepts zypper's `+`/`~` install modifiers and `-`/`!` remove modifiers (use `--`
  before a leading `-`). Remove modifiers deselect installed packages while letting the solver
  keep dependants through replacements, matching zypper's install-remove behavior. Transaction
  commands accept the flags emitted by Ansible's `community.general.zypper` module:
  `--recommends` (default behavior; conflicts with `--no-recommends`), `--force-resolution`
  (forwarded to the solver), `--oldpackage` (allows downgrades), `--replacefiles` (commit policy)
  and `--allow-vendor-change`. `install` and `removeptf` also accept `--allow-unsigned-rpm` for
  compatibility; unsigned command-line RPMs are already accepted. `update`, `dup` and `patch`
  also accept `--force` for the same module compatibility.
- `--config`/`-c` selects saku's zypp.conf used for settings such as `repo.refresh.delay`, not
  arbitrary libzypp internals. `-c`/`-D`/`-C` and `-n` must be given before the command (zypper's
  standard global option position); the newer `--raw-cache-dir`, `--solv-cache-dir`,
  `--pkg-cache-dir` and `--servicesd-dir` options are accepted in both positions. The directory
  options are wired into libzypp's `RepoManager`/`ZConfig` paths (and passed to refresh
  cache-builder helper processes).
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
  `--disable-system-resolvables` hides installed packages from queries and the solver.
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
  written to `repos.d`, and ignored by repository-management commands such as `refresh` and
  `clean`, matching zypper.
- `source-download` downloads source RPMs for installed packages to
  `/var/cache/zypper/source-download` (root-relative) or `-d`/`--directory` and supports
  `--status`/`--dry-run`, `--delete` (default) and `--no-delete`. Existing source RPMs are matched
  by reading their RPM headers, and missing source packages require an enabled repository
  providing the matching `srcpackage`.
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
  `source-install` looks up source packages by name, glob or version and falls back from a
  named binary package to its source package like zypper's `source_find`. Wildcards matching
  several source packages install every matched package. Local `.src.rpm` files and URLs are
  staged in a temporary plaindir repository like `install ./foo.rpm`.
  `-d`/`--build-deps-only` adds the source package's build requirements, `-D`/`--no-build-deps`
  installs the source package without build dependencies (installed through libzypp after the
  transaction), and the two flags conflict. With `--download-only` a standalone source package
  is retrieved without installing it.
  `removeptf` behaves like `install` with the remove modifier applied to its plain arguments
  (explicit `+`/`~` or `-`/`!` modifiers override that) and deselects installed packages in the
  solver (using a conflict for locked packages), so dependants are preferably replaced by
  official updates rather than removed, matching zypper's removal semantics. It accepts the
  install options, including `--from`, `--force`, `--oldpackage`, `--force-resolution`,
  `--replacefiles`, `--allow-vendor-change` and `--allow-unsigned-rpm`.
- Service commands use libzypp's `.service` files; plugin services depend on installed libzypp
  plugins.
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
```

The tests in `tests/real.rs` read the running system and are skipped unless `SAKU_REAL=1` is set. They
also need a test package; the command to build it is at the top of `tests/fixtures/saku-fixture.spec`.

The C++ code that talks to libzypp is in `bridge/`, the downloader in `src/download/`.
Release notes for a tag live in `release-notes/<tag>.md` and are used by the release workflow.

## License

GPL-3.0-or-later
