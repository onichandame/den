#!/bin/sh
set -eu
repo="${DEN_REPO:-onichandame/den}"
install_dir="${DEN_INSTALL_DIR:-$HOME/.local/bin}"
version="${DEN_VERSION:-}"
codex_home="${HOME:+$HOME/.codex}"
if [ "$#" -ne 0 ]; then
  if [ "$#" -ne 2 ] || [ "$1" != --codex-home ] || [ -z "$2" ]; then
    echo "Usage: sh install.sh [--codex-home DIRECTORY]" >&2
    exit 1
  fi
  codex_home=$2
fi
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
mkdir -p "$install_dir"
tmp=$(mktemp -d "$install_dir/.den-XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
# Support both single-file releases and legacy releases with adjacent assets.
has_bundle() {
  models=$("$1" model list --data-dir "$tmp/empty" 2>/dev/null) && [ -n "$models" ]
}
has_embedded_model() {
  "$1" --help 2>/dev/null | grep -q '^Embedded encoder'
}
update_codex() {
  # A standalone skill is not an opt-in. Let den validate its receipt and files.
  [ -n "$codex_home" ] && [ -f "$codex_home/skills/den/.install.json" ] || return 0
  if ! "$install_dir/den" codex install --codex-home "$codex_home"; then
    echo "den: CLI installed, but Codex update failed. Resolve the error above and rerun the installer." >&2
  fi
}
if matches_version "$install_dir/den" && { has_embedded_model "$install_dir/den" || has_bundle "$install_dir/den"; }; then
  echo "den $version is already installed"
  update_codex
  exit 0
fi

curl -fL "https://github.com/$repo/releases/download/$version/$asset" -o "$tmp/$asset"
bundle=$(tar -tzf "$tmp/$asset" | sed -n 's,^\(den-assets-[a-zA-Z0-9_.-]*\)/model.onnx$,\1,p')
case "$bundle" in
  '') tar -xzf "$tmp/$asset" -C "$tmp" den ;;
  *[!a-zA-Z0-9_.-]*) echo "den: invalid bundle name" >&2; exit 1 ;;
  *) tar -xzf "$tmp/$asset" -C "$tmp" den "$bundle" ;;
esac
if [ ! -f "$tmp/den" ] || [ -L "$tmp/den" ] || [ -d "$install_dir/den" ]; then
  echo "den: expected a regular file" >&2
  exit 1
fi
chmod 0755 "$tmp/den"
if ! matches_version "$tmp/den"; then
  echo "den: $asset did not report the expected version $version" >&2
  exit 1
fi
if [ -z "$bundle" ]; then
  case "$version" in
    v0.1.*|v0.2.*|v0.3.0|v0.3.1) ;;
    *) has_embedded_model "$tmp/den" || { echo "den: missing offline model in $asset" >&2; exit 1; } ;;
  esac
else
  if [ -L "$tmp/$bundle" ] || [ -L "$install_dir/$bundle" ] || ! has_bundle "$tmp/den"; then
    echo "den: invalid offline bundle in $asset" >&2
    exit 1
  fi
  for file in "$tmp/$bundle/"* "$tmp/$bundle/Bekko-LICENSE.txt" "$tmp/$bundle/ONNX-LICENSE.txt" "$tmp/$bundle/ThirdPartyNotices.txt"; do
    [ -f "$file" ] && [ ! -L "$file" ] || { echo "den: invalid bundle entry $file" >&2; exit 1; }
  done
  # Publish assets first. Updates with the same model and runtime reuse the directory.
  mkdir -p "$install_dir/$bundle"
  for file in "$tmp/$bundle/"*; do
    dest="$install_dir/$bundle/${file##*/}"
    [ ! -d "$dest" ] && [ ! -L "$dest" ] || exit 1
    cmp -s "$file" "$dest" || mv -f "$file" "$dest"
  done
fi
mv -f "$tmp/den" "$install_dir/den"
echo "Installed den $version at $install_dir/den"
case ":${PATH:-}:" in *:"$install_dir":*) ;; *) echo "Add $install_dir to PATH.";; esac
update_codex
