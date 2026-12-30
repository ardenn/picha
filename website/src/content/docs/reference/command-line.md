---
title: Command line
description: Import, upload and read telemetry from a terminal.
---

With the Flatpak, start each command with `flatpak run --command=picha dev.makalila.Picha` instead of `picha`. An alias
makes that shorter:

```sh
alias picha='flatpak run --command=picha dev.makalila.Picha'
```

`picha <command> --help` lists all options.

## Import

```sh
picha import /run/media/$USER/CARD --dry-run --verbose   # list what would be copied
picha import /run/media/$USER/CARD
```

This doesn't look for photos that are in Immich already, as the window does.

## Upload

```sh
picha sync
```

:::caution
`picha sync` also uploads photos without a location, and doesn't ask first.
:::

## Servers

```sh
picha server add              # asks for a name, address and key
picha server list
picha server status           # checks the connection
picha server edit home        # changes the name, address or key
picha server default home
picha server remove home
```

On a computer without a keyring, give the key in an environment variable with the server's ID, such as
`PICHA_IMMICH_API_KEY_HOME` for `home`.

## Telemetry

```sh
picha telemetry GX010042.MP4                       # a summary
picha telemetry GX010042.MP4 --gpx ride.gpx        # also --csv and --geojson
picha telemetry GX010042.MP4 --overlay ride.mp4    # a copy with the speed and route on top
```

All parts of a long recording are read together, except for `--overlay`. Existing files are never replaced.
