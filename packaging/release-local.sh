#!/usr/bin/env bash
# Builds a release of Picha into a Flatpak repository on this computer, for `flatpak update` or an app store to install.
# Takes a commit, branch or tag, or else builds main. Changes that aren't committed are left out.
#
# Needs the same from Flathub as build-flatpak.sh. To connect Flatpak to the repository, once:
#   flatpak remote-add --user --no-gpg-verify picha-local ~/.local/share/picha-releases/repo
set -euo pipefail

cd "$(dirname "$0")/.."
id=dev.makalila.Picha
releases=${XDG_DATA_HOME:-$HOME/.local/share}/picha-releases
out=$PWD/target/flatpak
source=$out/source
commit=$(git rev-parse --verify "${1:-main}^{commit}")
name=$(git describe --tags --always "$commit")

mkdir -p "$out" "$releases/backups"
rm -rf "$source"
mkdir "$source"
git archive "$commit" | tar -x -C "$source"

# A newer Picha may change the database so that an older one can't open it.
database=$HOME/.var/app/$id/data/picha/state.db
if [[ -f $database ]]; then
  backup=$releases/backups/$(date +%Y-%m-%d-%H%M%S)-before-$name.db
  python3 - "$database" "$backup" <<'PYTHON'
import sqlite3
import sys
from pathlib import Path

source = sqlite3.connect(Path(sys.argv[1]).as_uri() + "?mode=ro", uri=True)
target = sqlite3.connect(sys.argv[2])
source.backup(target)
PYTHON
  echo "Copied the database to $backup"
fi

python3 "$source/packaging/cargo-sources.py"
flatpak run org.flatpak.Builder --user --force-clean --disable-rofiles-fuse --state-dir="$out/state" \
  --subject="Picha $name" --repo="$releases/repo" "$out/build" "$source/packaging/$id.yml"
# Lists the app for app stores, and keeps the last five builds.
flatpak build-update-repo --title="Picha on this computer" --prune --prune-depth=4 "$releases/repo"
rm -rf "$source"

echo "Built Picha $name into $releases/repo"
