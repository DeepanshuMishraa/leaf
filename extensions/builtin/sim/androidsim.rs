//! Android Emulator discovery, boot ownership and ADB input for `leaf sim`.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::filelock::{FileLock, SharedLock};

pub const PREFIX: &str = "android-";
pub const ADB_PREFIX: &str = "adb-";
pub const SETUP: &str = "Install Android Emulator and SDK Platform-Tools in Android Studio, then create a phone in Device Manager (or connect a device over ADB). If your SDK is outside ~/Library/Android/sdk, set ANDROID_HOME.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceId<'a> {
    Emulator(&'a str),
    Adb(&'a str),
}

pub struct AndroidDevice {
    pub udid: String,
    pub name: String,
    pub booted: bool,
    pub runtime: String,
}

pub fn parse_id(id: &str) -> Option<DeviceId<'_>> {
    if let Some(avd) = id.strip_prefix(PREFIX) {
        valid_name(avd).then_some(DeviceId::Emulator(avd))
    } else if let Some(serial) = id.strip_prefix(ADB_PREFIX) {
        valid_adb_serial(serial).then_some(DeviceId::Adb(serial))
    } else {
        None
    }
}

pub fn is_android_prefix(id: &str) -> bool {
    id.starts_with(PREFIX) || id.starts_with(ADB_PREFIX)
}

pub fn name(id: &str) -> Option<&str> {
    id.strip_prefix(PREFIX).filter(|name| valid_name(name))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn valid_adb_serial(serial: &str) -> bool {
    if let Some((address, port)) = serial
        .strip_prefix('[')
        .and_then(|serial| serial.split_once("]:"))
    {
        return address.parse::<Ipv6Addr>().is_ok()
            && port.bytes().all(|byte| byte.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|port| port != 0);
    }
    !serial.is_empty()
        && serial.len() <= 200
        && !serial.starts_with('-')
        && !serial.contains("..")
        && serial
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

fn tool(relative: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Android/sdk"));
    for root in [
        std::env::var_os("ANDROID_HOME").map(PathBuf::from),
        std::env::var_os("ANDROID_SDK_ROOT").map(PathBuf::from),
        home,
        Some(PathBuf::from(
            "/opt/homebrew/share/android-commandlinetools",
        )),
        Some(PathBuf::from("/usr/local/share/android-commandlinetools")),
    ]
    .into_iter()
    .flatten()
    {
        let path = root.join(relative);
        if path.is_file() {
            return Some(path);
        }
    }
    let binary = relative.rsplit('/').next()?;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(binary))
        .find(|path| path.is_file())
}

pub fn sdk_installed() -> bool {
    tool("platform-tools/adb").is_some()
}

fn property<'a>(config: &'a str, key: &str) -> Option<&'a str> {
    config
        .lines()
        .filter_map(|line| line.split_once('='))
        .find_map(|(name, value)| (name.trim() == key).then(|| value.trim()))
}

fn avd_config(name: &str) -> Option<String> {
    let home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".android"));
    let user = std::env::var_os("ANDROID_USER_HOME").map(PathBuf::from);
    let emulator = std::env::var_os("ANDROID_EMULATOR_HOME").map(PathBuf::from);
    let roots = [
        std::env::var_os("ANDROID_AVD_HOME").map(PathBuf::from),
        emulator.as_ref().map(|root| root.join("avd")),
        user.as_ref().map(|root| root.join("avd")),
        home.as_ref().map(|root| root.join("avd")),
    ];
    roots.into_iter().flatten().find_map(|root| {
        let pointer = std::fs::read_to_string(root.join(format!("{name}.ini"))).unwrap_or_default();
        let path = property(&pointer, "path")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| root.join(format!("{name}.avd")));
        std::fs::read_to_string(path.join("config.ini")).ok()
    })
}

fn phone(config: &str) -> bool {
    let device = property(config, "hw.device.name")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let tag = property(config, "tag.id").unwrap_or_default();
    if [
        "tablet",
        "fold",
        "desktop",
        "automotive",
        "wear",
        "_tv",
        "-tv",
    ]
    .iter()
    .any(|kind| device.contains(kind) || tag.contains(kind))
    {
        return false;
    }
    let number = |key| {
        property(config, key)?
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
    };
    if let (Some(width), Some(height)) = (number("hw.lcd.width"), number("hw.lcd.height")) {
        let short = width.min(height) as f64;
        let long = width.max(height) as f64;
        if long / short < 1.5
            || number("hw.lcd.density").is_some_and(|dpi| short * 160.0 / dpi as f64 >= 600.0)
        {
            return false;
        }
    }
    true
}

fn runtime(config: &str) -> String {
    let api = property(config, "image.sysdir.1").and_then(|path| {
        path.split('/')
            .find_map(|part| part.strip_prefix("android-"))
    });
    match api {
        Some("29") => "Android 10".into(),
        Some("30") => "Android 11".into(),
        Some("31" | "32") => "Android 12".into(),
        Some("33") => "Android 13".into(),
        Some("34") => "Android 14".into(),
        Some("35") => "Android 15".into(),
        Some("36" | "36.1") => "Android 16".into(),
        Some("37") => "Android 17".into(),
        Some(api) => format!("Android (API {api})"),
        None => "Android".into(),
    }
}

fn output(command: &mut Command) -> Result<Vec<u8>, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let out = command
        .output()
        .map_err(|e| format!("couldn't run {program} ({e})"))?;
    finish(&program, out)
}

/// Like `output`, but stops and reaps the command if it is still running at
/// `deadline`, so a hung ADB can't hold up a caller with its own timeout.
fn output_by(command: &mut Command, deadline: Instant) -> Result<Vec<u8>, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't run {program} ({e})"))?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let stdout = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let stderr = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            let out = Output {
                status,
                stdout: stdout.join().unwrap_or_default(),
                stderr: stderr.join().unwrap_or_default(),
            };
            return finish(&program, out);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "{program} didn't answer in time, so leaf stopped it. If ADB is stuck, run `adb kill-server` and try again."
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn finish(program: &str, out: Output) -> Result<Vec<u8>, String> {
    if out.status.success() {
        return Ok(out.stdout);
    }
    let message = if out.stderr.is_empty() {
        &out.stdout
    } else {
        &out.stderr
    };
    Err(format!(
        "{program} failed ({}): {}",
        out.status,
        String::from_utf8_lossy(message).trim()
    ))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

/// How long device discovery waits for ADB or the emulator to answer. A hung
/// ADB then can't block `leaf sim list` or the iOS devices beside it. The
/// first call can start the ADB server, which takes a few seconds.
const DISCOVERY: Duration = Duration::from_secs(10);

fn online_serials(adb: &Path, deadline: Instant) -> Result<Vec<String>, String> {
    let devices = output_by(Command::new(adb).arg("devices"), deadline)?;
    Ok(String::from_utf8_lossy(&devices)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let serial = words.next()?;
            (words.next() == Some("device") && valid_adb_serial(serial)).then(|| serial.to_owned())
        })
        .collect())
}

