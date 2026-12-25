# Second dummy package so wildcard source-install tests have more than one
# matching source package. Build it with tests/fixtures/build-fixture-rpm.sh.
Name:           saku-fixture-extra
Version:        2.0
Release:        1
Summary:        Second dummy package for saku tests
License:        GPL-3.0-or-later
BuildArch:      noarch

%description
Empty package used to test installing multiple wildcard source packages.

%files
