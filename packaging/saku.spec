Name:           saku
Version:        0.5.1
Release:        0
Summary:        A libzypp-based package manager
License:        GPL-3.0-or-later
Group:          System/Packages
URL:            https://github.com/imnyang/saku
Source0:        %{name}-%{version}.tar.gz
# OBS builds have no network access, so they use the vendored crates generated
# by the cargo_vendor source service (see _service). Other builds (e.g. GitHub
# Actions) fetch crates normally.
%if 0%{?_project:1}
Source1:        vendor.tar.gz
%endif
BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc-c++
BuildRequires:  cmake
BuildRequires:  pkg-config
BuildRequires:  libzypp-devel

%description
saku is a libzypp-based package manager intended as a zypper replacement.
It provides a modern CLI with grouped transaction plans, progress bars,
JSON output, capability resolution, locks, and real libzypp transactions.

%prep
%if 0%{?_project:1}
%autosetup -a1
%else
%setup -q
%endif

%build
%if 0%{?_project:1}
cargo build --release --locked --offline
%else
cargo build --release --locked
%endif

%install
install -Dm755 "${CARGO_TARGET_DIR:-target}/release/saku" %{buildroot}%{_bindir}/saku
install -d %{buildroot}%{_datadir}/bash-completion/completions
%{buildroot}%{_bindir}/saku completions bash > %{buildroot}%{_datadir}/bash-completion/completions/saku
install -d %{buildroot}%{_datadir}/zsh/site-functions
%{buildroot}%{_bindir}/saku completions zsh > %{buildroot}%{_datadir}/zsh/site-functions/_saku
install -d %{buildroot}%{_datadir}/fish/vendor_completions.d
%{buildroot}%{_bindir}/saku completions fish > %{buildroot}%{_datadir}/fish/vendor_completions.d/saku.fish
install -d %{buildroot}%{_mandir}/man1
%{buildroot}%{_bindir}/saku man > %{buildroot}%{_mandir}/man1/saku.1

%files
%license LICENSE
%{_bindir}/saku
%{_datadir}/bash-completion/completions/saku
%{_datadir}/zsh/site-functions/_saku
%{_datadir}/fish/vendor_completions.d/saku.fish
# brp-compress compresses man pages to .gz during rpmbuild.
%{_mandir}/man1/saku.1*

%changelog
* Wed Dec 23 2026 imnyang <imnyang@pm.me> - 0.5.1-0
- Add openSUSE Build Service packaging and automated release publishing
* Mon Dec 21 2026 imnyang <imnyang@pm.me> - 0.5.0-0
- Add XML output, table styles, promptids, source-download, subcommand helpers,
  releasever/plus-repo and remaining global options, exit-code alignment,
  locale performance/atomicity/removal, self-update hardening, and downloader tests
* Mon Dec 21 2026 imnyang <imnyang@pm.me> - 0.4.0-0
- Add zypper-compatible command aliases, options, services/locales/download/verify,
  parallel mirrorlist/metalink downloads, range resume, and self-update checksum hardening
* Sun Dec 20 2026 imnyang <imnyang@pm.me> - 0.3.0-0
- Add license acceptance, patches, ps/needs-rebooting, repo.refresh.delay support,
  modifyrepo/what-provides, addrepo cache flags, and update --from
* Sun Dec 20 2026 imnyang <imnyang@pm.me> - 0.2.0-0
- Add automatic refresh, repository filters, signing key prompts, and self-update
* Sat Dec 19 2026 imnyang <imnyang@pm.me> - 0.1.1-0
- Add aarch64 release builds and speed up common commands
* Fri Dec 11 2026 imnyang <imnyang@example.com> - 0.1.0-0
- Initial package
