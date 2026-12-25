#!/bin/sh
set -eu
repo="${DEN_REPO:-onichandame/den}"
install_dir="${DEN_INSTALL_DIR:-$HOME/.local/bin}"
version="${DEN_VERSION:-}"
os=$(uname -s | tr '[:upper:]' '[:lower:]'); arch=$(uname -m)
case "$os/$arch" in
  linux/x86_64) target="linux-x86_64";; linux/aarch64|linux/arm64) target="linux-aarch64";;
  darwin/x86_64) target="macos-x86_64";; darwin/arm64) target="macos-aarch64";;
  *) echo "den: unsupported platform $os/$arch" >&2; exit 1;;
esac
if [ -z "$version" ]; then version=$(curl -fsSL "https://api.github.com/repos/$repo/releases/latest" | sed -n 's/.*"tag_name": "\([^"]*\)".*/\1/p' | head -n 1); fi
[ -n "$version" ] || { echo "den: could not determine latest release" >&2; exit 1; }
case "$version" in
  *[!v0-9.]*) echo "den: invalid release version" >&2; exit 1;;
esac
asset="den-${version}-${target}.tar.gz"
matches_version() {
  [ -x "$1" ] && reported=$("$1" --version 2>/dev/null) && [ "$reported" = "den ${version#v}" ]
}
if matches_version "$install_dir/den"; then
  echo "den $version is already installed"
  exit 0
fi

mkdir -p "$install_dir"
tmp=$(mktemp -d "$install_dir/.den-XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
curl -fL "https://github.com/$repo/releases/download/$version/$asset" -o "$tmp/$asset"
tar -xzf "$tmp/$asset" -C "$tmp" den
if [ ! -f "$tmp/den" ] || [ -L "$tmp/den" ] || [ -d "$install_dir/den" ]; then
  echo "den: expected a regular file" >&2
  exit 1
fi
chmod 0755 "$tmp/den"
if ! matches_version "$tmp/den"; then
  echo "den: $asset did not report the expected version $version" >&2
  exit 1
fi
mv -f "$tmp/den" "$install_dir/den"
echo "Installed den $version at $install_dir/den"
case ":${PATH:-}:" in *:"$install_dir":*) ;; *) echo "Add $install_dir to PATH.";; esac
