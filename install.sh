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
asset="den-${version}-${target}.tar.gz"; tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
if [ -x "$install_dir/den" ] && [ "$($install_dir/den --version 2>/dev/null | awk '{print $2}')" = "${version#v}" ]; then echo "den $version is already installed"; exit 0; fi
mkdir -p "$install_dir"; curl -fL "https://github.com/$repo/releases/download/$version/$asset" -o "$tmp/$asset"; tar -xzf "$tmp/$asset" -C "$tmp"; install -m 0755 "$tmp/den" "$install_dir/den"
echo "Installed den $version at $install_dir/den"; case ":${PATH:-}:" in *:"$install_dir":*) ;; *) echo "Add $install_dir to PATH.";; esac
