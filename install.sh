#!/bin/sh
# Installs saku from the latest GitHub release.
#
#   ./install.sh                  install to /usr
#   PREFIX=/usr/local ./install.sh    install somewhere else
#   VERSION=0.3.0 ./install.sh    install a certain version
#   ./install.sh --uninstall      remove it again (same PREFIX)
#
# /usr is the default because openSUSE's sudo secure_path leaves out
# /usr/local/bin, so a binary installed there is invisible to "sudo saku".
set -eu

RELEASES=https://github.com/imnyang/saku/releases
PREFIX=${PREFIX:-/usr}
VERSION=${VERSION:-}

PROGRAM=bin/saku
DATA="share/man/man1/saku.1
share/bash-completion/completions/saku
share/zsh/site-functions/_saku
share/fish/vendor_completions.d/saku.fish"

die() {
    echo "install.sh: $*" >&2
    exit 1
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then "$@"; else sudo "$@"; fi
}

download() {
    curl --proto '=https' -fsSL --retry 3 -o "$2" "$1" || die "cannot download $1"
}

uninstall() {
    for file in $PROGRAM $DATA; do
        if [ -e "$PREFIX/$file" ]; then
            as_root rm -f "$PREFIX/$file"
            echo "Removed $PREFIX/$file"
        fi
    done
}

main() {
    case ${1:-} in
        "") ;;
        --uninstall) uninstall; return ;;
        *) die "unknown option: $1 (only --uninstall is supported)" ;;
    esac

    command -v zypper >/dev/null || die "saku needs openSUSE (zypper was not found)"
    for tool in curl tar gzip sha256sum; do
        command -v "$tool" >/dev/null || die "$tool is required, try: sudo zypper install $tool"
    done
    arch=$(uname -m)
    case "$arch" in
        x86_64|aarch64) ;;
        *) die "no $arch releases, please build from source" ;;
    esac

    if [ -n "$VERSION" ]; then
        url=$RELEASES/download/v${VERSION#v}
    else
        url=$RELEASES/latest/download
    fi
    archive=saku-$arch.tar.gz

    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    trap 'exit 1' HUP INT TERM

    echo "Downloading $url/$archive"
    download "$url/$archive" "$work/$archive"
    download "$url/$archive.sha256" "$work/$archive.sha256"
    (cd "$work" && sha256sum --check --quiet "$archive.sha256") || die "the checksum does not match"
    tar -xzf "$work/$archive" -C "$work" --no-same-owner

    # libzypp has no stable ABI. Resolve every symbol before replacing anything.
    version=$(LD_BIND_NOW=1 "$work/$PROGRAM" --version) ||
        die "this release does not work with the installed libzypp. Update the system or build from source"

    as_root install -Dm755 "$work/$PROGRAM" "$PREFIX/$PROGRAM"
    for file in $DATA; do
        as_root install -Dm644 "$work/$file" "$PREFIX/$file"
    done
    echo "Installed $version to $PREFIX/$PROGRAM"

    found=$(command -v saku || true)
    if [ "$found" != "$PREFIX/$PROGRAM" ]; then
        echo "Note: your shell runs ${found:-no saku}, not $PREFIX/$PROGRAM. Check PATH."
    fi
    case ":$PATH:" in
        *":$PREFIX/bin:"*) ;;
        *) echo "Note: $PREFIX/bin is not on your PATH. \"sudo saku\" will not find it either." ;;
    esac
}

# Called last, so that a partly downloaded script does nothing.
main "$@"
