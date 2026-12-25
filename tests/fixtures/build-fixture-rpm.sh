#!/bin/sh
# Builds the dummy binary and source RPMs for the local-rpm and source-install
# integration tests in tests/real.rs. Requires rpm-build (`rpmbuild`).
set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(CDPATH= cd -- "$script_dir/../.." && pwd)
out_dir="$repo_root/tests/fixtures/rpms"

if ! command -v rpmbuild >/dev/null 2>&1; then
    echo "error: rpmbuild is required (install the rpm-build package)" >&2
    exit 1
fi

mkdir -p "$out_dir"
for spec in saku-fixture.spec saku-fixture-extra.spec; do
    rpmbuild -bb \
        --define "_rpmdir $out_dir" \
        --define "_build_name_fmt %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" \
        "$script_dir/$spec"
    rpmbuild -bs \
        --define "_srcrpmdir $out_dir" \
        --define "_sourcedir $script_dir" \
        --define "_specdir $script_dir" \
        "$script_dir/$spec"
done
