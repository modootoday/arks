%{!?arks_version: %global arks_version 1.3.0}
%{!?arks_release: %global arks_release 1}

Name:           arks
Version:        %{arks_version}
Release:        %{arks_release}%{?dist}
Summary:        Native Rust Git-compatible CLI, daemon, forge client, and self-hosted server

License:        Apache-2.0 OR MIT
URL:            https://arks.build/
Source0:        https://github.com/modootoday/arks/archive/refs/tags/v%{version}.tar.gz

ExclusiveArch:  x86_64 aarch64
BuildRequires:  cargo >= 1.88
BuildRequires:  rust >= 1.88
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
* Wed Dec 02 2026 modootoday release maintainers - 1.3.0-1
- Add Fedora/RHEL/Rocky RPM spec template for arks single-binary packaging.
