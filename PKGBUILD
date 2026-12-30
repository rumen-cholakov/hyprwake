# Maintainer: Rumen Cholakov <https://github.com/rumen-cholakov>

pkgname=hyprwake
pkgver=0.2.0
pkgrel=1
pkgdesc="Save and restore Hyprland, sway and niri sessions, including terminal directories and TUI sessions"
arch=('x86_64' 'aarch64')
url="https://github.com/rumen-cholakov/hyprwake"
license=('MIT')
depends=('gcc-libs' 'glibc')
makedepends=('cargo')
optdepends=(
  'hyprland: one of the compositors it works with'
  'sway: one of the compositors it works with'
  'niri: one of the compositors it works with'
  'sqlite: resume codex, opencode and other agents'
  'uwsm: launch restored applications in their own systemd scopes'
)
source=("$pkgname-$pkgver.tar.gz::$url/archive/refs/tags/v$pkgver.tar.gz")
sha256sums=('SKIP')

prepare() {
  cd "$pkgname-$pkgver"
  export RUSTUP_TOOLCHAIN=stable
  cargo fetch --locked --target "$(rustc -vV | sed -n 's/host: //p')"
}

build() {
  cd "$pkgname-$pkgver"
  export RUSTUP_TOOLCHAIN=stable
  export CARGO_TARGET_DIR=target
  cargo build --frozen --release
  scripts/dist-files.sh target/release/hyprwake target/dist
}

check() {
  cd "$pkgname-$pkgver"
  export RUSTUP_TOOLCHAIN=stable
  # The suite needs no compositor: hyprctl and /proc both sit behind traits.
  cargo test --frozen
}

package() {
  cd "$pkgname-$pkgver"
  install -Dm0755 -t "$pkgdir/usr/bin/" "target/release/$pkgname"
  install -Dm0644 -t "$pkgdir/usr/share/man/man1/" target/dist/man/*.1
  install -Dm0644 target/dist/hyprwake.bash "$pkgdir/usr/share/bash-completion/completions/hyprwake"
  install -Dm0644 target/dist/_hyprwake "$pkgdir/usr/share/zsh/site-functions/_hyprwake"
  install -Dm0644 target/dist/hyprwake.fish "$pkgdir/usr/share/fish/vendor_completions.d/hyprwake.fish"
  install -Dm0644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
  install -Dm0644 README.md "$pkgdir/usr/share/doc/$pkgname/README.md"
}
