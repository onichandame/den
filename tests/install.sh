#!/bin/sh
# Exercise the native release archive with an isolated HOME and a local curl stub.
set -eu
installer="$(dirname "$0")/../install.sh"
release=$1
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home" DEN_INSTALL_DIR="$tmp/den bin" DEN_VERSION="$2"
export DEN_REPO=onichandame/den
export PATH="$tmp:$PATH" ARCHIVE="$release" ASSET="${release##*/}"
mkdir "$HOME"
cat > "$tmp/curl" <<'EOF'
#!/bin/sh
set -eu
[ "$2" = "https://github.com/onichandame/den/releases/download/$DEN_VERSION/$ASSET" ]
[ "$3" = -o ]
cp "$ARCHIVE" "$4"
EOF
chmod +x "$tmp/curl"

[ "$(tar -tzf "$release")" = den ]
sh "$installer"
[ "$("$DEN_INSTALL_DIR/den" --version)" = "den ${DEN_VERSION#v}" ]
ARCHIVE="$tmp/no-download" sh "$installer"
[ ! -e "$HOME/.codex" ]

export PATH="$DEN_INSTALL_DIR:$PATH"
home="$tmp/codex home"
den codex install --codex-home "$home"
[ -f "$home/skills/den/SKILL.md" ]

# A moved binary must replace its old registration and leave a single hook.
mv "$DEN_INSTALL_DIR" "$tmp/new bin"
export PATH="$tmp/new bin:$PATH"
den codex install --codex-home "$home"
den codex status --codex-home "$home"
[ "$(grep -c ' codex session-start' "$home/hooks.json")" -eq 1 ]
grep -q 'new bin/den' "$home/hooks.json"
den codex uninstall --codex-home "$home"
[ ! -e "$home/skills/den" ]
[ ! -e "$home/hooks.json" ]
[ ! -e "$HOME/.codex" ]
