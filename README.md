# Tidal-TUI

An unofficial full-screen terminal player for TIDAL on Windows, written in Rust.

> Not affiliated with or endorsed by TIDAL. You need your own TIDAL subscription.

## How it works

- Search, library, playlists and covers come from TIDAL's developer API, with the normal login in your browser.
- Full songs are played by the official TIDAL desktop app, which has to be installed and signed in. The player keeps its window hidden and controls it through links and Windows' media controls.
- Without the desktop app, it plays 30-second previews.
- Lyrics come from LRCLIB and credits from MusicBrainz, looked up when you open them.

## Build and run

Needs Rust on Windows.

```
cargo build --release
target\release\tidal-tui.exe
```

Windows Terminal is recommended. `--help` lists the options, such as `--calm` to turn animations off.

## Keys

| Key | |
|---|---|
| `/` | search |
| `ctrl+k` or `:` | command palette: do or find anything |
| `:s 2:34` | jump to a time (also `90`, `+15`, `50%`) |
| `space` `n` `b` | play or pause, next, previous |
| `v` `z` | now playing, full-screen visuals |
| `R` | radio of similar songs |
| `?` | all keys |

## Data kept on your PC

Your login, queue and settings are in `.tidal-cli` in your user folder. Covers and library pages are cached in `%LOCALAPPDATA%\tidal-tui`. `tidal-tui logout` removes the login, the queue, the settings and the cache.

## Credits

Based on [tidal-cli](https://github.com/lucaperret/tidal-cli) by Luca Perret (MIT).
