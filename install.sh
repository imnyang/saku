#!/bin/sh
# Installs saku from the signed RPM repository hosted on Cloudflare R2.
#
#   ./install.sh                  ask for confirmation, add repo, install saku
#   ./install.sh --yes            skip the confirmation prompt
#   ./install.sh --uninstall      remove saku and its repository
#
# Once installed, update saku like any other package:
#   sudo saku up saku   (or: sudo zypper up saku)
set -eu

REPO_ALIAS=${REPO_ALIAS:-saku}
REPO_URL=${REPO_URL:-}
ASSUME_YES=0

detect_repo_url() {
    if [ -n "$REPO_URL" ]; then
        return
    fi
    if [ -r /etc/os-release ]; then
        # shellcheck disable=SC1091
        . /etc/os-release
        case "${ID:-}:${VERSION_ID:-}" in
            opensuse-tumbleweed:*|opensuse-microos:*|opensuse-slowroll:*)
                REPO_URL="https://rpm.imnya.ng/saku/tumbleweed"
                return
                ;;
            opensuse-leap:16.0*)
                REPO_URL="https://rpm.imnya.ng/saku/leap/16.0"
                return
                ;;
            opensuse-leap:16.1*)
                REPO_URL="https://rpm.imnya.ng/saku/leap/16.1"
                return
                ;;
            opensuse-leap:*)
                die "unsupported openSUSE Leap version: ${VERSION_ID:-unknown} (supported: 16.0, 16.1)"
                ;;
        esac
    fi
    REPO_URL="https://rpm.imnya.ng/saku/tumbleweed"
}

die() {
    echo "install.sh: $*" >&2
    exit 1
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then "$@"; else sudo "$@"; fi
}

confirm() {
    prompt=$1
    if [ "$ASSUME_YES" -eq 1 ]; then
        return 0
    fi
    if [ -r /dev/tty ]; then
        printf "%s [y/N] " "$prompt" > /dev/tty
        IFS= read -r reply < /dev/tty || reply=""
    elif [ -t 0 ]; then
        printf "%s [y/N] " "$prompt"
        IFS= read -r reply || reply=""
    else
        die "no terminal available for confirmation (re-run with --yes to proceed)"
    fi
    case "$reply" in
        y|Y|yes|YES) return 0 ;;
        *) echo "Aborted."; return 1 ;;
    esac
}

uninstall() {
    echo "This will remove the 'saku' package and repository '$REPO_ALIAS' ($REPO_URL)."
    confirm "Continue?" || return 0
    if rpm -q saku >/dev/null 2>&1; then
        as_root zypper --non-interactive remove saku
    fi
    if zypper --quiet lr "$REPO_ALIAS" >/dev/null 2>&1; then
        as_root zypper --non-interactive removerepo "$REPO_ALIAS"
    fi
}

main() {
    action=install
    for arg in "$@"; do
        case "$arg" in
            -y|--yes) ASSUME_YES=1 ;;
            --uninstall) action=uninstall ;;
            *) die "unknown option: $arg (supported: --yes, --uninstall)" ;;
        esac
    done

    command -v zypper >/dev/null || die "saku needs openSUSE (zypper was not found)"
    detect_repo_url
    if [ "$action" = uninstall ]; then
        uninstall
        return
    fi

    arch=$(uname -m)
    case "$arch" in
        x86_64|aarch64) ;;
        *) die "no $arch releases, please build from source" ;;
    esac

    if ! zypper --quiet lr "$REPO_ALIAS" >/dev/null 2>&1; then
        echo "This will add the following repository and install saku:"
        echo "  Alias: $REPO_ALIAS"
        echo "  URL:   $REPO_URL"
        echo "  Key:   $REPO_URL/repodata/repomd.xml.key"
        confirm "Add repository '$REPO_ALIAS' and install saku?" || return 0
        as_root zypper --non-interactive addrepo --refresh --check \
            --name "saku" "$REPO_URL" "$REPO_ALIAS"
    else
        echo "Repository '$REPO_ALIAS' is already configured ($REPO_URL)."
        confirm "Refresh '$REPO_ALIAS' and install/update saku?" || return 0
    fi

    if [ "$ASSUME_YES" -eq 1 ]; then
        as_root zypper --non-interactive --gpg-auto-import-keys refresh "$REPO_ALIAS"
        as_root zypper --non-interactive install --from "$REPO_ALIAS" saku
    else
        as_root zypper refresh "$REPO_ALIAS"
        as_root zypper install --from "$REPO_ALIAS" saku
    fi

    version=$(saku --version) || die "saku was installed but failed to run"
    echo "Installed $version from repository '$REPO_ALIAS'"
    echo "Update anytime with: sudo saku up saku"
}

# Called last, so that a partly downloaded script does nothing.
main "$@"
