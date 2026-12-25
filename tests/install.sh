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

# Simulate an upgrade from an installation that has only the executable.
mkdir -p "$DEN_INSTALL_DIR"
tar -xzf "$release" -C "$DEN_INSTALL_DIR" den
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
den search "A violet lighthouse marks the offline installation test." --repo "$repo" --data-dir "$tmp/empty" --full > "$tmp/result"
den daemon stop --repo "$repo"
grep 'docs/decisions.md:' "$tmp/result"
grep '^A violet lighthouse' "$tmp/result"
[ "$(git -C "$repo" write-tree)" = "$before" ]
[ ! -e "$tmp/empty" ]
# A different project pin cannot silently use the bundled model or start a download.
pin=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
printf '{"model":"hotchpotch/bekko-embedding-v1-a8m","revision":"%s"}' "$pin" > "$repo/.den/model.json"
if den daemon start --repo "$repo" --data-dir "$tmp/empty" 2>"$tmp/error"; then exit 1; fi
grep "den model fetch --revision $pin" "$tmp/error"
[ ! -e "$tmp/empty" ]
# Reject corrupt assets before the runtime can load.
set -- "$tmp/new bin"/den-assets-*/tokenizer.json
printf broken > "$1"
if den model list --data-dir "$tmp/empty" 2>"$tmp/error"; then exit 1; fi
grep 'SHA-256 mismatch' "$tmp/error"
[ "$(grep -c ' codex session-start' "$home/hooks.json")" -eq 1 ]
grep -q 'new bin/den' "$home/hooks.json"
den codex uninstall --codex-home "$home"
[ ! -e "$home/skills/den" ]
[ ! -e "$home/hooks.json" ]
[ ! -e "$HOME/.codex" ]
