Name:           hyprwake
Version:        0.3.0
Release:        1%{?dist}
Summary:        Save and restore Hyprland, sway and niri sessions
License:        MIT
URL:            https://github.com/rumen-cholakov/hyprwake
Source0:        %{name}-%{version}.tar.gz
# The crates in Cargo.lock, vendored: a build has no network.
Source1:        %{name}-%{version}-vendor.tar.gz

BuildRequires:  rust >= 1.89
BuildRequires:  cargo
BuildRequires:  gcc
BuildRequires:  git-core
BuildRequires:  sqlite
Suggests:       sqlite

%global debug_package %{nil}

%description
Hyprwake remembers the windows of a Wayland desktop: which were open, on which
workspace and in which layout, which directory each terminal was in and what it
was running. After a reboot it puts them back.

%prep
%autosetup -a 1
mkdir -p .cargo
cat > .cargo/config.toml <<EOF
[source.crates-io]
replace-with = "vendored"
[source.vendored]
directory = "vendor"
EOF

%build
cargo build --release --offline --locked
sh scripts/dist-files.sh target/release/hyprwake target/dist

%check
cargo test --offline --locked

%install
install -Dpm0755 -t %{buildroot}%{_bindir} target/release/hyprwake
install -Dpm0644 -t %{buildroot}%{_mandir}/man1 target/dist/man/*.1
install -Dpm0644 target/dist/hyprwake.bash %{buildroot}%{_datadir}/bash-completion/completions/hyprwake
install -Dpm0644 target/dist/_hyprwake %{buildroot}%{_datadir}/zsh/site-functions/_hyprwake
install -Dpm0644 target/dist/hyprwake.fish %{buildroot}%{_datadir}/fish/vendor_completions.d/hyprwake.fish

%files
%license LICENSE
%doc README.md CHANGELOG.md
%{_bindir}/hyprwake
%{_mandir}/man1/hyprwake*.1*
%{_datadir}/bash-completion/completions/hyprwake
%{_datadir}/zsh/site-functions/_hyprwake
%{_datadir}/fish/vendor_completions.d/hyprwake.fish

%changelog
* Thu Dec 31 2026 Rumen Cholakov <https://github.com/rumen-cholakov> - 0.3.0-1
- First package