fn running_emulators(adb: &Path, deadline: Instant) -> Result<BTreeMap<String, String>, String> {
    let serials = online_serials(adb, deadline)?;
    Ok(emulator_names(adb, &serials, deadline))
}

fn emulator_names(adb: &Path, serials: &[String], deadline: Instant) -> BTreeMap<String, String> {
    let mut emulators = BTreeMap::new();
    for serial in serials.iter().filter(|serial| valid_serial(serial)) {
        let Ok(response) = output_by(
            Command::new(adb).args(["-s", serial, "emu", "avd", "name"]),
            deadline,
        ) else {
            continue;
        };
        if let Some(name) = String::from_utf8_lossy(&response)
            .lines()
            .next()
            .map(str::trim)
            .filter(|name| valid_name(name))
        {
            emulators
                .entry(name.to_owned())
                .or_insert_with(|| serial.clone());
        }
    }
    emulators
}

fn adb_device(adb: &Path, serial: &str, deadline: Instant) -> AndroidDevice {
    let property = |key| {
        (Instant::now() < deadline)
            .then(|| {
                output_by(
                    Command::new(adb).args(["-s", serial, "shell", "getprop", key]),
                    deadline,
                )
            })
            .and_then(Result::ok)
            .map(|bytes| text(&bytes))
            .filter(|value| !value.is_empty())
    };
    AndroidDevice {
        udid: format!("{ADB_PREFIX}{serial}"),
        name: property("ro.product.model").unwrap_or_else(|| serial.to_owned()),
        booted: true,
        runtime: property("ro.build.version.release")
            .map_or_else(|| "Android".into(), |version| format!("Android {version}")),
    }
}

fn adb_online(adb: &Path, serial: &str, deadline: Instant) -> bool {
    output_by(
        Command::new(adb).args(["-s", serial, "get-state"]),
        deadline,
    )
    .is_ok_and(|bytes| text(&bytes) == "device")
}

fn valid_serial(serial: &str) -> bool {
    serial
        .strip_prefix("emulator-")
        .is_some_and(|port| port.parse::<u16>().is_ok())
}

/// Include AVDs (booted or powered off) and any connected non-emulator ADB
/// devices (USB or TCP/IP).
pub fn devices() -> Result<Vec<AndroidDevice>, String> {
    let live = tool("platform-tools/adb")
        .map(|adb| {
            let deadline = Instant::now() + DISCOVERY;
            let serials = online_serials(&adb, deadline)?;
            let emulators = emulator_names(&adb, &serials, deadline);
            let devices = serials
                .iter()
                .filter(|serial| !valid_serial(serial))
                .map(|serial| adb_device(&adb, serial, deadline))
                .collect::<Vec<_>>();
            Ok::<_, String>((emulators, devices))
        })
        .transpose();
    let installed = tool("emulator/emulator")
        .map(|emulator| {
            output_by(
                Command::new(emulator).arg("-list-avds"),
                Instant::now() + DISCOVERY,
            )
        })
        .transpose();
    let (emulators, mut list) = match (&live, &installed) {
        (Err(error), Ok(None)) | (Ok(None), Err(error)) | (Err(error), Err(_)) => {
            return Err(error.clone());
        }
        _ => live.ok().flatten().unwrap_or_default(),
    };
    let mut avds: BTreeMap<_, _> = emulators.into_keys().map(|name| (name, true)).collect();
    if let Ok(Some(installed)) = installed {
        for name in String::from_utf8_lossy(&installed)
            .lines()
            .map(str::trim)
            .filter(|n| valid_name(n))
        {
            avds.entry(name.to_owned()).or_insert(false);
        }
    }
    list.extend(avds.into_iter().filter_map(|(name, booted)| {
        let config = avd_config(&name).unwrap_or_default();
        phone(&config).then(|| AndroidDevice {
            udid: format!("{PREFIX}{name}"),
            name,
            booted,
            runtime: runtime(&config),
        })
    }));
    Ok(list)
}

pub struct Target {
    pub adb: PathBuf,
    pub serial: String,
}

impl Target {
    pub fn resolve(id: &str) -> Result<Self, String> {
        let adb = tool("platform-tools/adb").ok_or(SETUP)?;
        match parse_id(id) {
            Some(DeviceId::Emulator(avd)) => {
                let serial = running_emulators(&adb, Instant::now() + DISCOVERY)?.remove(avd).ok_or_else(|| {
                    format!("{avd} hasn't connected to ADB. Wait for Android to boot, or open it with `leaf sim open {PREFIX}{avd}`.")
                })?;
                Ok(Self { adb, serial })
            }
            Some(DeviceId::Adb(serial)) => {
                if !adb_online(&adb, serial, Instant::now() + DISCOVERY) {
                    return Err(format!(
                        "{serial} isn't connected to ADB. Connect it and run `adb devices` to verify."
                    ));
                }
                Ok(Self {
                    adb,
                    serial: serial.to_owned(),
                })
            }
            None => Err("Invalid Android device id.".into()),
        }
    }

    pub fn from_pane() -> Result<Self, String> {
        let adb = std::env::var_os("LEAF_SIM_ADB")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or(SETUP)?;
        let serial = std::env::var("LEAF_SIM_ANDROID_SERIAL")
            .ok()
            .filter(|s| valid_adb_serial(s))
            .ok_or(SETUP)?;
        Ok(Self { adb, serial })
    }

    fn adb(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        output(
            Command::new(&self.adb)
                .args(["-s", &self.serial])
                .args(args),
        )
    }

    // adb shell concatenates arguments into one command line. Quote every
    // argument for the device's shell before sending it across.
    fn shell(&self, args: &[&str]) -> Result<String, String> {
        let command = args
            .iter()
            .map(|arg| format!("'{}'", arg.replace('\'', "'\\''")))
            .collect::<Vec<_>>()
            .join(" ");
        self.adb(&["shell", &command]).map(|bytes| text(&bytes))
    }

    pub fn screenshot(&self) -> Result<Vec<u8>, String> {
        let bytes = self.adb(&["exec-out", "screencap", "-p"])?;
        dimensions(&bytes)?;
        Ok(bytes)
    }

    fn size(&self) -> Result<[i64; 2], String> {
        dimensions(&self.screenshot()?)
    }

