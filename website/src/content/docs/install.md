---
title: Install
description: Install Picha as a Flatpak, update it, or build it yourself.
---

You need Flatpak, and a computer with an x86-64 processor, which most have.

1. Download [`picha.flatpak`](https://github.com/ardenn/picha/releases/latest/download/picha.flatpak).
2. In the folder you downloaded it to, run:

   ```sh
   flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
   flatpak install --user picha.flatpak
   ```

   The first command lets Flatpak get the GNOME libraries that Picha needs from Flathub.

Picha is then among your apps. Next, [connect it to Immich](/connect/).

## Update

Picha doesn't update by itself. Download the [latest release](https://github.com/ardenn/picha/releases/latest), and
install it the same way. Your settings and the record of what was imported are kept.

## What it can reach

The Flatpak can use your home folder, `/run/media`, `/media` and `/mnt`, as Picha comes back to your import folder and
sources by their paths. It uses the network for your Immich server and for the maps, which come from OpenStreetMap.

## Build it yourself

For changes that haven't been released yet, build the Flatpak. You need Git, Flatpak, and about 5 GB of space for the
tools.

```sh
git clone https://github.com/ardenn/picha.git
cd picha
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user flathub org.flatpak.Builder org.gnome.Sdk//51 org.freedesktop.Sdk.Extension.rust-stable//26.08
packaging/build-flatpak.sh --install
```

To update it, run `git pull` and the last command again. The build also leaves a bundle in
`target/flatpak/picha.flatpak`, which you can install on other computers.

## Without Flatpak

The [README](https://github.com/ardenn/picha#develop) lists the libraries needed to build Picha with Cargo.
