%{!?arks_version: %global arks_version 2.2.5}
%{!?arks_release: %global arks_release 1}

Name:           arks
Version:        %{arks_version}
Release:        %{arks_release}%{?dist}
Summary:        Native Rust Git-compatible CLI, daemon, forge client, and self-hosted server

License:        Apache-2.0 OR MIT
URL:            https://arks.build/
Source0:        https://github.com/modootoday/arks/archive/refs/tags/v%{version}.tar.gz

ExclusiveArch:  x86_64 aarch64
BuildRequires:  cargo >= 1.89
BuildRequires:  rust >= 1.89
BuildRequires:  gcc

%description
arks for Git is a single-binary native Rust Git-compatible revision CLI,
daemon, independent forge client, and self-hosted Git server built for
multi-session revision contention.

%prep
%autosetup -n arks-%{version}

%build
cargo build --locked --release -p arks

%install
install -Dm755 target/release/arks %{buildroot}%{_bindir}/arks

%check
%{buildroot}%{_bindir}/arks --version

%files
%license LICENSE LICENSE-APACHE LICENSE-MIT
%doc README.md
%{_bindir}/arks

%changelog
* Fri Dec 18 2026 modootoday release maintainers - 2.2.5-1
- Prepare v2.2.5 GA patch release.

* Mon Dec 14 2026 modootoday release maintainers - 2.2.4-1
- Prepare v2.2.4 GA patch release.

* Thu Dec 10 2026 modootoday release maintainers - 2.2.3-1
- Prepare v2.2.3 GA patch release.

* Thu Dec 10 2026 modootoday release maintainers - 2.2.2-1
- Prepare v2.2.2 GA patch release.

* Thu Dec 10 2026 modootoday release maintainers - 2.2.1-1
- Prepare v2.2.1 GA patch release.

* Wed Dec 09 2026 modootoday release maintainers - 2.2.0-1
- Prepare v2.2.0 GA feature release.

* Wed Dec 09 2026 modootoday release maintainers - 2.1.0-1
- Prepare v2.1.0 GA feature release.

* Fri Dec 04 2026 modootoday release maintainers - 2.0.2-1
- Prepare v2.0.2 GA maintenance patch release.

* Fri Dec 04 2026 modootoday release maintainers - 2.0.1-1
- Prepare v2.0.1 GA maintenance patch release.

* Thu Dec 03 2026 modootoday release maintainers - 2.0.0-1
- Prepare v2.0.0 GA release packaging (MSRV Rust 1.89).

* Wed Dec 02 2026 modootoday release maintainers - 1.3.0-1
- Add Fedora/RHEL/Rocky RPM spec template for arks single-binary packaging.
