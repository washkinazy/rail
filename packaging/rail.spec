%global debug_package %{nil}

Name:           rail
# x-release-please-start-version
Version:        0.9.1
# x-release-please-end
Release:        1%{?dist}
Summary:        GTK status panel for Wayland
License:        MIT
URL:            https://github.com/washkinazy/rail
Source0:        https://github.com/washkinazy/rail/archive/refs/tags/v%{version}.tar.gz#/%{name}-%{version}.tar.gz

BuildRequires:  rust >= 1.89
BuildRequires:  cargo
BuildRequires:  gcc
BuildRequires:  pkgconf-pkg-config
BuildRequires:  gtk4-devel
BuildRequires:  gtk4-layer-shell-devel
BuildRequires:  systemd-rpm-macros
Requires:       wireplumber
Requires:       pulseaudio-utils
Requires:       pipewire-utils
Requires:       iproute
Requires:       NetworkManager
Suggests:       btop
Suggests:       kitty
Suggests:       pavucontrol-qt
Provides:       vantage = %{version}-%{release}
Obsoletes:      vantage < %{version}-%{release}

%description
Rail is a GTK 4 status panel for Wayland with workspace, audio, privacy,
network and tray controls.

%prep
%autosetup

%build
cargo build --workspace --release --locked

%check
cargo test --workspace --release --locked --offline
test "$(target/release/%{name} --version)" = "%{name} %{version}"

%install
install -Dm755 target/release/%{name} %{buildroot}%{_bindir}/%{name}
install -Dm644 packaging/rail.service %{buildroot}%{_userunitdir}/rail.service
sed -i 's|%%h/.local/bin/|%{_bindir}/|' %{buildroot}%{_userunitdir}/rail.service

%post
%systemd_user_post rail.service

%preun
%systemd_user_preun rail.service

%postun
%systemd_user_postun rail.service

%files
%license LICENSE
%doc README.md CHANGELOG.md config.example.kdl docs
%{_bindir}/%{name}
%{_userunitdir}/rail.service
