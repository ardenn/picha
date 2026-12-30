---
title: Install
description: Build and install Picha as a Flatpak.
---

There is no release to download yet, so build the Flatpak yourself. You need Git, Flatpak, and about 5 GB of space for
the tools.

```sh
git clone https://github.com/ardenn/picha.git
cd picha
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user flathub org.flatpak.Builder org.gnome.Sdk//51 org.freedesktop.Sdk.Extension.rust-stable//26.08
packaging/build-flatpak.sh --install
```

Picha is then among your apps. Next, [connect it to Immich](/connect/).

## On another computer

The build also leaves a bundle, which you can copy to another computer and install there:

```sh
flatpak install --user target/flatpak/picha.flatpak
```

## Update

Get the changes and build again. Your settings and the record of what was imported are kept.

```sh
git pull
packaging/build-flatpak.sh --install
```

## What it can reach

The Flatpak can use your home folder, `/run/media`, `/media` and `/mnt`, as Picha comes back to your import folder and
sources by their paths. It uses the network for your Immich server and for the maps, which come from OpenStreetMap.

## Without Flatpak

The [README](https://github.com/ardenn/picha#develop) lists the libraries needed to build Picha with Cargo.
