# Picha

A desktop companion for [Immich](https://immich.app), the self-hosted photo server, for Linux with GNOME. Picha takes
photos and videos from a camera card to your server, and helps to put them in order on the way.

- **Import** only what is new from cards and folders. Each copy is checked and sorted by day.
- **Prepare** them before they are uploaded: shift wrong times, and add locations from GPX tracks, GoPro videos
  or a map. Every change is reviewed first and can be undone.
- **Upload** several files at once, with pause and retry. What Immich already has is skipped.
- **Watch** GoPro videos beside a map and charts of their telemetry, save single frames as photos, and export copies
  with the speed and route on top.

Picha only adds files to Immich. It never changes or deletes any there, and never touches the files on a card.

Picha isn't part of the Immich project.

https://github.com/user-attachments/assets/258567b8-3ac7-4bea-9d84-26663ef6b83e

![A GoPro video beside a map of its route, with charts of speed, altitude and G-force](docs/screenshots/gopro.webp)

| Library | Add locations | Review changes |
|---|---|---|
| ![Imported photos in a grid, with those without a location marked](docs/screenshots/library.webp) | ![Photos matched to a GPX track on a map](docs/screenshots/locations.webp) | ![The old and new time of each photo, before anything is written](docs/screenshots/review.webp) |

The video and screenshots show sample data, with made-up dates and places.

## Install

There is no release to download yet, so build the Flatpak yourself. This needs about 5 GB of space for the tools:

```sh
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak install --user flathub org.flatpak.Builder org.gnome.Sdk//51 org.freedesktop.Sdk.Extension.rust-stable//26.08
packaging/build-flatpak.sh --install
```

Picha is then among your apps. The bundle in `target/flatpak/picha.flatpak` can be installed on other computers with
`flatpak install --user picha.flatpak`.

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

1. **Add a source**, such as a camera card, and import from it. Files go to `~/Pictures/Picha` unless you choose another
   folder in the preferences.
2. **Look through the library.** Photos without a location are marked. Select files to shift their time or add a
   location. Do this before uploading, as Picha doesn't change uploaded files.
3. **Upload**, all that is new or only the selected files.

Opening a GPX file with Picha adds locations from it to the photos that have none.

### On the command line

```sh
picha server add            # connect to a server
picha import <folder>       # copy what is new into the import folder
picha sync                  # upload what is new
picha telemetry <video>     # show what a GoPro recorded
```

With the Flatpak, start each with `flatpak run --command=picha dev.makalila.Picha` instead of `picha`.

## Files

| What | Installed as a Flatpak | Built with `cargo build --release` |
|---|---|---|
| Settings | `~/.var/app/dev.makalila.Picha/config/picha/` | `~/.config/picha/` |
| Database | `~/.var/app/dev.makalila.Picha/data/picha/` | `~/.local/share/picha/` |
| Log | `~/.var/app/dev.makalila.Picha/.local/state/picha/` | `~/.local/state/picha/` |

The two don't share anything, API keys included. Neither do debug builds, such as from `cargo run`, which have
`picha-dev` for the last part of each path and import into `~/Pictures/Picha Dev/Picha`. Their title bar is striped.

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
