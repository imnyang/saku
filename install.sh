#!/bin/sh
# Installs saku from the signed RPM repository hosted on Cloudflare R2.
#
#   ./install.sh                  add the repo and install saku
#   ./install.sh --uninstall      remove saku and its repository
#
# Once installed, update saku like any other package:
#   sudo saku up saku   (or: sudo zypper up saku)
set -eu

REPO_ALIAS=${REPO_ALIAS:-saku}
REPO_URL=${REPO_URL:-https://rpm.imnya.ng/saku/tumbleweed}

die() {
    echo "install.sh: $*" >&2
    exit 1
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then "$@"; else sudo "$@"; fi
}

uninstall() {
    if rpm -q saku >/dev/null 2>&1; then
        as_root zypper --non-interactive remove saku
    fi
    if zypper --quiet lr "$REPO_ALIAS" >/dev/null 2>&1; then
        as_root zypper --non-interactive removerepo "$REPO_ALIAS"
    fi
}

main() {
    case ${1:-} in
        "") ;;
        --uninstall) uninstall; return ;;
        *) die "unknown option: $1 (only --uninstall is supported)" ;;
    esac

    command -v zypper >/dev/null || die "saku needs openSUSE (zypper was not found)"
    arch=$(uname -m)
    case "$arch" in
        x86_64|aarch64) ;;
        *) die "no $arch releases, please build from source" ;;
    esac

    if ! zypper --quiet lr "$REPO_ALIAS" >/dev/null 2>&1; then
        echo "Adding repository '$REPO_ALIAS' ($REPO_URL)"
        as_root zypper --non-interactive addrepo --refresh --check \
            --name "saku" "$REPO_URL" "$REPO_ALIAS"
    fi

    echo "Refreshing '$REPO_ALIAS' and installing saku"
    as_root zypper --non-interactive --gpg-auto-import-keys refresh "$REPO_ALIAS"
    as_root zypper --non-interactive install --from "$REPO_ALIAS" saku

    version=$(saku --version) || die "saku was installed but failed to run"
    echo "Installed $version from repository '$REPO_ALIAS'"
    echo "Update anytime with: sudo saku up saku"
}

# Called last, so that a partly downloaded script does nothing.
main "$@"