    fn snapshot(&self) -> Result<Value, String> {
        // UI Automator waits for accessibility events to go idle before
        // dumping. Capture a fresh hierarchy each time, including after input.
        // Use a unique file so concurrent commands can't read each other's XML.
        let file = format!("/data/local/tmp/leaf-window-{}.xml", std::process::id());
        let read = || {
            let reply = self.shell(&["uiautomator", "dump", &file])?;
            let xml = if reply.starts_with("ERROR") {
                Err(reply)
            } else {
                self.shell(&["cat", &file])
            };
            let _ = self.shell(&["rm", "-f", &file]);
            xml
        };
        let mut result = read();
        for _ in 0..2 {
            if result.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            result = read();
        }
        let xml = result.map_err(|error| {
            format!("Couldn't read Android accessibility ({error}). Wait for the screen to settle, then run `leaf sim snapshot` again.")
        })?;
        let [width, height] = self.size()?;
        hierarchy(&xml, width, height)
    }

    pub fn drive(&self, id: &str, request: &Value) -> Result<Value, String> {
        if request.get("info").is_some() {
            let [width, height] = self.size()?;
            let version = self.shell(&["getprop", "ro.build.version.release"])?;
            let display_name = match parse_id(id) {
                Some(DeviceId::Emulator(avd)) => avd.to_owned(),
                Some(DeviceId::Adb(serial)) => self
                    .shell(&["getprop", "ro.product.model"])
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| serial.to_owned()),
                None => id.to_owned(),
            };
            let runtime = if version.is_empty() {
                "Android".into()
            } else {
                format!("Android {version}")
            };
            return Ok(
                json!({ "udid": id, "name": display_name, "runtime": runtime, "width": width, "height": height }),
            );
        }
        if request.get("snapshot").is_some() {
            return self.snapshot();
        }
        if let Some(action) = request.get("tap").or_else(|| request.get("swipe")) {
            let size = self.size()?;
            if let Some(expected) = action.get("size")
                && *expected != json!(size)
            {
                return Err("The screen changed size since leaf read the element. Run `leaf sim snapshot` and try again.".into());
            }
            let point = |key: &str| -> Result<[String; 2], String> {
                let xy = &action[key];
                let coordinate = |i: usize| {
                    xy[i]
                        .as_f64()
                        .filter(|v| *v >= 0.0 && *v < size[i] as f64)
                        .map(|v| (v as i64).to_string())
                };
                match (coordinate(0), coordinate(1)) {
                    (Some(x), Some(y)) => Ok([x, y]),
                    _ => Err(format!(
                        "The touch is outside the {}×{} Android screen.",
                        size[0], size[1]
                    )),
                }
            };
            if request.get("tap").is_some() {
                let [x, y] = point("at")?;
                self.shell(&["input", "tap", &x, &y])?;
            } else {
                let [x1, y1] = point("from")?;
                let [x2, y2] = point("to")?;
                let duration =
                    (action["duration"].as_f64().unwrap_or(0.3).clamp(0.05, 5.0) * 1000.0) as u32;
                self.shell(&["input", "swipe", &x1, &y1, &x2, &y2, &duration.to_string()])?;
            }
        } else if let Some(value) = request["type"]["text"].as_str() {
            for args in text_commands(value)? {
                self.send_input(&args)?;
            }
        } else if let Some(key) = request["key"]["name"].as_str() {
            self.key(key)?;
        } else if let Some(button) = request["button"]["name"].as_str() {
            let key = match button.to_ascii_lowercase().as_str() {
                "home" => "HOME",
                "lock" | "side" | "power" => "POWER",
                "back" => "BACK",
                "recents" => "APP_SWITCH",
                "assistant" | "siri" => "ASSIST",
                _ => {
                    return Err(
                        "Android buttons: home, lock, power, back, recents, assistant.".into(),
                    );
                }
            };
            self.shell(&["input", "keyevent", key])?;
        } else {
            return Err("Unknown Android simulator request.".into());
        }
        Ok(json!({}))
    }

    fn key(&self, name: &str) -> Result<(), String> {
        self.send_input(&key_command(name)?)
    }

    fn send_input(&self, args: &[String]) -> Result<(), String> {
        let args: Vec<_> = std::iter::once("input")
            .chain(args.iter().map(String::as_str))
            .collect();
        self.shell(&args).map(|_| ())
    }

    pub fn apps(&self) -> Result<Vec<(String, String, bool)>, String> {
        let list = |flags: &[&str]| -> Result<Vec<String>, String> {
            let args: Vec<_> = ["pm", "list", "packages"]
                .into_iter()
                .chain(flags.iter().copied())
                .collect();
            Ok(self
                .shell(&args)?
                .lines()
                .filter_map(|line| line.strip_prefix("package:"))
                .map(str::to_owned)
                .collect())
        };
        let launchers = self.shell(&[
            "cmd",
            "package",
            "query-activities",
            "--brief",
            "--components",
            "-a",
            "android.intent.action.MAIN",
            "-c",
            "android.intent.category.LAUNCHER",
        ])?;
        let all: std::collections::BTreeSet<_> = launchers
            .lines()
            .filter_map(|component| component.split_once('/').map(|(package, _)| package))
            .filter(|package| valid_name(package))
            .collect();
        let user = list(&["-3"])?;
        let mut apps: Vec<_> = all
            .into_iter()
            .map(str::to_owned)
            .map(|package| {
                let name = app_name(&package).to_owned();
                let user = user.contains(&package);
                (name, package, user)
            })
            .collect();
        apps.sort_by_key(|(name, package, user)| {
            (!*user, name.to_ascii_lowercase(), package.clone())
        });
        Ok(apps)
    }

    pub fn launch(&self, package: &str) -> Result<(), String> {
        self.start_activity(&[
            "-a",
            "android.intent.action.MAIN",
            "-c",
            "android.intent.category.LAUNCHER",
            "-p",
            package,
        ])
    }

    pub fn open_url(&self, url: &str) -> Result<(), String> {
        self.start_activity(&["-a", "android.intent.action.VIEW", "-d", url])
    }

    fn start_activity(&self, intent: &[&str]) -> Result<(), String> {
        let args: Vec<_> = ["am", "start", "-W"]
            .into_iter()
            .chain(intent.iter().copied())
            .collect();
        let reply = self.shell(&args)?;
        if reply
            .lines()
            .any(|line| line.starts_with("Error") || line.starts_with("Exception"))
        {
            return Err(reply);
        }
        Ok(())
    }
}

