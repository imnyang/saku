# Dummy package for the local rpm tests in tests/real.rs. Build it with:
#   tests/fixtures/build-fixture-rpm.sh
# or directly with:
#   rpmbuild -bb --define "_rpmdir $PWD/tests/fixtures/rpms" \
#     --define "_build_name_fmt %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" \
#     tests/fixtures/saku-fixture.spec
Name:           saku-fixture
Version:        1.0
Release:        1
Summary:        Dummy package for saku tests
License:        GPL-3.0-or-later
BuildArch:      noarch

%description
Empty package used to test installing local rpm files.

%files
