# Tidal-TUI

An unofficial full-screen terminal player for TIDAL on Windows, written in Rust.

> [!IMPORTANT]
> **This is an unofficial, independent project. It is not made by, affiliated with, endorsed by or supported by TIDAL.**
> TIDAL and its logo are trademarks of their owner. You need your own TIDAL subscription, and TIDAL's terms apply to your use of its service.

Based on [tidal-cli](https://github.com/lucaperret/tidal-cli) by [Luca Perret](https://github.com/lucaperret).

![Now playing: Lateralus by TOOL](docs/now-playing.png)

## Getting started

You need Windows, [Rust](https://rustup.rs), and the TIDAL desktop app, installed and signed in.

```
cargo build --release
target\release\tidal-tui.exe
```

The first start opens TIDAL's login page in your browser. Use Windows Terminal for sharp covers.

| Option | |
|---|---|
| `--calm` | no animations |
| `--blocks` | draw covers with coloured blocks, if images look wrong |
| `--previews` | play 30-second previews instead of using the TIDAL app |
| `show` | bring back the TIDAL app's window |
| `logout` | forget the login and everything saved |

## A tour

### Search

Press `/` and type. `pgdn` jumps to the next section: tracks, artists, albums, playlists. In a wide window, the side panel previews what's selected.

![Searching for Close to the Edge by Yes](docs/search.png)

### Artists and albums

`A` opens the artist of a song and `L` its album. Artist pages list the most played songs and all releases. `f` adds the selected song or artist to your collection or removes it, and `F` does so for the artist of a song.

![Opeth's albums, with Watershed selected](docs/artist.png)

![Blue Valentine by Tom Waits, playing Kentucky Avenue](docs/album.png)

### Now playing

`v` opens the player, `l` the lyrics and `i` the credits and release details. Colours follow the cover. The best format TIDAL has of a song is shown too, such as FLAC 24-bit / 96 kHz with its approximate bitrate.

![Details of Kentucky Avenue by Tom Waits](docs/credits.png)

### Visuals

`z` fills the window with visuals that move to the music, with synced lyrics when there are any. `c` switches between Turntable, Nebula, Warp and Mountains. The turntable swaps records when the album changes, and each mountain is as high as its part of the sound is loud.

![Turntable, with Close to the Edge by Yes](docs/turntable.png)

![Mountains, with Heir Apparent by Opeth](docs/mountains.png)

### Command menu

`ctrl+k` or `:` finds any action, song or artist. `:s 2:34` jumps to that time; `:s 90`, `:s +15`, `:s -10` and `:s 50%` work too.

![Jumping to 2:34](docs/seek.png)

## Keys

| Key | | Key | |
|---|---|---|---|
| `/` | search | `space` | play or pause |
| `ctrl+k` `:` | command menu | `n` `b` | next, previous |
| `1`-`7` | switch screen | `,` `.` | skip 10 seconds |
| `enter` `esc` | open or play, go back | `-` `+` | volume |
| `pgup` `pgdn` | previous, next section | `s` `r` | shuffle, repeat |
| `v` | now playing | `a` `e` | add to queue, play next |
| `l` `i` | lyrics, credits | `f` `p` | add to your tracks, to a playlist |
| `z` `c` | visuals, change style | `R` | radio of similar songs |
| `A` `L` | go to artist, album | `?` `q` | all keys, quit |

## How it works

- Search, library, playlists and covers come from TIDAL's developer API, with the normal login in your browser.
- Full songs are played by the official TIDAL desktop app. The player keeps its window hidden and controls it through links and Windows' media controls.
- Without the desktop app, it plays 30-second previews.
- Lyrics come from [LRCLIB](https://lrclib.net) and credits from [MusicBrainz](https://musicbrainz.org), looked up when you open them.

Your login, queue and settings are kept in `.tidal-cli` in your user folder. Covers and library pages are cached in `%LOCALAPPDATA%\tidal-tui`.

## Credits

This project grew out of [tidal-cli](https://github.com/lucaperret/tidal-cli) by [Luca Perret](https://github.com/lucaperret), released under the MIT licence. Its approach to TIDAL's API and login comes from there. Thank you, Luca!

Album covers and artist pictures in the screenshots belong to their owners.

## Licence

MIT, see [LICENSE](LICENSE).