fn key_command(name: &str) -> Result<Vec<String>, String> {
    let mut keys: Vec<_> = name.split('+').collect();
    if name.ends_with("++") {
        keys.truncate(keys.len() - 2);
        keys.push("+");
    } else if name == "+" {
        keys = vec!["+"];
    }
    let last = keys.pop().unwrap_or_default();
    let mut codes = Vec::new();
    for modifier in keys {
        codes.push(match modifier.to_ascii_lowercase().as_str() {
            "cmd" | "command" | "ctrl" | "control" => "CTRL_LEFT",
            "shift" => "SHIFT_LEFT",
            "alt" | "option" | "opt" => "ALT_LEFT",
            "meta" => "META_LEFT",
            _ => return Err(format!("Unknown Android key modifier {modifier}.")),
        });
    }
    if last.len() == 1 && codes.is_empty() && last.as_bytes()[0].is_ascii_punctuation() {
        validate_text(last)?;
        return Ok(vec!["text".into(), last.into()]);
    }
    if last.len() == 1 && last.as_bytes()[0].is_ascii_uppercase() && !codes.contains(&"SHIFT_LEFT")
    {
        codes.push("SHIFT_LEFT");
    }
    let uppercase = last.to_ascii_uppercase();
    let key = match uppercase.as_str() {
        "ESC" | "ESCAPE" => "ESCAPE",
        "BACKSPACE" | "DELETE" => "DEL",
        "FORWARDDELETE" => "FORWARD_DEL",
        "UP" => "DPAD_UP",
        "DOWN" => "DPAD_DOWN",
        "LEFT" => "DPAD_LEFT",
        "RIGHT" => "DPAD_RIGHT",
        "HOME" => "MOVE_HOME",
        "END" => "MOVE_END",
        "PAGEUP" => "PAGE_UP",
        "PAGEDOWN" => "PAGE_DOWN",
        "RETURN" | "ENTER" => "ENTER",
        "+" => "PLUS",
        "-" => "MINUS",
        "=" => "EQUALS",
        "." => "PERIOD",
        "," => "COMMA",
        " " => "SPACE",
        "SPACE" | "TAB" | "DEL" => &uppercase,
        _ if uppercase.len() == 1 && uppercase.as_bytes()[0].is_ascii_alphanumeric() => &uppercase,
        _ => return Err(format!("Unknown Android key {name}.")),
    };
    codes.push(key);
    let mode = if codes.len() > 1 {
        "keycombination"
    } else {
        "keyevent"
    };
    Ok(std::iter::once(mode.to_owned())
        .chain(codes.iter().map(|key| format!("KEYCODE_{key}")))
        .collect())
}

fn text_commands(value: &str) -> Result<Vec<Vec<String>>, String> {
    validate_text(value)?;
    let mut commands = Vec::new();
    let mut chars = value.chars().peekable();
    let mut chunk = String::new();
    let flush = |commands: &mut Vec<Vec<String>>, chunk: &mut String| {
        if !chunk.is_empty() {
            commands.push(vec!["text".into(), std::mem::take(chunk)]);
        }
    };
    while let Some(ch) = chars.next() {
        match ch {
            '\n' | '\r' | '\t' => {
                flush(&mut commands, &mut chunk);
                commands.push(key_command(if ch == '\t' { "tab" } else { "enter" })?);
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            ' ' => chunk.push_str("%s"),
            // Android interprets %s as a space. Split a literal %s across calls.
            '%' if chars.peek() == Some(&'s') => {
                chunk.push(ch);
                flush(&mut commands, &mut chunk);
            }
            _ => chunk.push(ch),
        }
    }
    flush(&mut commands, &mut chunk);
    Ok(commands)
}

pub fn validate_text(value: &str) -> Result<(), String> {
    if value
        .chars()
        .any(|ch| !matches!(ch, ' '..='~' | '\r' | '\n' | '\t'))
    {
        return Err("Android keyboard input supports printable ASCII, Tab and Enter. Use the emulator's clipboard to paste other characters.".into());
    }
    Ok(())
}

fn app_name(package: &str) -> &str {
    match package {
        "com.android.settings" => "Settings",
        "com.android.chrome" => "Chrome",
        "com.android.vending" => "Play Store",
        _ => package.rsplit('.').next().unwrap_or(package),
    }
}

fn dimensions(bytes: &[u8]) -> Result<[i64; 2], String> {
    if bytes.len() < 24
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")
        || bytes[16..20] == [0; 4]
        || bytes[20..24] == [0; 4]
    {
        return Err(
            "ADB didn't return a screen image. Wait for Android to boot and try again.".into(),
        );
    }
    let read = |i| i64::from(u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()));
    Ok([read(16), read(20)])
}

fn hierarchy(xml: &str, width: i64, height: i64) -> Result<Value, String> {
    let document = roxmltree::Document::parse(xml)
        .map_err(|e| format!("couldn't read Android accessibility XML ({e})"))?;
    let root = document.root_element();
    if root.tag_name().name() != "hierarchy" {
        return Err("Android didn't return an accessibility hierarchy.".into());
    }
    let package = root
        .first_element_child()
        .and_then(|node| node.attribute("package"))
        .unwrap_or_default();
    let mut elements = vec![json!({
        "role": "Application", "depth": 0, "id": package,
        "label": app_name(package), "frame": [0, 0, width, height],
    })];
    let clickable = |node: roxmltree::Node<'_, '_>| {
        node.attribute("clickable") == Some("true")
            || node.attribute("long-clickable") == Some("true")
    };
    for node in root.descendants().filter(|node| node.has_tag_name("node")) {
        let attr = |key: &str| node.attribute(key).unwrap_or_default();
        let bounds: Vec<i64> = attr("bounds")
            .split(['[', ']', ','])
            .filter_map(|n| n.parse().ok())
            .collect();
        let [left, top, right, bottom] = bounds.as_slice() else {
            continue;
        };
        // A password node's text is the secret itself, whatever its class.
        let password = attr("password") == "true";
        let text = if password { "" } else { attr("text") };
        let description = attr("content-desc");
        let role = match attr("class").rsplit('.').next().unwrap_or_default() {
            "EditText" => "TextField",
            "CheckBox" | "Switch" | "ToggleButton" => "CheckBox",
            "RadioButton" => "RadioButton",
            "SeekBar" => "Slider",
            _ if attr("checkable") == "true" => "CheckBox",
            _ if clickable(node) => "Button",
            _ if attr("scrollable") == "true" => "ScrollArea",
            "ImageView" => "Image",
            _ if !text.is_empty() || !description.is_empty() => "StaticText",
            _ => "Group",
        };
        let label = match role {
            "TextField" => description,
            _ if !description.is_empty() => description,
            "Button" | "RadioButton" | "CheckBox" if text.is_empty() => {
                // Android often makes the row clickable and puts its title
                // on a separate TextView. Keep the title in snapshot -i.
                node.descendants()
                    .skip(1)
                    .filter(|child| child.has_tag_name("node"))
                    .find_map(|child| {
                        let nested_action = child
                            .ancestors()
                            .take_while(|ancestor| *ancestor != node)
                            .any(clickable);
                        if nested_action || child.attribute("password") == Some("true") {
                            return None;
                        }
                        child.attribute("text").filter(|label| !label.is_empty())
                    })
                    .unwrap_or_default()
            }
            _ => text,
        };
        let value = match role {
            "TextField" => text,
            "CheckBox" | "RadioButton" if attr("checked") == "true" => "1",
            "CheckBox" | "RadioButton" => "0",
            _ => "",
        };
        elements.push(json!({
            "role": role, "label": label, "value": value, "id": attr("resource-id"),
            "depth": node.ancestors().filter(|parent| parent.has_tag_name("node")).count(),
            "disabled": attr("enabled") == "false",
            "frame": [left, top, right - left, bottom - top],
        }));
    }
    Ok(json!({ "width": width, "height": height, "elements": elements }))
}

