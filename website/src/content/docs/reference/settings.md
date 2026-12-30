---
title: Settings, files and shortcuts
description: Where Picha keeps its files, what is in its settings, and its keyboard shortcuts.
---

## Files

| What | Installed as a Flatpak | Built with Cargo |
|---|---|---|
| Settings | `~/.var/app/dev.makalila.Picha/config/picha/` | `~/.config/picha/` |
| Database | `~/.var/app/dev.makalila.Picha/data/picha/` | `~/.local/share/picha/` |
| Log | `~/.var/app/dev.makalila.Picha/.local/state/picha/` | `~/.local/state/picha/` |

The two don't share anything, API keys included. The database remembers what was imported and uploaded, and what to
undo. Keep it if you move to another computer.

## Settings

You can change most settings in the preferences. They are saved in `config.toml`:

```toml
default = "home"

[servers.home]
name = "Home"
url = "https://photos.example.com"

[import]
folder = "~/Pictures/Picha"

[upload]
concurrency = 3
keep_awake = true

[geotag]
gpx_dirs = ["~/Tracks"]
exact_window_secs = 10
max_interpolation_secs = 120
default_timezone = "Africa/Nairobi"
```

A misspelt setting is an error, rather than being ignored.

## Keyboard shortcuts

| Where | Keys | What they do |
|---|---|---|
| Anywhere | <kbd>Ctrl</kbd> + <kbd>,</kbd> | Preferences |
| | <kbd>Ctrl</kbd> + <kbd>?</kbd> | All shortcuts |
| | <kbd>F10</kbd> | Main menu |
| Library | <kbd>Ctrl</kbd> + <kbd>A</kbd> | Select all |
| | <kbd>Delete</kbd> | Move saved frames to the trash |
| Viewer | <kbd>←</kbd> <kbd>→</kbd> | Previous or next file |
| | <kbd>F11</kbd> | Full screen |
| | <kbd>Esc</kbd> | Leave full screen, or close |
| Videos | <kbd>Space</kbd> | Play or pause |
| | <kbd>,</kbd> <kbd>.</kbd> | One frame back or forwards |
| | <kbd>S</kbd> | Save the frame |
