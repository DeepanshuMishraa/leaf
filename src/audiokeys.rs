//! What the audio player (`audioview`) and its library of saved tracks
//! (`audiolibrary`) do from a key, and the keys they do it from until
//! `[keys.audio]` and `[keys.audio_library]` in `config.toml` say otherwise.

use crate::keymap::actions;

actions! {
    pub enum AudioAction in "audio", "A track playing (leaf play song.mp3)" {
        Quit = "quit" ["q", "esc", "ctrl+c"] "stop and quit",
        PlayPause = "play_pause" ["space", "p", "k"] "play or pause",
        Back = "back" ["left", "h"] "back 5 seconds",
        Forward = "forward" ["right", "l"] "forward 5 seconds",
        BackFar = "back_far" ["shift+left", "H"] "back 30 seconds",
        ForwardFar = "forward_far" ["shift+right", "L"] "forward 30 seconds",
        Start = "start" ["g", "home"] "back to the start",
        Speed = "speed" ["]"] "go round the speeds: 1×, 1.5×, 2×, then 1× again",
        Slower = "slower" ["[", "<"] "play a step slower (down to 0.5×)",
        Faster = "faster" [">"] "play a step faster (up to 4×)",
        NormalSpeed = "normal_speed" ["="] "play at normal speed",
        Louder = "louder" ["up", "+"] "louder",
        Quieter = "quieter" ["down", "-"] "quieter",
        Captions = "captions" ["c"] "show or hide captions (macOS)",
        Library = "library" ["t"] "show or hide the library of saved tracks",
        Keep = "keep" ["s"] "keep a track from the web in the library, or delete it when the player closes",
        Help = "help" ["?"] "show these keys",
    }
}

actions! {
    /// Keys not listed here still reach the player, so `space` pauses
    /// while the library is open.
    pub enum AudioLibraryAction in "audio_library", "The player's library of saved tracks (t)" {
        Close = "close" ["esc", "t"] "close the library",
        Down = "down" ["j", "down"] "next track",
        Up = "up" ["k", "up"] "previous track",
        First = "first" ["g", "home"] "first track",
        Last = "last" ["G", "end"] "last track",
        Play = "play" ["enter"] "play the track",
    }
}
