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
# Simulate a managed older release, then force an actual binary replacement.
den codex install
skill="$HOME/.codex/skills/den/SKILL.md"
receipt="$HOME/.codex/skills/den/.install.json"
cp "$skill" "$tmp/expected"
printf 'old skill' > "$skill"
# SHA-256 of the exact bytes above, without a trailing newline.
sed 's/"skill_sha256": "[^"]*"/"skill_sha256": "752eed612c883c85bc85f388e32f56af763eda7561a9f58bcd86cb7449034fb3"/' "$receipt" > "$tmp/old"
mv "$tmp/old" "$receipt"
den codex status | grep -q 'update available'
chmod -x "$DEN_INSTALL_DIR/den"
if ARCHIVE="$tmp/no-download" sh "$installer" 2>"$tmp/error"; then
  echo "Expected a failed download" >&2
  exit 1
fi
[ "$(cat "$skill")" = 'old skill' ]
sh "$installer"
cmp "$skill" "$tmp/expected"
den codex status | grep -q 'Skill: installed'
[ "$(grep -c ' codex session-start' "$HOME/.codex/hooks.json")" -eq 1 ]

# An update conflict must leave both the edit and the upgraded CLI usable.
printf 'local edit' > "$skill"
chmod -x "$DEN_INSTALL_DIR/den"
sh "$installer" 2>"$tmp/warning"
grep -q 'Codex update failed' "$tmp/warning"
[ "$(cat "$skill")" = 'local edit' ]
[ "$(den --version)" = "den ${DEN_VERSION#v}" ]
den codex uninstall
ARCHIVE="$tmp/no-download" sh "$installer"
[ "$(cat "$skill")" = 'local edit' ]
[ ! -e "$receipt" ]
[ ! -e "$HOME/.codex/hooks.json" ]
mv "$HOME/.codex" "$tmp/uninstalled"

home="$tmp/codex home"
den codex install --codex-home "$home"
[ -f "$home/skills/den/SKILL.md" ]

# A moved binary must replace its old registration and leave a single hook.
mv "$DEN_INSTALL_DIR" "$tmp/new bin"
export DEN_INSTALL_DIR="$tmp/new bin" PATH="$tmp/new bin:$PATH"
rm "$home/skills/den/SKILL.md"
ARCHIVE="$tmp/no-download" sh "$installer" --codex-home "$home"
cmp "$home/skills/den/SKILL.md" "$tmp/expected"
den codex status --codex-home "$home"

# A moved installation must work on first use without any user data.
repo="$tmp/project"
git init -q "$repo"
mkdir "$repo/docs"
cp "$(dirname "$installer")/.gitattributes" "$repo/"
cp "$(dirname "$installer")/docs/decisions.md" "$repo/docs/"
git -C "$repo" check-attr den-knowledge -- docs/decisions.md | grep 'den-knowledge: set'
git -C "$repo" add .gitattributes docs/decisions.md
before=$(git -C "$repo" write-tree)
echo 'A violet lighthouse marks the offline installation test.' >> "$repo/docs/decisions.md"
den search "A violet lighthouse marks the offline installation test." --repo "$repo" --full > "$tmp/result"
den daemon stop --repo "$repo"
grep 'docs/decisions.md:' "$tmp/result"
grep '^A violet lighthouse' "$tmp/result"
[ "$(git -C "$repo" write-tree)" = "$before" ]
[ ! -e "$repo/.den/model.json" ]
[ "$(grep -c ' codex session-start' "$home/hooks.json")" -eq 1 ]
grep -q 'new bin/den' "$home/hooks.json"
den codex uninstall --codex-home "$home"
[ ! -e "$home/skills/den" ]
[ ! -e "$home/hooks.json" ]
[ ! -e "$HOME/.codex" ]
