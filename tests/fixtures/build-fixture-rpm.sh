#!/bin/sh
# Builds tests/fixtures/rpms/saku-fixture-1.0-1.noarch.rpm for the local-rpm
# integration tests in tests/real.rs. Requires rpm-build (`rpmbuild`).
set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(CDPATH= cd -- "$script_dir/../.." && pwd)

if ! command -v rpmbuild >/dev/null 2>&1; then
    echo "error: rpmbuild is required (install the rpm-build package)" >&2
    exit 1
fi

mkdir -p "$repo_root/tests/fixtures/rpms"
rpmbuild -bb \
    --define "_rpmdir $repo_root/tests/fixtures/rpms" \
    --define "_build_name_fmt %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" \
    "$repo_root/tests/fixtures/saku-fixture.spec"
