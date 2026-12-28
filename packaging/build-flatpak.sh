#!/usr/bin/env bash
# Builds the Flatpak and writes it to target/flatpak/picha.flatpak. With --install, it is also installed for this user.
#
# Needs these from Flathub: org.flatpak.Builder, org.gnome.Sdk//51 and org.freedesktop.Sdk.Extension.rust-stable//26.08.
set -euo pipefail

cd "$(dirname "$0")/.."
out=$PWD/target/flatpak
id=dev.makalila.Picha
mkdir -p "$out"

python3 packaging/cargo-sources.py
flatpak run org.flatpak.Builder --user --force-clean --disable-rofiles-fuse --state-dir="$out/state" \
  --repo="$out/repo" "$out/build" "packaging/$id.yml"
flatpak build-bundle "$out/repo" "$out/picha.flatpak" "$id" \
  --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo
echo "Built $out/picha.flatpak"

if [[ ${1:-} == --install ]]; then
  flatpak install --user --noninteractive --reinstall "$out/picha.flatpak"
fi