/// The gRPC port sits this far above the console port: 5554 gets 8554, the
/// emulator's own default.
const GRPC_OFFSET: u16 = 3000;

/// The emulator's log also contains boot properties and connection details.
fn boot_error(log_path: &Path) -> Option<String> {
    const TAIL: u64 = 8 * 1024;
    let mut log = std::fs::File::open(log_path).ok()?;
    log.seek(SeekFrom::Start(
        log.metadata().ok()?.len().saturating_sub(TAIL),
    ))
    .ok()?;
    let mut bytes = Vec::new();
    log.take(TAIL).read_to_end(&mut bytes).ok()?;
    let tail = String::from_utf8_lossy(&bytes);
    ["FATAL", "ERROR"].into_iter().find_map(|level| {
        tail.lines().rev().find_map(|line| {
            let (prefix, message) = line.split_once('|')?;
            let message = message.trim();
            (prefix.trim() == level && !message.is_empty()).then(|| message.to_owned())
        })
    })
}

/// Tracks an Android device open in a Leaf pane. Only an emulator started by
/// this invocation is stopped when the last viewer pane for it closes.
pub struct Boot {
    pub target: Target,
    emulator_name: Option<String>,
    child: Option<Child>,
    lock_dir: Option<PathBuf>,
    viewer_lock: Option<SharedLock>,
}

impl Boot {
    pub fn open(id: &str, lock_dir: &Path) -> Result<Self, String> {
        let adb = tool("platform-tools/adb").ok_or(SETUP)?;
        std::fs::create_dir_all(lock_dir).map_err(|e| e.to_string())?;
        match parse_id(id) {
            Some(DeviceId::Adb(serial)) => Self::open_adb(adb, serial),
            Some(DeviceId::Emulator(name)) => Self::open_emulator(adb, name, lock_dir),
            None => Err("Invalid Android device id.".into()),
        }
    }

    fn open_adb(adb: PathBuf, serial: &str) -> Result<Self, String> {
        if !adb_online(&adb, serial, Instant::now() + DISCOVERY) {
            return Err(format!(
                "{serial} isn't connected to ADB. Connect it and run `adb devices` to verify."
            ));
        }
        Ok(Self {
            target: Target {
                adb,
                serial: serial.to_owned(),
            },
            emulator_name: None,
            child: None,
            lock_dir: None,
            viewer_lock: None,
        })
    }

