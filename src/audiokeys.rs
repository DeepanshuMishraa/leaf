//! What the audio player (`audioview`) does from a key, and the keys it does
//! it from until `[keys.audio]` in `config.toml` says otherwise.

use crate::keymap::actions;

actions! {
    pub enum AudioAction in "audio", "An audio file playing (leaf open song.mp3)" {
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
        Help = "help" ["?"] "show these keys",
    }
}
