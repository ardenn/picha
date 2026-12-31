# Picha

A desktop companion for [Immich](https://immich.app), the self-hosted photo server, for Linux with GNOME. Picha takes
photos and videos from a camera card to your server, and helps to put them in order on the way.

- **Import** only what is new from cards and folders. Each copy is checked and sorted by day.
- **Prepare** them before they are uploaded: shift wrong times, and add locations from GPX tracks, GoPro videos
  or a map. Every change is reviewed first and can be undone.
- **Upload** several files at once, with pause and retry. What Immich already has is skipped.
- **Watch** GoPro videos beside a map and charts of their telemetry, save single frames as photos, and make faster
  videos with the speed and route on top.

Picha only adds files to Immich. It never changes or deletes any there, and never touches the files on a card.

Picha isn't part of the Immich project. **[Website and documentation](https://picha.makalila.dev)**

https://github.com/user-attachments/assets/258567b8-3ac7-4bea-9d84-26663ef6b83e

![A GoPro video beside a map of its route, with charts of speed, altitude and G-force](docs/screenshots/gopro.webp)

| Library | Add locations | Review changes |
|---|---|---|
| ![Imported photos in a grid, with those without a location marked](docs/screenshots/library.webp) | ![Photos matched to a GPX track on a map](docs/screenshots/locations.webp) | ![The old and new time of each photo, before anything is written](docs/screenshots/review.webp) |

The video and screenshots show sample data, with made-up dates and places.

## Install

Download [`picha.flatpak`](https://github.com/ardenn/picha/releases/latest/download/picha.flatpak), for x86-64
computers, and install it from the folder it is in. The first command lets Flatpak get the GNOME libraries that Picha
needs:

```sh
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user picha.flatpak
```

Picha is then among your apps. It doesn't update by itself: install a [newer
release](https://github.com/ardenn/picha/releases/latest) the same way. You can also [build the Flatpak
yourself](https://picha.makalila.dev/install/#build-it-yourself).

The Flatpak can reach your home folder, `/run/media`, `/media` and `/mnt`, as it keeps the paths of your import folder
and sources.

## Connect to Immich

1. In Immich, open Account Settings, then API Keys, and make a key with these permissions only:

   | Permission | Used for |
   |---|---|
   | `user.read` | Checking the key, and showing whose it is |
   | `asset.upload` | Asking which files Immich has, and uploading |
   | `asset.read` | Finding photos that were uploaded before you used Picha, before an import |

2. Open Picha, and enter the address of the server and the key. The key is kept in your keyring, not in a file.

## Use

The [documentation](https://picha.makalila.dev/guides/import/) explains how to import, correct times, add locations,
upload, and use Picha from the command line.

## Develop

Picha needs GTK 4.22, libadwaita 1.9, libshumate 1.6, Clapper 0.10, GStreamer, exiftool and ffmpeg. On Fedora 44:

```sh
sudo dnf install gcc gtk4-devel libadwaita-devel libshumate-devel clapper-devel gstreamer1-devel \
  gstreamer1-plugins-base-devel gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-plugin-libav \
  perl-Image-ExifTool ffmpeg-free glycin-thumbnailer
cargo run -p picha-desktop
```

`dev/reset.sh` starts an Immich server to test with. Before pushing, run `cargo fmt --check`, `cargo clippy` and
`cargo nextest run`, and `cargo deny check` if the dependencies changed. GitHub runs all of them for releases,
but not the tests for a push to `main`. [`PLAN.md`](PLAN.md) has the design.
[`docs/findings.md`](docs/findings.md) has how exiftool, GoPro videos and the player turned out to behave.

Debug builds, such as from `cargo run`, keep everything apart from an installed Picha: `picha-dev` for the last part of
each path, their own API keys, and `~/Pictures/Picha Dev/Picha` as the import folder. Their title bar is striped.

The website is in `website/`, built with [Starlight](https://starlight.astro.build). `pnpm install` and `pnpm dev` there
show it while you change it.

## Issues and contributions

I made Picha mainly for my own use, and share the source in case it is useful to you.

- **Issues are welcome,** for bugs, security problems and ideas alike, but I don't promise when I'll get to them, or
  that I will. Leave out your API key, the address of your server and private photos.
- **I don't accept pull requests.** You are free to fork Picha and change it under its licence.

## How Picha was built

Picha started with a problem of my own: getting photos and videos from my cameras to Immich, in order and with the right
times and places. I worked out what it should do, how it should behave and which trade-offs to make, and I test it with
my own cameras and cards. [`PLAN.md`](PLAN.md) has those decisions and the reasons for them.

I built it with Claude, Anthropic's AI model, which typed most of the code. The design is agreed before any code is
written, and the code is there to be understood, not just to work. Picha is also how I'm learning Rust, so I'm going
through the code concept by concept, with the aim of being able to read, explain and change every line.

## Licence

GPL 3.0 or later, see [`LICENSE`](LICENSE).
