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

This is version 0.1.0 and only tested on Tumbleweed.

## Benchmarks

Median of 5 runs in a fresh rootless podman container, limited to 4 vCPUs (AMD Ryzen 5 8500G (12) @ 3.54 GHz) and 4 GiB RAM. Each
measurement uses a fresh container and alternates which tool runs first. The update and dup cases
start from the Tumbleweed `20261216` snapshot; everything else uses the current snapshot.

| saku command | zypper | saku | speedup |
| --- | --- | --- | --- |
| `repos` | 16 ms (16 ms – 20 ms) | 12 ms (11 ms – 15 ms) | 1.3x |
| `addrepo` | 51 ms (47 ms – 53 ms) | 12 ms (12 ms – 15 ms) | 4.1x |
| `rmrepo` | 17 ms (16 ms – 24 ms) | 12 ms (11 ms – 13 ms) | 1.5x |
| `locks` | 16 ms (15 ms – 19 ms) | 11 ms (11 ms – 14 ms) | 1.4x |
| `addlock` | 15 ms (14 ms – 17 ms) | 12 ms (11 ms – 14 ms) | 1.3x |
| `removelock` | 15 ms (14 ms – 16 ms) | 12 ms (11 ms – 15 ms) | 1.2x |
| `clean` | 21 ms (20 ms – 23 ms) | 17 ms (17 ms – 19 ms) | 1.2x |
| `search vim` | 329 ms (326 ms – 330 ms) | 318 ms (315 ms – 322 ms) | 1.0x |
| `search -d editor` | 384 ms (378 ms – 389 ms) | 371 ms (368 ms – 385 ms) | 1.0x |
| `info git` | 330 ms (324 ms – 333 ms) | 318 ms (317 ms – 321 ms) | 1.0x |
| `packages` | 740 ms (734 ms – 747 ms) | 650 ms (646 ms – 659 ms) | 1.1x |
| `packages --installed` | 405 ms (400 ms – 409 ms) | 314 ms (311 ms – 317 ms) | 1.3x |
| `packages --updates` | 330 ms (327 ms – 336 ms) | 395 ms (384 ms – 401 ms) | 0.8x |
| `refresh (unchanged)` | 2.62 s (2.40 s – 3.06 s) | 592 ms (583 ms – 618 ms) | 4.4x |
| `refresh --force` | 12.32 s (12.17 s – 13.42 s) | 1.17 s (1.16 s – 2.06 s) | 10.5x |
| `refresh (no cache)` | 14.24 s (14.01 s – 14.75 s) | 3.37 s (3.24 s – 4.38 s) | 4.2x |
| `install --dry-run git` | 367 ms (360 ms – 382 ms) | 331 ms (326 ms – 342 ms) | 1.1x |
| `update --dry-run` | 372 ms (362 ms – 391 ms) | 326 ms (315 ms – 336 ms) | 1.1x |
| `dup --dry-run` | 405 ms (399 ms – 411 ms) | 357 ms (354 ms – 374 ms) | 1.1x |
| `install sl` | 434 ms (427 ms – 1.46 s) | 417 ms (406 ms – 425 ms) | 1.0x |
| `install (3 packages)` | 3.81 s (3.60 s – 4.41 s) | 4.48 s (3.61 s – 5.48 s) | 0.9x |
| `install --download-only (3 packages)` | 2.26 s (2.18 s – 2.46 s) | 2.89 s (2.45 s – 3.35 s) | 0.8x |
| `install (3 packages, already downloaded)` | 1.95 s (1.92 s – 2.56 s) | 1.92 s (1.89 s – 1.95 s) | 1.0x |
| `reinstall sl` | 441 ms (433 ms – 464 ms) | 413 ms (407 ms – 430 ms) | 1.1x |
| `remove git` | 109 ms (105 ms – 112 ms) | 412 ms (405 ms – 429 ms) | 0.3x |
| `update` | 2.15 s (1.62 s – 2.34 s) | 2.39 s (1.95 s – 3.21 s) | 0.9x |
| `dup` | 4.10 s (4.00 s – 4.38 s) | 3.48 s (3.19 s – 6.10 s) | 1.2x |

## Installation

On openSUSE Tumbleweed, x86_64:

```sh
curl -fsSL https://imnya.ng/saku.sh | sh
```

This installs the latest release to `/usr/local`, including the man page and completions for bash, zsh
and fish. Set `PREFIX` to install somewhere else, or `VERSION` to pick a release. To remove saku, run
`./install.sh --uninstall` (or `curl -fsSL https://imnya.ng/saku.sh | sh -s -- --uninstall`).

saku is linked against libzypp, so a libzypp update may occasionally require a newer release.

To build from source instead:

```sh
sudo zypper install rust cargo gcc-c++ cmake pkg-config libzypp-devel
cargo build --release
sudo install -m755 target/release/saku /usr/local/bin/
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
```

| Command | Alias | |
| --- | --- | --- |
| `install` | `in` | Install packages |
| `reinstall` | `ri` | Reinstall packages |
| `remove` | `rm` | Remove packages |
| `update` | `up` | Update installed packages |
| `dup` | | Upgrade the distribution |
| `search` | `se` | Search packages |
| `info` | `if` | Show package details |
| `packages` | `pa` | List packages (`--installed`, `--available`, `--updates`) |
| `refresh` | `ref` | Refresh repository metadata |
| `repos` | `lr` | List repositories, or save them with `--export` |
| `addrepo`, `rmrepo` | `ar`, `rr` | Add or remove a repository |
| `locks` | `ll` | List package locks |
| `addlock`, `removelock` | `al`, `rl` | Add or remove a package lock |
| `clean` | `cc` | Delete downloaded packages (`-m`, `-M`, `-a` for metadata) |

Commands that change packages accept `--dry-run` (`-D`) and `--yes` (`-y`). Use `--json` for
machine-readable output and `--root DIR` to work on another root. See `saku help <command>` for the
rest.

## Differences from zypper

- Repositories are not refreshed automatically. Run `saku refresh` before installing or upgrading.
- **Unknown repository signing keys are trusted without asking**, where zypper would prompt. Only add
  repositories you trust.
- The transaction plan does not list packages that disappear because another package replaces them.
- There is no `--repo`, `--from`, XML output, shell mode or support for zypper plugins.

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

## License

GPL-3.0-or-later