    fn open_emulator(adb: PathBuf, name: &str, lock_dir: &Path) -> Result<Self, String> {
        // Hold the exclusive startup lock only while checking whether the AVD
        // is running or booting it, so concurrent opens don't spawn duplicate
        // emulators and multiple panes can view the same running AVD at once.
        let startup_lock = wait_boot_lock(lock_dir, name, Duration::from_secs(65))?;
        if let Some(serial) = running_emulators(&adb, Instant::now() + DISCOVERY)?.remove(name) {
            // An emulator that was already running belongs to whoever started it,
            // so closing this pane leaves it running (matching iOS). Take the
            // shared viewer lock before releasing startup_lock so a closing
            // owner pane sees this viewer.
            let viewer = viewer_lock(lock_dir, name)?;
            drop(startup_lock);
            return Ok(Self {
                target: Target { adb, serial },
                emulator_name: None,
                child: None,
                lock_dir: Some(lock_dir.to_path_buf()),
                viewer_lock: Some(viewer),
            });
        }
        let emulator = tool("emulator/emulator").ok_or(SETUP)?;
        // Reserve distinct ports for concurrent Leaf boots until the child
        // exits. Android Emulator also checks the OS ports at startup.
        let (port, port_lock) = (5554..=5584)
            .step_by(2)
            .find_map(|port| {
                let path = lock_dir.join(format!("android-port-{port}.lock"));
                let file = std::fs::File::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(path)
                    .ok()?;
                let lock = FileLock::try_new(file).ok()?;
                let _console = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok()?;
                let _adb = TcpListener::bind((Ipv4Addr::LOCALHOST, port + 1)).ok()?;
                let _grpc = TcpListener::bind((Ipv4Addr::LOCALHOST, port + GRPC_OFFSET)).ok()?;
                Some((port, lock))
            })
            .ok_or("No Android Emulator ports are free.")?;
        let log_path = lock_dir.join(format!("{PREFIX}{name}.log"));
        let log = std::fs::File::create(&log_path).map_err(|e| e.to_string())?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let child = Command::new(emulator)
            // `-grpc` turns on the local service the pane streams frames
            // from (androidgrpc.rs). Without a port, an emulator that loads a
            // snapshot doesn't start it. The token keeps other users out.
            .args(["-avd", name, "-port", &port.to_string(), "-no-window"])
            .args([
                "-grpc",
                &(port + GRPC_OFFSET).to_string(),
                "-grpc-use-token",
            ])
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(err)
            .spawn()
            .map_err(|e| format!("couldn't start Android Emulator ({e})"))?;
        let mut boot = Self {
            target: Target {
                adb,
                serial: format!("emulator-{port}"),
            },
            emulator_name: Some(name.to_owned()),
            child: Some(child),
            lock_dir: Some(lock_dir.to_path_buf()),
            viewer_lock: None,
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        let result = loop {
            if let Some(status) = boot
                .child
                .as_mut()
                .unwrap()
                .try_wait()
                .map_err(|e| e.to_string())?
            {
                let why = boot_error(&log_path)
                    .unwrap_or_else(|| format!("Android Emulator stopped ({status})."));
                break Err(format!(
                    "{name} couldn't start. {why}\nSee {}.",
                    log_path.display()
                ));
            }
            let live = running_emulators(&boot.target.adb, deadline);
            if live
                .as_ref()
                .is_ok_and(|running| running.get(name) == Some(&boot.target.serial))
            {
                break Ok(());
            }
            if Instant::now() >= deadline {
                break Err(format!(
                    "{name} didn't connect to ADB. See {}.",
                    log_path.display()
                ));
            }
            live?;
            std::thread::sleep(Duration::from_millis(250));
        };
        drop(port_lock);
        result?;
        boot.viewer_lock = Some(viewer_lock(lock_dir, name)?);
        drop(startup_lock);
        Ok(boot)
    }
}

impl Boot {
    /// Starts `leaf sim --android-guard` in its own session, out of reach of
    /// the pane's hangup, to shut an emulator leaf started down once `helper`
    /// exits. Emulators that were already running and non-emulator ADB devices
    /// are left running when the pane closes.
    pub fn guard(&self, helper: u32) -> Result<(), String> {
        let Some(name) = self.emulator_name.clone() else {
            return Ok(());
        };
        let leaf = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut command = Command::new(leaf);
        command
            .args(["sim", "--android-guard"])
            .arg(format!("{PREFIX}{name}"))
            .arg(&self.target.serial)
            .arg(helper.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: setsid is async-signal-safe and touches no Rust state.
        #[cfg(unix)]
        unsafe {
            use std::os::unix::process::CommandExt;
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        command.spawn().map(drop).map_err(|e| {
            format!("couldn't start the guardian that stops {name} when its pane closes ({e})")
        })
    }
}

/// Takes the startup lock `Boot::open_emulator` holds while checking or
/// booting `name`. `None` means another process holds it.
fn boot_lock(lock_dir: &Path, name: &str) -> Result<Option<FileLock>, String> {
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_dir.join(format!("{PREFIX}{name}.boot")))
        .map_err(|e| e.to_string())?;
    Ok(FileLock::try_new(file).ok())
}

fn wait_boot_lock(lock_dir: &Path, name: &str, timeout: Duration) -> Result<FileLock, String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(lock) = boot_lock(lock_dir, name)? {
            return Ok(lock);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{name} is still starting in another Leaf pane. Wait for it to finish, then try again."
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Shared lock held while a Leaf pane is viewing `name`.
fn viewer_lock(lock_dir: &Path, name: &str) -> Result<SharedLock, String> {
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_dir.join(format!("{PREFIX}{name}.viewers")))
        .map_err(|e| e.to_string())?;
    SharedLock::try_new(file)
        .map_err(|e| format!("couldn't record this pane as a viewer for {name} ({e})"))
}

/// Exclusive check on the viewer lock: `Some` only when zero panes view `name`.
fn exclusive_viewer_lock(lock_dir: &Path, name: &str) -> Result<Option<FileLock>, String> {
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_dir.join(format!("{PREFIX}{name}.viewers")))
        .map_err(|e| e.to_string())?;
    Ok(FileLock::try_new(file).ok())
}

/// Waits for the pane's helper to exit and for any other Leaf panes viewing
/// `name` to close, then stops the emulator, as long as `serial` still belongs
/// to `name`. A serial can be reused by another emulator after this one stops.
///
/// The check and the kill run under both the AVD's startup lock and exclusive
/// viewer lock, so a pane that opens or stays on the AVD keeps it running.
pub fn guard(name: &str, serial: &str, helper: i32, lock_dir: &Path) {
    while crate::remote::alive(helper) {
        std::thread::sleep(Duration::from_millis(250));
    }
    let Some(adb) = tool("platform-tools/adb") else {
        return;
    };
    let mut idle_deadline: Option<Instant> = None;
    let mut absent_since: Option<Instant> = None;
    let mut ticks: u32 = 0;
    loop {
        if let Ok(Some(_boot)) = boot_lock(lock_dir, name)
            && let Ok(Some(_viewers)) = exclusive_viewer_lock(lock_dir, name)
        {
            let deadline =
                *idle_deadline.get_or_insert_with(|| Instant::now() + Duration::from_secs(10));
            match running_emulators(&adb, deadline).map(|mut running| running.remove(name)) {
                Ok(Some(live)) if live == serial => {
                    let _ = output_by(
                        Command::new(&adb).args(["-s", serial, "emu", "kill"]),
                        Instant::now() + Duration::from_secs(10),
                    );
                    return;
                }
                // Another emulator now owns the name.
                Ok(Some(_)) => return,
                Ok(None) | Err(_) if Instant::now() >= deadline => return,
                Ok(None) | Err(_) => {}
            }
        } else {
            // Another Leaf pane is still viewing or attaching to this AVD.
            idle_deadline = None;
            ticks = ticks.wrapping_add(1);
            if ticks.is_multiple_of(8) {
                match running_emulators(&adb, Instant::now() + Duration::from_secs(5))
                    .map(|mut running| running.remove(name))
                {
                    Ok(Some(live)) if live == serial => absent_since = None,
                    Ok(Some(_)) => return,
                    Ok(None) => {
                        let since = *absent_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= Duration::from_secs(10) {
                            return;
                        }
                    }
                    Err(_) => {}
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

impl Drop for Boot {
    fn drop(&mut self) {
        let had_viewer = self.viewer_lock.take().is_some();
        let _stop_locks = if had_viewer
            && let (Some(name), Some(dir)) =
                (self.emulator_name.as_deref(), self.lock_dir.as_deref())
        {
            // Leave the emulator alive if another pane is still viewing or
            // attaching to it; the detached guardian stops it when the last
            // viewer closes. Hold both locks while stopping the child so no
            // new pane attaches to a shutting-down emulator.
            let Ok(Some(boot)) = boot_lock(dir, name) else {
                return;
            };
            let Ok(Some(viewers)) = exclusive_viewer_lock(dir, name) else {
                return;
            };
            Some((boot, viewers))
        } else {
            None
        };
        if let Some(child) = &mut self.child {
            // Signal the owned emulator PID directly. A recycled ADB serial
            // may already refer to a different emulator.
            if matches!(child.try_wait(), Ok(None)) {
                // Windows has no SIGTERM; the kill below stops it there.
                #[cfg(unix)]
                unsafe {
                    libc::kill(child.id() as libc::pid_t, libc::SIGTERM)
                };
                for _ in 0..20 {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

/// Entry point invoked by the pane, which already knows the ADB serial.
pub fn pane_drive(id: &str) -> Result<Value, String> {
    let mut input = String::new();
    std::io::stdin()
        .take(1_048_576)
        .read_to_string(&mut input)
        .map_err(|e| e.to_string())?;
    let request = serde_json::from_str(&input).map_err(|e| e.to_string())?;
    Target::from_pane()?.drive(id, &request)
}

pub fn write_screenshot(id: &str, path: &Path) -> Result<(), String> {
    let bytes = Target::resolve(id)?.screenshot()?;
    std::fs::File::create(path)
        .and_then(|mut file| file.write_all(&bytes))
        .map_err(|e| format!("couldn't save {} ({e})", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emulator_startup_error_prefers_the_fatal_message_over_later_output() {
        let log = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            log.path(),
            "INFO | Boot properties\nFATAL        | Not enough space to create userdata partition.\nERROR | Shutting down\n",
        )
        .unwrap();
        assert_eq!(
            boot_error(log.path()).as_deref(),
            Some("Not enough space to create userdata partition.")
        );
    }

    #[test]
    fn emulator_startup_error_only_looks_at_recent_errors() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let contents = format!(
            "FATAL | Old failure\n{}\nERROR | AVD is locked\nINFO | Details unneeded in the pane\n",
            "x".repeat(9000)
        );
        std::fs::write(log.path(), contents).unwrap();
        assert_eq!(boot_error(log.path()).as_deref(), Some("AVD is locked"));
        std::fs::write(log.path(), "INFO | No errors\n").unwrap();
        assert_eq!(boot_error(log.path()), None);
    }

    #[test]
    fn accessibility_nodes_keep_roles_bounds_and_state_without_passwords() {
        let xml = r#"<hierarchy>
          <node package="com.example.app" class="android.widget.FrameLayout" bounds="[0,0][400,800]">
            <node class="android.widget.Button" resource-id="com.example.app:id/save"
                  text="Submit" content-desc="Save" clickable="true" enabled="false" bounds="[20,30][120,75]"/>
            <node class="android.widget.Switch" checkable="true" checked="true" bounds="[0,30][10,50]"/>
            <node class="android.widget.EditText" text="value" content-desc="Username" bounds="[0,100][400,150]"/>
            <node class="android.widget.EditText" text="secret" password="true" bounds="[0,160][400,210]"/>
            <node class="android.view.View" clickable="true" bounds="[0,230][400,270]">
              <node class="android.widget.TextView" text="Search settings" bounds="[0,235][200,265]"/>
            </node>
            <node class="com.example.PinView" text="hunter2" password="true" bounds="[0,280][400,320]"/>
          </node>
        </hierarchy>"#;
        let snapshot = hierarchy(xml, 400, 800).unwrap();
        let rows = snapshot["elements"].as_array().unwrap();
        assert_eq!(rows[0]["id"], "com.example.app");
        assert_eq!(
            rows[2],
            json!({
                "role": "Button", "label": "Save", "value": "", "id": "com.example.app:id/save",
                "disabled": true, "frame": [20, 30, 100, 45], "depth": 2,
            })
        );
        assert_eq!(rows[3]["role"], "CheckBox");
        assert_eq!(rows[3]["value"], "1");
        assert_eq!(rows[4]["role"], "TextField");
        assert_eq!(rows[4]["label"], "Username");
        assert_eq!(rows[4]["value"], "value");
        assert_eq!(rows[5]["value"], "");
        assert_eq!(rows[6]["label"], "Search settings");
        let pin = rows.last().unwrap();
        assert_eq!((&pin["label"], &pin["value"]), (&json!(""), &json!("")));
        assert!(hierarchy("<broken", 400, 800).is_err());
    }

    #[test]
    fn a_command_that_hangs_past_its_deadline_is_stopped_with_an_error() {
        let started = Instant::now();
        let result = output_by(
            Command::new("sleep").arg("5"),
            started + Duration::from_millis(100),
        );
        assert!(result.unwrap_err().contains("didn't answer in time"));
        assert!(started.elapsed() < Duration::from_secs(2));
        let echoed = output_by(Command::new("echo").arg("hi"), started + DISCOVERY);
        assert_eq!(echoed.unwrap(), b"hi\n");
    }

    #[test]
    fn hardware_keys_and_chords_use_android_keycodes() {
        assert_eq!(key_command("enter").unwrap(), ["keyevent", "KEYCODE_ENTER"]);
        assert_eq!(
            key_command("cmd+a").unwrap(),
            ["keycombination", "KEYCODE_CTRL_LEFT", "KEYCODE_A"]
        );
        assert_eq!(
            key_command("shift+tab").unwrap(),
            ["keycombination", "KEYCODE_SHIFT_LEFT", "KEYCODE_TAB"]
        );
        assert_eq!(
            key_command("A").unwrap(),
            ["keycombination", "KEYCODE_SHIFT_LEFT", "KEYCODE_A"]
        );
        assert_eq!(key_command("+").unwrap(), ["text", "+"]);
        assert_eq!(
            key_command("ctrl++").unwrap(),
            ["keycombination", "KEYCODE_CTRL_LEFT", "KEYCODE_PLUS"]
        );
        assert!(key_command("unknown").is_err());
        assert!(key_command("unknown+a").is_err());
    }

    #[test]
    fn typing_keeps_spaces_and_literal_percent_s_and_sends_tab_and_enter() {
        assert_eq!(
            text_commands("a b%s\tc\r\n").unwrap(),
            [
                ["text", "a%sb%"],
                ["text", "s"],
                ["keyevent", "KEYCODE_TAB"],
                ["text", "c"],
                ["keyevent", "KEYCODE_ENTER"],
            ]
        );
        assert!(text_commands("").unwrap().is_empty());
        assert!(text_commands("café").is_err());
        assert!(text_commands("a\0b").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn emulator_lookup_skips_physical_device_metadata() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let adb = dir.path().join("adb");
        std::fs::write(
            &adb,
            r#"#!/bin/sh
case "$*" in
    devices) printf 'List of devices attached\nphone.local:5555 device\nemulator-5554 device\n';;
    '-s emulator-5554 emu avd name') printf 'Pixel\nOK\n';;
    *) touch "$0.unexpected"; exit 1;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o700)).unwrap();

        let emulators = running_emulators(&adb, Instant::now() + DISCOVERY).unwrap();
        assert_eq!(
            emulators.get("Pixel").map(String::as_str),
            Some("emulator-5554")
        );
        assert!(!dir.path().join("adb.unexpected").exists());
    }

    #[cfg(unix)]
    #[test]
    fn attaching_to_a_running_emulator_leaves_it_running_on_close() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let adb = dir.path().join("adb");
        std::fs::write(
            &adb,
            r#"#!/bin/sh
case "$*" in
    devices) printf 'List of devices attached\nemulator-5554 device\n';;
    '-s emulator-5554 emu avd name') printf 'Pixel\nOK\n';;
    *'emu kill'*) touch "$0.killed"; exit 1;;
    *) touch "$0.unexpected"; exit 1;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o700)).unwrap();

        let boot = Boot::open_emulator(adb, "Pixel", dir.path()).unwrap();
        assert_eq!(boot.target.serial, "emulator-5554");
        assert!(boot.child.is_none());
        assert!(boot.emulator_name.is_none());
        assert_eq!(boot.guard(std::process::id()), Ok(()));
        drop(boot);
        assert!(!dir.path().join("adb.killed").exists());
        assert!(!dir.path().join("adb.unexpected").exists());
    }

    #[cfg(unix)]
    #[test]
    fn multiple_panes_can_attach_to_the_same_running_emulator_and_adb_device() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let adb = dir.path().join("adb");
        std::fs::write(
            &adb,
            r#"#!/bin/sh
case "$*" in
    devices) printf 'List of devices attached\nemulator-5554 device\nphone-1 device\n';;
    '-s emulator-5554 emu avd name') printf 'Pixel\nOK\n';;
    '-s phone-1 get-state') printf 'device\n';;
    *) exit 1;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o700)).unwrap();

        let first = Boot::open_emulator(adb.clone(), "Pixel", dir.path()).unwrap();
        let second = Boot::open_emulator(adb.clone(), "Pixel", dir.path()).unwrap();
        assert_eq!(first.target.serial, "emulator-5554");
        assert_eq!(second.target.serial, "emulator-5554");
        assert!(
            exclusive_viewer_lock(dir.path(), "Pixel")
                .unwrap()
                .is_none()
        );
        drop(first);
        assert!(
            exclusive_viewer_lock(dir.path(), "Pixel")
                .unwrap()
                .is_none()
        );
        drop(second);
        assert!(
            exclusive_viewer_lock(dir.path(), "Pixel")
                .unwrap()
                .is_some()
        );

        let first_adb = Boot::open_adb(adb.clone(), "phone-1").unwrap();
        let second_adb = Boot::open_adb(adb, "phone-1").unwrap();
        assert_eq!(first_adb.target.serial, "phone-1");
        assert_eq!(second_adb.target.serial, "phone-1");
    }

    #[cfg(unix)]
    #[test]
    fn owned_emulator_stays_alive_while_another_pane_is_viewing_it() {
        let dir = tempfile::tempdir().unwrap();
        let sleeper = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = sleeper.id() as libc::pid_t;
        let owner_viewer = viewer_lock(dir.path(), "Pixel").unwrap();
        let other_viewer = viewer_lock(dir.path(), "Pixel").unwrap();
        let owned = Boot {
            target: Target {
                adb: PathBuf::from("/usr/bin/false"),
                serial: "emulator-5554".into(),
            },
            emulator_name: Some("Pixel".into()),
            child: Some(sleeper),
            lock_dir: Some(dir.path().to_path_buf()),
            viewer_lock: Some(owner_viewer),
        };

        // Dropping the owning pane while another viewer is active must leave the child running.
        drop(owned);
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        assert!(
            exclusive_viewer_lock(dir.path(), "Pixel")
                .unwrap()
                .is_none()
        );

        // Once the second viewer drops, the exclusive viewer lock is free.
        drop(other_viewer);
        assert!(
            exclusive_viewer_lock(dir.path(), "Pixel")
                .unwrap()
                .is_some()
        );

        // Clean up the test sleeper process.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            let mut status = 0;
            libc::waitpid(pid, &mut status, 0);
        }
    }

    #[test]
    fn device_names_and_serials_only_accept_supported_identifiers() {
        assert_eq!(name("android-Pixel_8.API-35"), Some("Pixel_8.API-35"));
        assert_eq!(
            parse_id("android-Pixel_8.API-35"),
            Some(DeviceId::Emulator("Pixel_8.API-35"))
        );
        assert_eq!(
            parse_id("adb-127.0.0.1:15555"),
            Some(DeviceId::Adb("127.0.0.1:15555"))
        );
        assert_eq!(
            parse_id("adb-[2001:db8::1]:5555"),
            Some(DeviceId::Adb("[2001:db8::1]:5555"))
        );
        assert_eq!(
            parse_id("adb-R58M12345AB"),
            Some(DeviceId::Adb("R58M12345AB"))
        );
        for id in [
            "Pixel",
            "android-",
            "android-Pixel Phone",
            "android-../../test",
            "adb-",
            "adb--flag",
            "adb-../bad",
            "adb-127.0.0.1:15555;rm",
            "adb-[::1]:5555;rm",
            "adb-[example.com]:5555",
            "adb-[::1]:+5555",
            "adb-[::1]:65536",
        ] {
            assert_eq!(parse_id(id), None, "unexpectedly accepted {id}");
        }
        assert!(valid_serial("emulator-5554"));
        for serial in ["", "device-5554", "emulator-65536", "emulator-5554;"] {
            assert!(!valid_serial(serial));
        }
        for serial in [
            "emulator-5554",
            "127.0.0.1:15555",
            "R58M12345AB",
            "adb-R58M-xyz._adb-tls-connect._tcp",
        ] {
            assert!(valid_adb_serial(serial), "should accept {serial}");
        }
        for serial in ["", "-s", "../x", "a b", "a/b", "127.0.0.1:5555;"] {
            assert!(!valid_adb_serial(serial), "should reject {serial}");
        }
    }

    #[test]
    fn android_version_and_phone_shape_come_from_the_avd_config() {
        let config = "image.sysdir.1=system-images/android-35/google_apis/arm64-v8a/\n\
                      hw.device.name=pixel_8\nhw.lcd.width=1080\nhw.lcd.height=2400\nhw.lcd.density=420";
        assert!(phone(config));
        assert_eq!(runtime(config), "Android 15");
        assert_eq!(runtime(""), "Android");
        assert!(!phone("hw.device.name = pixel_fold"));
        assert!(!phone("hw.lcd.width=1800\nhw.lcd.height=2200"));
        assert!(!phone(
            "hw.lcd.width=1600\nhw.lcd.height=2560\nhw.lcd.density=320"
        ));
    }

    #[test]
    fn png_size_requires_a_valid_header_and_nonzero_dimensions() {
        let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        header.extend(1080u32.to_be_bytes());
        header.extend(2400u32.to_be_bytes());
        assert_eq!(dimensions(&header).unwrap(), [1080, 2400]);
        assert!(dimensions(b"adb error").is_err());
        assert!(dimensions(&header[..23]).is_err());
        header[16..20].fill(0);
        assert!(dimensions(&header).is_err());
    }
}
