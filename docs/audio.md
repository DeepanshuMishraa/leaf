# Audio

```sh
leaf play song.mp3
leaf play interview.m4a
leaf play daft punk one more time                   # the best match on YouTube Music
leaf play https://youtu.be/dQw4w9WgXcQ
leaf play https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT
```

Audio files play in the terminal: MP3, AAC and ALAC (`.m4a`, `.m4b`), FLAC, WAV, AIFF, CAF, Ogg Vorbis and Matroska audio (`.mka`). A live spectrum moves with the sound, and the whole track's waveform is the seek bar: click or drag it to jump. The title, artist and album come from the file's tags.

`leaf play` plays from the web: a YouTube, YouTube Music, SoundCloud or Bandcamp link, or words to search YouTube Music for. It needs [yt-dlp](https://github.com/yt-dlp/yt-dlp) and ffmpeg (`brew install yt-dlp ffmpeg`). Sound starts as soon as yt-dlp finds the track, while the track downloads to a temporary folder. Once it's downloaded, the waveform and captions show and seeking is instant. A kept track is copied into leaf's cache, and playing the same link or search again opens it without going online. `s` keeps the track or not, and the footer shows `kept` or `not kept`. Tracks start kept. A track that isn't kept is deleted when the player closes or switches tracks. Tracks are saved in `~/Library/Caches/leaf/audio` on macOS, or `~/.cache/leaf/audio` (`$XDG_CACHE_HOME`) on Linux, and the 60 most recent are kept. Spotify's audio only plays in Spotify's apps, so a Spotify song link plays the same song from YouTube Music, found by its title and artist.

On macOS 26 and later, captions show the phrase being spoken, with the word being said marked. They come from macOS's own speech recognition, on the device, read from the file a little ahead of playback. The first time, macOS may download the speech model for your language.

- `space` plays or pauses, `←/→` seek 5 seconds, `H`/`L` seek 30, `g` goes back to the start
- `]` goes round the speeds 1×, 1.5× and 2×; `[` and `>` step slower or faster, from 0.5× to 4×; `=` goes back to 1×. The pitch stays the same.
- `↑/↓` or the scroll wheel change the volume, `c` shows or hides captions, `?` all keys, `q` quits
- `t` opens the library beside the player: every saved track, newest first. `j/k` or `↑/↓` move, `enter` or a click plays the track, and `t` or `esc` closes it. Other keys still reach the player.

Every key can be rebound under `[keys.audio]` and `[keys.audio_library]` in `config.toml`; `leaf config keys` lists them.
