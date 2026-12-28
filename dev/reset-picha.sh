#!/usr/bin/env bash
# Start testing from scratch: empty the database of debug builds, the import folder and the test Immich server, and put the test
# files back as they were. The settings are kept. Lists what will be deleted, and asks first.
#
# The test files are in ~/Pictures/Picha Dev, with untouched copies in its hidden folder `.originals`.
set -euo pipefail

dev=$(cd "$(dirname "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}/picha-dev
config=${XDG_CONFIG_HOME:-$HOME/.config}/picha-dev/config.toml
tests="$HOME/Pictures/Picha Dev"
app=dev.makalila.Picha.Devel

fail() {
  echo "$1" >&2
  exit 1
}

if pgrep -x 'picha|picha-desktop' >/dev/null; then
  fail 'Close Picha first.'
fi
[[ -d $tests/.originals ]] || fail "There are no test files in $tests/.originals."

# The default server, its address, and the import folder.
{ read -r server; read -r url; read -r imports; } < <(python3 -I - "$config" <<'PYTHON'
import os, sys, tomllib
with open(sys.argv[1], "rb") as file:
    config = tomllib.load(file)
server = config["default"]
print(server)
print(config["servers"][server]["url"])
print(os.path.expanduser(config.get("import", {}).get("folder") or "~/Pictures/Picha Dev/Picha"))
PYTHON
)
[[ $url == http://localhost:2283/ ]] || fail "The default server, $url, isn't the test server."
case $imports in
  "$HOME"/?*) ;;
  *) fail "The import folder, $imports, isn't in your home folder." ;;
esac

echo 'This deletes:'
echo "  - The database of debug builds, with its sources and history: $data/state.db"
if [[ -d $imports ]]; then
  files=$(find "$imports" -type f | wc -l)
  copies=$(find "$imports" -type f -links 1 | wc -l)
  echo "  - Everything in the import folder: $imports"
  echo "    $files files. $copies of them have no other link on this disk, so check that you have those elsewhere."
fi
echo "  - Everything on the test server at $url"
echo "  - Changes to the files in $tests/Fuji and $tests/GoPro"
echo '    Files there without an original are kept as they are:'
(cd "$tests" && find Fuji GoPro -type f | while read -r file; do
  [[ -e .originals/$file ]] || echo "    $file"
done)
read -rp 'Type "reset" to go on: ' answer
[[ $answer == reset ]] || fail 'Nothing was deleted.'

# Built first, so that a mistake in the code doesn't leave things half done.
cargo build --quiet --manifest-path "$dev/../Cargo.toml" -p picha-cli

rm -f "$data"/state.db{,-shm,-wal}
if [[ -d $imports ]]; then
  find "$imports" -mindepth 1 -delete
fi
for source in Fuji GoPro; do
  # Deletes each file before replacing it, as the import folder can have the same one under another name.
  cp -r --remove-destination --reflink=auto --preserve=timestamps "$tests/.originals/$source" "$tests/"
  chmod -R u+w "$tests/$source"
done

# Creates the database. Looking at the files doesn't import them.
"$dev/../target/debug/picha" import --dry-run "$tests/GoPro" >/dev/null
for source in Fuji GoPro; do
  sqlite3 "$data/state.db" "INSERT INTO sources (path, name) VALUES ('${tests//\'/\'\'}/$source', '$source (test)')"
done

"$dev/reset.sh"
key=$(sed -n 's/^PICHA_IMMICH_API_KEY=//p' "$dev/.env.test")
secret-tool clear application "$app" server "$server" || true
printf %s "$key" | secret-tool store --label "Picha: API key for $server" application "$app" server "$server"

echo "Ready. Picha has two sources, Fuji (test) and GoPro (test), and an empty library."
