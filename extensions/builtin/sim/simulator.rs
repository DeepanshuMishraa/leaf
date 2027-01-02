//! `leaf sim`: iOS and Android devices in a Kitty graphics terminal or Rex pane on macOS.
//! Android Emulator runs through ADB (androidsim.rs).
//!
//! The pane is a native helper (src/simulator.swift with src/sim-surface.swift,
//! compiled by build.rs and embedded here; see src/helper.rs). It loads the
//! downloaded model, boots the device, shows its live screen and sends
//! touches and keys. It also listens on a Unix socket, one per
//! device, which `leaf sim snapshot|tap|swipe|type|key|button|info` talk to.
//! With no pane on a booted device, those run the helper headless
//! (`leaf-sim-host --drive`), one request each. `screenshot`, `open-url`
//! and `launch` go through `simctl`. Snapshots and their refs are in
//! simsnap.rs.
//!
//! Asking about the screen: the helper sends a JSON object to leaf. Leaf
//! saves a screenshot, sends the question with its path to the person's
//! agent, and answers on the helper's stdin.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::androidsim;
use crate::helper::{Part, macos_version};
use crate::simmodels::Platform;
use crate::simsnap::{Detail, Element, Key, Snapshot, Tree, Unresolved, parse_ref};

const SIM_HOST: &[u8] = leaf_assets::SIM_HOST;
/// Runs inside the iPhone Duo's simulator to move its hinge (src/duo-hinge.m).
const DUO_HINGE: &[u8] = leaf_assets::DUO_HINGE;

const USAGE: &str = "Usage: leaf sim install [--platform ios|android] [--yes]   download the selected platform’s models
       leaf sim list [--json]            installed iOS and Android simulators
       leaf sim open [--2d] [--overlay] [--stay-awake] [--turn-screen-off] [--screen-off-timeout <secs>]
                     [--power-off-on-close] [--scrcpy-arg <key=value>] [udid]
                                         show one in this pane (3D by default, or flat 2D);
                                         with no udid, the only one installed, or choose by number
       leaf sim info                     the device and its screen size in pixels
       leaf sim snapshot [-i] [--diff]   the screen's elements, each with a ref (@e3) to act on;
                                         -i only what can be acted on, --diff only what changed
       leaf sim screenshot [file.png]    save the screen; prints the file's path
       leaf sim tap <@ref | x y>         tap an element, or a point in screenshot pixels (0,0 top left)
       leaf sim swipe <x1> <y1> <x2> <y2> [seconds]
       leaf sim scroll <up|down|left|right> [@ref]
       leaf sim type [@ref] <text>       type on the simulator's keyboard, first tapping @ref
       leaf sim fill <@ref> <text>       tap a field, clear it and type
       leaf sim key <name>               enter, escape, backspace, tab, space, up, down… or a chord: cmd+a
       leaf sim button <name>            home, lock, side, siri (iOS), back, recents, power, assistant (Android)
       leaf sim wait <text> [seconds]    until an element showing the text is on screen (10 s)
       leaf sim apps                     installed apps and their bundle ids
       leaf sim launch <bundle id|name>  start an installed app by name or app ID
       leaf sim open-url <url>           open a link or deep link
Add --device <udid> to pick a simulator when more than one is open or booted.
Put -- before text that starts with --device: leaf sim type -- --device";

/// One installed iOS simulator or Android virtual device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Device {
    pub udid: String,
    pub name: String,
    /// Such as "iOS 26.1".
    pub runtime: String,
    /// simctl's state: "Booted", "Shutdown", "Booting"…
    pub state: String,
    /// The body the pane draws it on.
    #[serde(skip)]
    body: Body,
    #[serde(skip)]
    version: Vec<u32>,
}

/// The 3D model to draw unless flat mode was requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Body {
    /// The foldable iPhone Duo, which opens and shuts.
    Duo,
    /// The iPhone 18 Pro Max.
    ProMax18,
    /// The iPhone 17 Pro Max.
    ProMax17,
    /// All iPads share the Pro body, fitted to each display.
    IPad,
    Galaxy,
}

impl Body {
    /// The body for a simctl device type identifier, such as
    /// `com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max`.
    /// None for every device leaf doesn't offer.
    fn for_device_type(identifier: &str) -> Option<Body> {
        match identifier.rsplit('.').next().unwrap_or_default() {
            "iPhone-Duo" => Some(Body::Duo),
            "iPhone-18-Pro-Max" => Some(Body::ProMax18),
            "iPhone-17-Pro-Max" => Some(Body::ProMax17),
            name if name == "iPad" || name.starts_with("iPad-") => Some(Body::IPad),
            _ => None,
        }
    }

    /// The body when simctl left the device type off and only the name is
    /// known. A shorter name, such as iPhone 18 Pro, is not the Pro Max.
    fn for_name(name: &str) -> Option<Body> {
        match name {
            "iPhone Duo" => Some(Body::Duo),
            "iPhone 18 Pro Max" => Some(Body::ProMax18),
            "iPhone 17 Pro Max" => Some(Body::ProMax17),
            name if name == "iPad" || name.starts_with("iPad ") => Some(Body::IPad),
            _ => None,
        }
    }

    fn model(self) -> &'static str {
        match self {
            Body::Duo => "iphone-duo-open.usdz",
            Body::ProMax18 => "iphone.usdz",
            Body::ProMax17 => "iphone-17-pro-max.usdz",
            Body::IPad => "ipad-pro.usdz",
            Body::Galaxy => crate::simmodels::GALAXY.file,
        }
    }
}

impl Device {
    /// A device as `leaf sim list` would list it, for other modules' tests.
    #[cfg(test)]
    pub fn listed(udid: &str, name: &str, runtime: &str, state: &str) -> Device {
        Device {
            udid: udid.into(),
            name: name.into(),
            runtime: runtime.into(),
            state: state.into(),
            body: Body::ProMax17,
            version: Vec::new(),
        }
    }

    /// An Android emulator as `leaf sim list` would list it, for other
    /// modules' tests.
    #[cfg(test)]
    pub fn listed_android(name: &str) -> Device {
        Device {
            body: Body::Galaxy,
            ..Device::listed(
                &format!("{}{name}", crate::androidsim::PREFIX),
                name,
                "Android 16",
                "Shutdown",
            )
        }
    }

    pub fn platform(&self) -> Platform {
        if self.body == Body::Galaxy {
            Platform::Android
        } else {
            Platform::Ios
        }
    }

    pub fn booted(&self) -> bool {
        self.state == "Booted"
    }
}

#[derive(Deserialize)]
struct Listing {
    devices: BTreeMap<String, Vec<Listed>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    udid: String,
    name: String,
    state: String,
    #[serde(default = "available")]
    is_available: bool,
    #[serde(default)]
    device_type_identifier: String,
}

fn available() -> bool {
    true
}

/// A runtime identifier such as `com.apple.CoreSimulator.SimRuntime.iOS-26-1`
/// as its platform and version. A device-specific runtime adds the model
/// after the version (`iOS-27-2-iPhone19-4`); the version stops there.
fn runtime(identifier: &str) -> Option<(&str, Vec<u32>)> {
    let tail = identifier.rsplit('.').next()?;
    let mut parts = tail.split('-');
    let platform = parts.next()?;
    let version: Vec<u32> = parts.map_while(|part| part.parse().ok()).collect();
    (!version.is_empty()).then_some((platform, version))
}

/// The iPhones and iPads in `simctl list devices available -j` output: booted
/// first, then iPhones before iPads, then the newest iOS, then by name.
fn parse_devices(json: &str) -> Result<Vec<Device>, String> {
    let listing: Listing = serde_json::from_str(json)
        .map_err(|e| format!("simctl's device list couldn't be read ({e})"))?;
    let mut devices: Vec<Device> = listing
        .devices
        .iter()
        .filter_map(|(identifier, listed)| {
            let (platform, version) = runtime(identifier)?;
            (platform == "iOS").then_some((version, listed))
        })
        .flat_map(|(version, listed)| {
            listed
                .iter()
                .filter(|device| device.is_available)
                .filter_map(move |device| {
                    let body = if device.device_type_identifier.is_empty() {
                        Body::for_name(&device.name)
                    } else {
                        Body::for_device_type(&device.device_type_identifier)
                    }?;
                    Some(Device {
                        udid: device.udid.clone(),
                        name: device.name.clone(),
                        runtime: format!(
                            "iOS {}",
                            version
                                .iter()
                                .map(u32::to_string)
                                .collect::<Vec<_>>()
                                .join(".")
                        ),
                        state: device.state.clone(),
                        body,
                        version: version.clone(),
                    })
                })
        })
        .collect();
    devices.sort_by(|a, b| {
        b.booted()
            .cmp(&a.booted())
            .then_with(|| (a.body == Body::IPad).cmp(&(b.body == Body::IPad)))
            .then_with(|| b.version.cmp(&a.version))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(devices)
}

/// What went wrong running a `leaf sim` command, for the person or agent.
#[derive(Debug, PartialEq, Eq)]
enum SimError {
    /// Plain message, already saying what to do.
    Message(String),
    /// Bad arguments: print the usage.
    Usage,
}

impl From<String> for SimError {
    fn from(message: String) -> Self {
        SimError::Message(message)
    }
}

/// The Xcode developer folder simulators come from.
fn developer_dir() -> Result<PathBuf, String> {
    let dir = match std::env::var_os("DEVELOPER_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => {
            let output = Command::new("/usr/bin/xcode-select")
                .arg("-p")
                .output()
                .map_err(|e| format!("xcode-select couldn't run ({e}). Install Xcode from the App Store to use simulators."))?;
            PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
        }
    };
    if !dir.join("Platforms/iPhoneSimulator.platform").is_dir()
        && !dir
            .join("../SharedFrameworks/SimulatorKit.framework")
            .is_dir()
    {
        return Err(format!(
            "{} isn't a full Xcode, and simulators come with Xcode. Install Xcode, then point at it with `sudo xcode-select -s /Applications/Xcode.app`.",
            dir.display()
        ));
    }
    Ok(dir)
}

/// Runs `xcrun simctl …`, returning its stdout or a message with its stderr.
fn simctl(args: &[&str]) -> Result<String, String> {
    let output = Command::new("/usr/bin/xcrun")
        .arg("simctl")
        .args(args)
        .output()
        .map_err(|e| format!("xcrun couldn't run ({e}). Install Xcode to use simulators."))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let why = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no reason given");
    Err(format!(
        "`xcrun simctl {}` failed: {why}",
        args.first().copied().unwrap_or_default()
    ))
}

fn ios_devices() -> Result<Vec<Device>, String> {
    parse_devices(&simctl(&["list", "devices", "available", "-j"])?)
}

pub fn devices() -> Result<Vec<Device>, String> {
    let android = androidsim::devices();
    let ios = ios_devices();
    let mut devices = match ios {
        Ok(devices) => devices,
        Err(_) if android.as_ref().is_ok_and(|devs| !devs.is_empty()) => Vec::new(),
        Err(error) => return Err(format!("{error} For Android, {}", androidsim::SETUP)),
    };
    match android {
        Ok(devs) => devices.extend(devs.into_iter().map(|dev| Device {
            udid: dev.udid,
            name: dev.name,
            state: if dev.booted { "Booted" } else { "Shutdown" }.into(),
            runtime: dev.runtime,
            body: Body::Galaxy,
            version: Vec::new(),
        })),
        Err(error) if devices.is_empty() => return Err(error),
        Err(_) => {}
    }
    devices.sort_by_key(|device| !device.booted());
    Ok(devices)
}

const NONE_INSTALLED: &str = "No supported simulators are installed. Create an iPhone Duo, iPhone 18 Pro Max, iPhone 17 Pro Max or iPad in Xcode, or create an Android phone in Android Studio’s Device Manager.";

const ADB_PANE_PREFIX: &str = "adb-pane-";

fn device_file_key(udid: &str) -> String {
    match androidsim::parse_id(udid) {
        Some(androidsim::DeviceId::Adb(serial)) => {
            use sha2::{Digest, Sha256};

            // A network serial can be longer than a macOS Unix socket path.
            let digest = Sha256::digest(serial.as_bytes());
            let mut key = ADB_PANE_PREFIX.to_owned();
            for byte in &digest[..12] {
                use std::fmt::Write as _;
                let _ = write!(key, "{byte:02x}");
            }
            key
        }
        Some(androidsim::DeviceId::Emulator(_)) => udid.to_owned(),
        None => udid.to_uppercase(),
    }
}

fn android_target(udid: &str) -> Result<androidsim::Target, String> {
    androidsim::Target::resolve(udid)
}

/// Where a device's pane listens for `leaf sim` commands.
fn socket_dir() -> Result<PathBuf, String> {
    let home =
        std::env::var_os("HOME").ok_or("HOME is unset, so leaf can't find the simulator panes")?;
    Ok(PathBuf::from(home).join("Library/Caches/leaf/sim"))
}

fn socket_path(udid: &str) -> Result<PathBuf, String> {
    Ok(socket_dir()?.join(format!("{}.sock", device_file_key(udid))))
}

/// The devices open in a Leaf pane right now, by udid.
fn open_panes() -> Vec<String> {
    let Ok(dir) = socket_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut udids: Vec<String> = entries
        .flatten()
        .filter_map(|entry| pane_device(&entry.path()))
        .collect();
    udids.sort();
    udids
}

fn pane_device(path: &Path) -> Option<String> {
    let key = path.file_name()?.to_str()?.strip_suffix(".sock")?;
    let mut stream = UnixStream::connect(path).ok()?;
    if !key.starts_with(ADB_PANE_PREFIX) {
        return Some(key.to_owned());
    }
    let timeout = Some(Duration::from_millis(250));
    stream.set_read_timeout(timeout).ok()?;
    stream.set_write_timeout(timeout).ok()?;
    stream.write_all(b"{\"identify\":true}\n").ok()?;
    let mut reply = String::new();
    stream.take(1024).read_to_string(&mut reply).ok()?;
    let Answer::Ok(value) = serde_json::from_str(reply.trim()).ok()? else {
        return None;
    };
    let udid = value.as_str()?;
    (device_file_key(udid) == key).then(|| udid.to_owned())
}

/// `--device <udid>` taken out of `args`.
fn take_device(args: &[String]) -> Result<(Option<String>, Vec<String>), SimError> {
    let mut device = None;
    let mut rest = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        // `--` ends the options: `leaf sim type -- --device` types it.
        if arg == "--" {
            rest.extend(iter.cloned());
            break;
        }
        if arg == "--device" {
            device = Some(iter.next().ok_or(SimError::Usage)?.clone());
        } else if let Some(udid) = arg.strip_prefix("--device=") {
            device = Some(udid.to_owned());
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((device, rest))
}

/// Which device a command means: the one named, else the only one open in a
/// pane, else the only booted one.
fn pick_device(named: Option<String>) -> Result<String, String> {
    if let Some(udid) = named.or_else(|| {
        std::env::var("LEAF_SIM_DEVICE")
            .ok()
            .filter(|udid| !udid.is_empty())
    }) {
        if androidsim::is_android_prefix(&udid) && androidsim::parse_id(&udid).is_none() {
            return Err(
                "Invalid Android device id. Run `leaf sim list` for the available ids.".into(),
            );
        }
        return Ok(udid);
    }
    let panes = open_panes();
    match panes.as_slice() {
        [one] => return Ok(one.clone()),
        [] => {}
        many => {
            return Err(format!(
                "{} simulators are open in Leaf panes ({}). Pick one with --device <udid>.",
                many.len(),
                many.join(", ")
            ));
        }
    }
    let booted: Vec<Device> = devices()?.into_iter().filter(Device::booted).collect();
    match booted.as_slice() {
        [one] => Ok(one.udid.clone()),
        [] => Err("No simulator is booted. Open one with `leaf sim open`, Leaf: Open Simulator… in Rex, or boot it in Xcode or Android Studio.".into()),
        many => Err(format!(
            "{} simulators are booted ({}). Pick one with --device <udid>.",
            many.len(),
            many.iter()
                .map(|d| format!("{} {}", d.name, d.udid))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// A pane's answer to one request.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Answer {
    Ok(serde_json::Value),
    Failed { message: String },
}

/// Windows has no Unix sockets in std and runs no simulator panes, so leaf
/// there never finds a pane listening.
#[cfg(windows)]
struct UnixStream;

#[cfg(windows)]
impl UnixStream {
    fn connect(_path: impl AsRef<Path>) -> std::io::Result<Self> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn set_read_timeout(&self, _timeout: Option<Duration>) -> std::io::Result<()> {
        Ok(())
    }

    fn set_write_timeout(&self, _timeout: Option<Duration>) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
impl Read for UnixStream {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}

#[cfg(windows)]
impl Write for UnixStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Sends one request to the pane showing `udid` and returns its answer.
fn ask_pane(udid: &str, request: &serde_json::Value) -> Result<serde_json::Value, String> {
    let path = socket_path(udid)?;
    let mut stream = UnixStream::connect(&path).map_err(|_| {
        format!("Simulator {udid} isn't open in a Leaf pane, so leaf can't touch or type on it. Open it with `leaf sim open {udid}`, or with Leaf: Open Simulator… in Rex.")
    })?;
    // Typing a long text takes a while; nothing else comes close.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(180)));
    let mut line = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(|e| format!("The simulator pane stopped listening ({e}). Nothing was sent."))?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).map_err(|e| {
        format!("The simulator pane didn't answer ({e}). The action may or may not have happened; take a screenshot to check.")
    })?;
    match serde_json::from_str::<Answer>(reply.trim()) {
        Ok(Answer::Ok(value)) => Ok(value),
        Ok(Answer::Failed { message }) => Err(message),
        Err(e) => Err(format!(
            "The simulator pane answered with something leaf couldn't read ({e}). Update leaf so the CLI and the pane match."
        )),
    }
}

/// How long after an action a snapshot waits for the screen to react.
const ACTION_GRACE: Duration = Duration::from_millis(1500);

fn action_path(udid: &str) -> Result<PathBuf, String> {
    Ok(socket_dir()?.join(format!("{}.acted", device_file_key(udid))))
}

/// Notes that something was just done to `udid`; best effort.
fn acted(udid: &str) {
    if let Ok(path) = action_path(udid) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, b"");
    }
}

/// How long ago something was last done to `udid` through leaf.
fn since_action(udid: &str) -> Option<Duration> {
    let modified = std::fs::metadata(action_path(udid).ok()?)
        .ok()?
        .modified()
        .ok()?;
    modified.elapsed().ok()
}

/// Sends `request` to the pane showing `udid` or, with none open, to the
/// helper run headless for this one request.
fn drive(udid: &str, request: &serde_json::Value) -> Result<serde_json::Value, String> {
    let acts = ["tap", "swipe", "type", "key", "button"]
        .iter()
        .any(|action| request.get(action).is_some());
    let answer = drive_once(udid, request);
    if acts {
        acted(udid);
    }
    answer
}

fn drive_once(udid: &str, request: &serde_json::Value) -> Result<serde_json::Value, String> {
    if UnixStream::connect(socket_path(udid)?).is_ok() {
        return ask_pane(udid, request);
    }
    if androidsim::parse_id(udid).is_some() {
        return android_target(udid)?.drive(udid, request);
    }
    let executable = helper()?;
    let mut child = Command::new(&executable)
        .arg("--drive")
        .env("LEAF_SIM_UDID", udid)
        .env("LEAF_DEVELOPER_DIR", developer_dir()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            format!(
                "couldn't start leaf's simulator driver at {} ({e}). Nothing was sent.",
                executable.display()
            )
        })?;
    if let Some(mut input) = child.stdin.take() {
        let line = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        input.write_all(&line).map_err(|e| {
            format!("leaf's simulator driver stopped early ({e}). Nothing was sent.")
        })?;
    }
    let output = child.wait_with_output().map_err(|e| {
        format!("lost track of leaf's simulator driver ({e}). The action may or may not have happened; take a snapshot to check.")
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    match serde_json::from_str::<Answer>(stdout.trim()) {
        Ok(Answer::Ok(value)) => Ok(value),
        Ok(Answer::Failed { message }) => Err(message),
        Err(_) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let why = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty());
            Err(format!(
                "leaf's simulator driver stopped without answering ({}; {}). The action may or may not have happened; take a snapshot to check.",
                output.status,
                why.unwrap_or("it printed nothing")
            ))
        }
    }
}

/// The frontmost app's elements, once the screen has been still for a
/// moment or after `settle` seconds.
fn tree(udid: &str, settle: f64) -> Result<Tree, String> {
    let value = drive(
        udid,
        &serde_json::json!({ "snapshot": { "settle": settle } }),
    )?;
    serde_json::from_value(value).map_err(|e| {
        format!("The simulator sent its screen in a form leaf couldn't read ({e}). Update leaf so the CLI and the pane match.")
    })
}

/// Where the last snapshot of `udid` is kept, for its refs and `--diff`.
fn snapshot_path(udid: &str) -> Result<PathBuf, String> {
    Ok(socket_dir()?.join(format!("{}.snapshot.json", device_file_key(udid))))
}

/// The last snapshot of `udid`; an empty one when there's none yet.
fn last_snapshot(udid: &str) -> Snapshot {
    snapshot_path(udid)
        .ok()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_snapshot(udid: &str, snapshot: &Snapshot) -> Result<(), String> {
    let path = snapshot_path(udid)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
    }
    // Written beside it and renamed over it, so a reader never sees half a file.
    let partial = path.with_extension(format!("json.{}", std::process::id()));
    let json = serde_json::to_vec(snapshot).map_err(|e| e.to_string())?;
    std::fs::write(&partial, json)
        .and_then(|()| std::fs::rename(&partial, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&partial);
            format!(
                "couldn't save the snapshot's refs to {} ({e}); refs from it won't work.",
                path.display()
            )
        })
}

/// Holds `udid`'s snapshot for one command, from reading the last one to
/// saving the next, so two commands at once can't hand out the same ref.
/// Released when dropped.
fn lock_snapshots(udid: &str) -> Result<std::fs::File, String> {
    let path = socket_dir()?.join(format!("{}.snapshot.lock", device_file_key(udid)));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("couldn't open {} ({e}).", path.display()))?;
    file.lock().map_err(|e| {
        format!(
            "couldn't lock {} ({e}); another leaf sim command may be stuck holding it.",
            path.display()
        )
    })?;
    Ok(file)
}

/// The element `@e<number>` from `udid`'s last snapshot names, on the
/// screen now, with the screen.
fn locate(udid: &str, number: u32) -> Result<(Element, Tree), String> {
    let snapshot = last_snapshot(udid);
    let tree = tree(udid, 1.0)?;
    let element = tree
        .resolve(&snapshot, number)
        .cloned()
        .map_err(|why| unresolved(number, why))?;
    Ok((element, tree))
}

/// What to tell the agent when `@e<number>` can't be acted on.
fn unresolved(number: u32, why: Unresolved) -> String {
    let named = |key: &Key| {
        let name = match (key.label.as_str(), key.id.as_str()) {
            ("", "") => String::new(),
            ("", id) => format!(" #{id}"),
            (label, _) => format!(" \"{label}\""),
        };
        format!("@e{number} ({}{name})", key.role.to_lowercase())
    };
    let shown = |app: &str| match app {
        "" => "the home screen".to_owned(),
        app => app.to_owned(),
    };
    match why {
        Unresolved::Unknown => format!(
            "@e{number} isn't in this simulator's last snapshot. Run `leaf sim snapshot` and use a ref it shows."
        ),
        Unresolved::OtherApp { then, now } => format!(
            "@e{number} is from {}, but {} is in front now. Run `leaf sim snapshot` for its refs.",
            shown(&then),
            shown(&now)
        ),
        Unresolved::Gone(key) => format!(
            "{} isn't on the screen now. Run `leaf sim snapshot` to see what is.",
            named(&key)
        ),
        Unresolved::Ambiguous { key, at: (x, y) } => format!(
            "{} is one of {} elements that nothing tells apart, so a ref to it could hit another. In the snapshot it was at {x}, {y}: if the screen hasn't changed, tap it by position with `leaf sim tap {x} {y}`.",
            named(&key),
            key.of
        ),
    }
}

/// Taps `@e<number>` where a tap on it lands.
fn tap_ref(udid: &str, number: u32) -> Result<(), String> {
    let (element, tree) = locate(udid, number)?;
    let (x, y) = element.tap_point(tree.width, tree.height);
    // The screen's size goes with the tap: if the Duo folded since the
    // frame was read, the pane refuses it rather than tap the wrong place.
    let request = serde_json::json!({ "tap": { "at": [x, y], "size": [tree.width, tree.height] } });
    drive(udid, &request)?;
    Ok(())
}

/// Characters `leaf sim type` can't type: it uses a US keyboard, which
/// has every printable ASCII character, space, tab and return
/// (`Keys.stroke` in simulator.swift).
fn untypeable(text: &str) -> Vec<char> {
    let mut out: Vec<char> = text
        .chars()
        .filter(|c| !(c.is_ascii_graphic() || matches!(c, ' ' | '\n' | '\t')))
        .collect();
    out.dedup();
    out
}

/// A swipe that scrolls `direction` across `area` (x, y, width, height):
/// "down" moves the content up to show what's below.
fn scroll_swipe(direction: &str, area: [i64; 4]) -> Option<([i64; 2], [i64; 2])> {
    let [x, y, w, h] = area;
    let (cx, cy) = (x + w / 2, y + h / 2);
    let (near_x, far_x) = (x + w * 3 / 10, x + w * 7 / 10);
    let (near_y, far_y) = (y + h * 3 / 10, y + h * 7 / 10);
    match direction {
        "down" => Some(([cx, far_y], [cx, near_y])),
        "up" => Some(([cx, near_y], [cx, far_y])),
        "right" => Some(([far_x, cy], [near_x, cy])),
        "left" => Some(([near_x, cy], [far_x, cy])),
        _ => None,
    }
}

/// An installed app.
#[derive(Debug, PartialEq, Eq)]
struct App {
    name: String,
    bundle: String,
    /// Installed by someone, not part of iOS.
    user: bool,
}

/// `simctl listapps`, as JSON (plutil's conversion of its property list).
fn parse_apps(json: &str) -> Result<Vec<App>, String> {
    let listed: BTreeMap<String, serde_json::Value> = serde_json::from_str(json)
        .map_err(|e| format!("couldn't read simctl's list of apps ({e})."))?;
    let mut apps: Vec<App> = listed
        .into_iter()
        .map(|(bundle, info)| {
            let text = |key: &str| info.get(key).and_then(|v| v.as_str()).map(str::to_owned);
            App {
                name: text("CFBundleDisplayName")
                    .or_else(|| text("CFBundleName"))
                    .unwrap_or_else(|| bundle.clone()),
                user: text("ApplicationType").as_deref() == Some("User"),
                bundle,
            }
        })
        .collect();
    apps.sort_by_key(|app| (!app.user, app.name.to_lowercase()));
    Ok(apps)
}

fn apps(udid: &str) -> Result<Vec<App>, String> {
    if androidsim::parse_id(udid).is_some() {
        return Ok(android_target(udid)?
            .apps()?
            .into_iter()
            .map(|(name, bundle, user)| App { name, bundle, user })
            .collect());
    }
    let plist = simctl(&["listapps", udid])?;
    let mut plutil = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("plutil couldn't run ({e}), so leaf can't read the app list."))?;
    if let Some(mut input) = plutil.stdin.take() {
        input
            .write_all(plist.as_bytes())
            .map_err(|e| format!("plutil stopped early ({e})."))?;
    }
    let output = plutil
        .wait_with_output()
        .map_err(|e| format!("plutil didn't finish ({e})."))?;
    parse_apps(&String::from_utf8_lossy(&output.stdout))
}

/// The bundle id `name` means: itself when it looks like one, else the
/// app with that name, or the only one whose name starts with it.
fn bundle_for(name: &str, apps: &[App]) -> Result<String, String> {
    if let Some(app) = apps.iter().find(|app| app.bundle == name) {
        return Ok(app.bundle.clone());
    }
    let wanted = name.to_lowercase();
    if let Some(app) = apps.iter().find(|app| app.name.to_lowercase() == wanted) {
        return Ok(app.bundle.clone());
    }
    let starting: Vec<&App> = apps
        .iter()
        .filter(|app| app.name.to_lowercase().starts_with(&wanted))
        .collect();
    match starting.as_slice() {
        [one] => Ok(one.bundle.clone()),
        [] => Err(format!(
            "No installed app is called {name}. `leaf sim apps` lists them."
        )),
        many => Err(format!(
            "{name} could be {}. Use the full name or the bundle id.",
            many.iter()
                .map(|app| format!("{} ({})", app.name, app.bundle))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn number(text: &str) -> Result<f64, SimError> {
    text.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or(SimError::Usage)
}

/// The width and height a PNG file says it has.
fn png_size(path: &Path) -> Option<(u32, u32)> {
    let mut header = [0u8; 24];
    std::fs::File::open(path)
        .ok()?
        .read_exact(&mut header)
        .ok()?;
    if &header[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let width = u32::from_be_bytes(header[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(header[20..24].try_into().ok()?);
    Some((width, height))
}

/// Saves the screen of `udid` to `path`, or to a new file in leaf's cache.
fn screenshot(udid: &str, path: Option<&str>) -> Result<PathBuf, String> {
    let target = match path {
        Some(path) => PathBuf::from(path),
        None => {
            let dir = socket_dir()?.join("shots");
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
            prune(&dir, 40);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or_default();
            dir.join(format!("{udid}-{stamp}.png"))
        }
    };
    if androidsim::parse_id(udid).is_some() {
        androidsim::write_screenshot(udid, &target)?;
        return Ok(target);
    }
    let shown = target.to_string_lossy().into_owned();
    // The iPhone Duo has two built-in screens, and simctl won't pick one. A
    // Leaf pane showing it knows which faces front: the cover ("primary")
    // folded, the inner screen ("primary-1") open. Without one, iOS is on
    // the cover unless something else unfolded it.
    let display = ask_pane(udid, &serde_json::json!({ "info": {} }))
        .ok()
        .and_then(|info| info.get("display")?.as_str().map(str::to_owned));
    match &display {
        // The pane named the screen that faces front; capturing another
        // would show the agent the wrong one, so its error stands.
        Some(display) => simctl(&[
            "io",
            udid,
            "screenshot",
            "--type=png",
            &format!("--display={display}"),
            &shown,
        ])?,
        None => simctl(&["io", udid, "screenshot", "--type=png", &shown]).or_else(|first| {
            simctl(&[
                "io",
                udid,
                "screenshot",
                "--type=png",
                "--display=primary",
                &shown,
            ])
            .map_err(|_| first)
        })?,
    };
    Ok(target)
}

/// Keeps the newest `keep` files in `dir`; best effort.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    files.sort_by_key(|file| std::cmp::Reverse(file.0));
    for (_, path) in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(path);
    }
}

// Asking the agent about the screen -----------------------------------------

/// A question about the screen, from the helper.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Ask {
    question: String,
    /// x, y, width, height in screenshot pixels.
    #[serde(default)]
    region: Option<[u32; 4]>,
}

/// A line the helper writes.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Ask(Ask),
    Agent {},
}

/// A line written back to the helper.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Sent { agent: String },
    Failed { message: String, prompt: String },
    Agent { name: Option<String> },
}

/// What a screenshot for a question came to.
enum Shot {
    Saved {
        path: PathBuf,
        size: Option<(u32, u32)>,
    },
    Missing {
        why: String,
    },
}

/// The prompt for the agent: which device, where its screenshot is, the
/// marked region, how to drive it, then the question.
fn prompt(device: &Device, shot: &Shot, ask: &Ask) -> String {
    let simulator = match device.platform() {
        Platform::Ios => "iOS Simulator",
        Platform::Android => "Android Emulator",
    };
    let mut out = format!(
        "From the {simulator} open in leaf: {} ({}), device {}.\n",
        device.name, device.runtime, device.udid
    );
    match shot {
        Shot::Saved { path, size } => {
            out.push_str(&format!(
                "A screenshot of its screen is at {}",
                path.display()
            ));
            if let Some((width, height)) = size {
                out.push_str(&format!(" ({width}×{height} pixels)"));
            }
            out.push_str(".\n");
            if let Some([x, y, width, height]) = ask.region {
                out.push_str(&format!(
                    "The person marked the part of it at x {x}, y {y}, {width} wide and {height} tall, in the screenshot's pixels from the top left.\n"
                ));
            }
        }
        Shot::Missing { why } => {
            out.push_str(&format!(
                "leaf couldn't save a screenshot ({why}); take one with `leaf sim screenshot --device {}`.\n",
                device.udid
            ));
        }
    }
    out.push_str(&format!(
        "You can drive this simulator with `leaf sim snapshot` (its elements, each with a ref like @e3), `leaf sim tap @e3` or `leaf sim tap X Y`, `leaf sim swipe X1 Y1 X2 Y2`, `leaf sim type TEXT`, `leaf sim key NAME`, `leaf sim button home` and `leaf sim screenshot`, in screenshot pixels, adding `--device {}`.\n\n",
        device.udid
    ));
    let question = match ask.question.trim() {
        "" => "Explain what's on this screen and where it comes from in the code.",
        question => question,
    };
    out.push_str(question);
    out.push('\n');
    out
}

/// Answers one line from the helper.
fn answer(device: &Device, line: &str) -> Reply {
    let ask = match serde_json::from_str::<Request>(line) {
        Ok(Request::Ask(ask)) => ask,
        Ok(Request::Agent {}) => {
            return Reply::Agent {
                name: crate::agent::current(),
            };
        }
        Err(error) => {
            return Reply::Failed {
                message: format!(
                    "leaf couldn't read the simulator's request ({error}). Nothing was sent."
                ),
                prompt: String::new(),
            };
        }
    };
    let shot = match screenshot(&device.udid, None) {
        Ok(path) => Shot::Saved {
            size: png_size(&path),
            path,
        },
        Err(why) => Shot::Missing { why },
    };
    let prompt = prompt(device, &shot, &ask);
    match crate::agent::deliver(&prompt) {
        Ok(agent) => Reply::Sent {
            agent: agent.command,
        },
        Err(error) => Reply::Failed {
            message: error.to_string(),
            prompt,
        },
    }
}

/// The helper on disk, with the Duo's hinge helper beside it. The device
/// models are downloaded apart, by `leaf sim install` (see simmodels.rs).
fn helper() -> Result<PathBuf, String> {
    if SIM_HOST.is_empty() {
        return Err("this leaf was built without the simulator pane (Apple's Swift toolchain wasn't available). Install Xcode, then reinstall leaf.".into());
    }
    let dir = crate::helper::unpack(
        "sim",
        "simulator",
        &[
            Part {
                name: "leaf-sim-host",
                gzip: SIM_HOST,
                mode: 0o755,
            },
            Part {
                name: "leaf-duo-hinge",
                gzip: DUO_HINGE,
                mode: 0o755,
            },
        ],
    )?;
    Ok(dir.join("leaf-sim-host"))
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct OpenOptions {
    overlay: bool,
    flat: bool,
    stay_awake: bool,
    turn_screen_off: bool,
    screen_off_timeout: Option<u64>,
    power_off_on_close: bool,
    scrcpy_args: Vec<String>,
}

fn scrcpy_timeout(raw: &str) -> Result<u64, SimError> {
    let seconds = raw.parse::<u64>().map_err(|_| SimError::Usage)?;
    let max = crate::config::SimulatorConfig::MAX_SCREEN_OFF_SECONDS;
    if seconds > max {
        return Err(SimError::Message(format!(
            "--screen-off-timeout must be at most {max} seconds."
        )));
    }
    Ok(seconds)
}

/// The arguments of `leaf sim open`: at most one device plus optional flags
/// (`--overlay`, `--2d`, `--stay-awake`, `--turn-screen-off`, `--screen-off-timeout`,
/// `--power-off-on-close`, `--scrcpy-arg`), in any order.
fn open_args<'a>(args: &[&'a str]) -> Result<(OpenOptions, Option<&'a str>), SimError> {
    let mut opts = OpenOptions::default();
    let mut udid = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if arg == "--overlay" {
            if opts.overlay {
                return Err(SimError::Usage);
            }
            opts.overlay = true;
        } else if arg == "--2d" || arg == "--flat" {
            if opts.flat {
                return Err(SimError::Usage);
            }
            opts.flat = true;
        } else if arg == "--stay-awake" || arg == "-w" {
            opts.stay_awake = true;
        } else if arg == "--turn-screen-off" || arg == "-S" {
            opts.turn_screen_off = true;
        } else if arg == "--power-off-on-close" {
            opts.power_off_on_close = true;
        } else if arg == "--screen-off-timeout" {
            i += 1;
            let raw = args.get(i).ok_or(SimError::Usage)?;
            opts.screen_off_timeout = Some(scrcpy_timeout(raw)?);
        } else if let Some(raw) = arg.strip_prefix("--screen-off-timeout=") {
            opts.screen_off_timeout = Some(scrcpy_timeout(raw)?);
        } else if arg == "--scrcpy-arg" {
            i += 1;
            let raw = args.get(i).ok_or(SimError::Usage)?;
            crate::config::SimulatorConfig::check_scrcpy_arg(raw)?;
            opts.scrcpy_args.push((*raw).to_owned());
        } else if let Some(raw) = arg.strip_prefix("--scrcpy-arg=") {
            crate::config::SimulatorConfig::check_scrcpy_arg(raw)?;
            opts.scrcpy_args.push(raw.to_owned());
        } else if arg.starts_with('-') || udid.is_some() {
            return Err(SimError::Usage);
        } else {
            udid = Some(arg);
        }
        i += 1;
    }
    Ok((opts, udid))
}

/// The simulators `leaf sim open` offers when none is named, those running
/// first.
fn open_choices() -> Result<Vec<Device>, String> {
    let mut devices = devices()?;
    devices.sort_by_key(|device| !device.booted());
    Ok(devices)
}

/// The device `leaf sim open` shows when none is named: the only one there
/// is, or the one `input` numbers on the list written to `out`. A Rex
/// palette opens this in a pane on a remote host, where it can't list them.
fn choose_device(
    devices: &[Device],
    mut input: impl BufRead,
    mut out: impl Write,
) -> Result<String, String> {
    match devices {
        [] => Err(NONE_INSTALLED.into()),
        [only] => Ok(only.udid.clone()),
        many => {
            let write =
                |error: std::io::Error| format!("couldn't write the list of simulators ({error}).");
            writeln!(out, "Open which simulator?").map_err(write)?;
            for (at, device) in many.iter().enumerate() {
                let state = if device.booted() { ", running" } else { "" };
                writeln!(
                    out,
                    "  {}) {} ({}{state})",
                    at + 1,
                    device.name,
                    device.runtime
                )
                .map_err(write)?;
            }
            write!(out, "Number: ")
                .and_then(|()| out.flush())
                .map_err(write)?;
            let mut line = String::new();
            input
                .read_line(&mut line)
                .map_err(|error| format!("couldn't read your answer ({error})."))?;
            let answer = line.trim();
            answer
                .parse::<usize>()
                .ok()
                .and_then(|number| many.get(number.checked_sub(1)?))
                .map(|device| device.udid.clone())
                .ok_or_else(|| format!("`{answer}` isn't one of the numbers listed. Run `leaf sim open` again, or give an id from `leaf sim list`."))
        }
    }
}

const KITTY_REQUIRED: &str = "the simulator needs a terminal with Kitty graphics, such as Rex, Ghostty, kitty or WezTerm, outside tmux. In Rex, `leaf sim open --overlay <udid>` can use a floating window instead.";
const OVERLAY_REX_REQUIRED: &str = "the overlay simulator floats over a Rex pane. Run `leaf sim open --overlay` in Rex, or `leaf sim open` in a terminal with Kitty graphics.";

#[derive(Debug, PartialEq, Eq)]
struct OverlayHost {
    session: String,
    block: String,
    rex: PathBuf,
}

/// Checks that the terminal or Rex pane can host `leaf sim open`.
fn open_target(overlay: bool) -> Result<Option<OverlayHost>, String> {
    open_target_with(
        overlay,
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        crate::agent::rex_block,
        crate::agent::rex_session_api_id,
        crate::agent::rex_program,
    )
}

fn open_target_with(
    overlay: bool,
    terminal: bool,
    rex_block: impl FnOnce() -> Option<String>,
    rex_session: impl FnOnce() -> Result<String, String>,
    rex_program: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<Option<OverlayHost>, String> {
    if !overlay {
        if !terminal {
            return Err(KITTY_REQUIRED.into());
        }
        return Ok(None);
    }
    let Some(block) = rex_block() else {
        return Err(OVERLAY_REX_REQUIRED.into());
    };
    // Newer Rex sets only REX_BLOCK in a pane; the helper needs the session too.
    let session =
        rex_session().map_err(|error| format!("couldn't find this pane's Rex session: {error}"))?;
    let rex = rex_program()?;
    Ok(Some(OverlayHost {
        session,
        block,
        rex,
    }))
}

/// `leaf sim open <udid>`: the device in this pane until it closes.
fn open(
    udid: &str,
    options: OpenOptions,
    sim_cfg: crate::config::SimulatorConfig,
    rex_overlay: Option<OverlayHost>,
) -> Result<(), String> {
    let overlay = options.overlay;
    let android = androidsim::is_android_prefix(udid);
    let listed = if android { devices()? } else { ios_devices()? };
    if listed.is_empty() {
        return Err(NONE_INSTALLED.into());
    }
    let device = listed
        .into_iter()
        .find(|d| {
            if android {
                d.udid == udid
            } else {
                d.udid.eq_ignore_ascii_case(udid)
            }
        })
        .ok_or_else(|| {
            format!("No installed simulator has the id {udid}. `leaf sim list` shows the ids.")
        })?;
    let socket = socket_path(&device.udid)?;
    // The foldable Duo tracks hinge pose per pane, so keep it to one pane.
    if device.body == Body::Duo && UnixStream::connect(&socket).is_ok() {
        return Err(format!(
            "{} is already open in another Leaf pane. Use that one, or close it first.",
            device.name
        ));
    }
    let model = if sim_cfg.flat || options.flat {
        None
    } else {
        Some(crate::simmodels::path(device.body.model())?.ok_or_else(|| {
            format!(
                "The {} model is missing. Run `leaf sim install --platform {}`, then open the simulator again (or pass `--2d` for a flat screen).",
                device.platform().name(),
                device.platform().name().to_ascii_lowercase()
            )
        })?)
    };
    let executable = helper()?;
    let mut command = Command::new(&executable);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .env_remove("REX_SESSION")
        .env_remove("REX_BLOCK")
        .env_remove("LEAF_REX")
        .env(
            "LEAF_AGENT",
            crate::agent::default_agent().unwrap_or_default(),
        )
        .env("LEAF_SIM_UDID", &device.udid)
        .env("LEAF_SIM_NAME", &device.name)
        .env("LEAF_SIM_RUNTIME", &device.runtime)
        .env("LEAF_SIM_SOCKET", &socket)
        .env_remove("LEAF_SIM_MODEL")
        .env_remove("LEAF_SIM_FLAT")
        .env_remove("LEAF_SIM_ADB")
        .env_remove("LEAF_SIM_ANDROID_SERIAL")
        .env_remove("LEAF_SIM_SCRCPY_STAY_AWAKE")
        .env_remove("LEAF_SIM_SCRCPY_TURN_SCREEN_OFF")
        .env_remove("LEAF_SIM_SCRCPY_SCREEN_OFF_TIMEOUT")
        .env_remove("LEAF_SIM_SCRCPY_POWER_OFF_ON_CLOSE")
        .env_remove("LEAF_SIM_SCRCPY_ARGS");
    if let Some(host) = rex_overlay {
        command
            .env("REX_SESSION", host.session)
            .env("REX_BLOCK", host.block)
            .env("LEAF_REX", host.rex);
    }
    let stay_awake = sim_cfg.stay_awake || options.stay_awake;
    let turn_screen_off = sim_cfg.turn_screen_off || options.turn_screen_off;
    let screen_off_timeout = options.screen_off_timeout.or(sim_cfg.screen_off_timeout);
    let power_off_on_close = sim_cfg.power_off_on_close || options.power_off_on_close;
    let mut scrcpy_args = sim_cfg.scrcpy_args;
    scrcpy_args.extend(options.scrcpy_args);
    if stay_awake {
        command.env("LEAF_SIM_SCRCPY_STAY_AWAKE", "1");
    }
    if turn_screen_off {
        command.env("LEAF_SIM_SCRCPY_TURN_SCREEN_OFF", "1");
    }
    if let Some(secs) = screen_off_timeout {
        command.env(
            "LEAF_SIM_SCRCPY_SCREEN_OFF_TIMEOUT",
            (secs * 1000).to_string(),
        );
    }
    if power_off_on_close {
        command.env("LEAF_SIM_SCRCPY_POWER_OFF_ON_CLOSE", "1");
    }
    if !scrcpy_args.is_empty() {
        command.env("LEAF_SIM_SCRCPY_ARGS", scrcpy_args.join("\n"));
    }
    match model {
        Some(model) => command.env("LEAF_SIM_MODEL", model),
        None => command.env("LEAF_SIM_FLAT", "1"),
    };
    // Hold the Android boot guard until the pane exits.
    let android_boot = if androidsim::parse_id(&device.udid).is_some() {
        let boot = androidsim::Boot::open(&device.udid, &socket_dir()?)?;
        command
            .env("LEAF_SIM_ADB", &boot.target.adb)
            .env("LEAF_SIM_ANDROID_SERIAL", &boot.target.serial)
            .env(
                "LEAF_SIM_LEAF_EXE",
                crate::executable().map_err(|e| e.to_string())?,
            );
        Some(boot)
    } else {
        command.env("LEAF_DEVELOPER_DIR", developer_dir()?);
        None
    };
    if device.body == Body::Duo {
        command.env("LEAF_SIM_DUO", "1");
    } else {
        command.env_remove("LEAF_SIM_DUO");
    }
    if device.body == Body::IPad {
        command.env("LEAF_SIM_TABLET", "1");
    } else {
        command.env_remove("LEAF_SIM_TABLET");
    }
    if !overlay {
        let title = format!("leaf sim · {}", device.name)
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>();
        let log = crate::browserlog::BrowserLog::from_variable("LEAF_SIM_LOG");
        command
            .env("LEAF_SIM_SURFACE", "terminal")
            .stderr(log.helper_stderr().map_or_else(Stdio::null, Stdio::from));
        return crate::browserview::run_helper(
            command,
            &title,
            crate::browserview::Pane::Simulator,
            std::sync::Arc::new(move |line| serde_json::to_string(&answer(&device, line)).ok()),
            |pid| android_boot.as_ref().map_or(Ok(()), |boot| boot.guard(pid)),
            &log,
        )
        .map_err(|e| match e {
            crate::browserview::ViewFailed::NoGraphics => KITTY_REQUIRED.into(),
            other => other.to_string(),
        });
    }
    command.env_remove("LEAF_SIM_SURFACE");
    let mut child = command.spawn().map_err(|e| {
        format!(
            "couldn't start the simulator pane at {} ({e}).",
            executable.display()
        )
    })?;
    if let Some(boot) = &android_boot {
        // Rex may kill this process with the pane, so a guardian outside it
        // shuts the emulator down once the helper exits.
        if let Err(error) = boot.guard(child.id()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    }
    if let (Some(mut to_helper), Some(from_helper)) = (child.stdin.take(), child.stdout.take()) {
        for line in BufReader::new(from_helper).lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let reply = answer(&device, &line);
            let written = serde_json::to_string(&reply)
                .map_err(std::io::Error::other)
                .and_then(|text| writeln!(to_helper, "{text}"))
                .and_then(|()| to_helper.flush());
            // The helper is gone; its exit status says why below.
            if written.is_err() {
                break;
            }
        }
    }
    match child.wait() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "the simulator pane stopped unexpectedly ({status})."
        )),
        Err(error) => Err(format!("lost track of the simulator pane ({error}).")),
    }
}

fn print_value(value: &serde_json::Value) {
    match value {
        serde_json::Value::Object(map) if map.is_empty() => {}
        serde_json::Value::Null => {}
        other => println!("{other}"),
    }
}

fn command(args: &[String]) -> Result<(), SimError> {
    let (named, args) = take_device(args)?;
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["list"] | [] => {
            let listed = devices()?;
            if listed.is_empty() {
                return Err(SimError::Message(NONE_INSTALLED.into()));
            }
            for device in listed {
                let state = if device.booted() { "  booted" } else { "" };
                println!(
                    "{}  {} ({}){state}",
                    device.udid, device.name, device.runtime
                );
            }
            Ok(())
        }
        ["list", "--json"] => {
            let json = serde_json::to_string(&devices()?).map_err(|e| e.to_string())?;
            println!("{json}");
            Ok(())
        }
        // Rows for Rex's palette.
        ["--list"] => {
            let rows = crate::palette::simulators(&devices()?);
            let json = serde_json::to_string(&rows).map_err(|e| e.to_string())?;
            println!("{json}");
            Ok(())
        }
        ["help"] | ["--help"] | ["-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["install", options @ ..] => {
            let (platform, yes) = install_options(options)?;
            Ok(crate::simmodels::install(platform, yes).map_err(String::from)?)
        }
        #[cfg(target_os = "macos")]
        ["--android-frames", udid] => match androidsim::parse_id(udid) {
            Some(androidsim::DeviceId::Emulator(avd)) => Ok(crate::androidgrpc::frames(avd)?),
            Some(androidsim::DeviceId::Adb(_)) => Err(SimError::Message(
                "no gRPC frame stream for non-emulator ADB devices".into(),
            )),
            None => Err(SimError::Usage),
        },
        ["--android-guard", udid, serial, pid] => {
            let avd = androidsim::name(udid).ok_or(SimError::Usage)?;
            let pid = pid.parse().map_err(|_| SimError::Usage)?;
            androidsim::guard(avd, serial, pid, &socket_dir()?);
            Ok(())
        }
        ["--android-drive", udid] if androidsim::parse_id(udid).is_some() => {
            let reply = match androidsim::pane_drive(udid) {
                Ok(value) => serde_json::json!({ "ok": value }),
                Err(message) => serde_json::json!({ "failed": { "message": message } }),
            };
            println!("{reply}");
            Ok(())
        }
        ["open", rest @ ..] => {
            let (options, udid) = open_args(rest)?;
            let rex_overlay = open_target(options.overlay)?;
            let sim_cfg = crate::config::load_for(crate::Feature::Sim)
                .map_err(|error| error.to_string())?
                .simulator;
            let udid = match udid {
                Some(udid) => udid.to_owned(),
                None => {
                    choose_device(&open_choices()?, std::io::stdin().lock(), std::io::stderr())?
                }
            };
            Ok(open(&udid, options, sim_cfg, rex_overlay)?)
        }
        // Unpack the helper and print where, so a release can prove the
        // pane it ships runs, outside Rex.
        ["--check"] => {
            println!("{}", helper()?.display());
            Ok(())
        }
        ["info"] => {
            let udid = pick_device(named)?;
            let mut info = drive(&udid, &serde_json::json!({ "info": {} }))?;
            // Run headless, the helper doesn't know the device's name.
            if info.get("name").and_then(|n| n.as_str()) == Some("")
                && let Some(device) = devices()?.into_iter().find(|d| d.udid == udid)
            {
                info["name"] = device.name.into();
                info["runtime"] = device.runtime.into();
            }
            print_value(&info);
            Ok(())
        }
        ["snapshot", flags @ ..] => {
            let (mut detail, mut diff) = (Detail::Full, false);
            for flag in flags {
                match *flag {
                    "-i" | "--interactive" => detail = Detail::Interactive,
                    "--diff" | "-d" => diff = true,
                    _ => return Err(SimError::Usage),
                }
            }
            let udid = pick_device(named)?;
            let _held = lock_snapshots(&udid)?;
            let before = last_snapshot(&udid);
            // Right after an action the screen may not have started to
            // change (going home takes about a second), so a still screen
            // that matches the last snapshot isn't trusted until then.
            let mut snapshot = tree(&udid, 2.0)?.snapshot(&before, detail);
            while snapshot.screen == before.screen
                && since_action(&udid).is_some_and(|since| since < ACTION_GRACE)
            {
                std::thread::sleep(Duration::from_millis(150));
                snapshot = tree(&udid, 2.0)?.snapshot(&before, detail);
            }
            save_snapshot(&udid, &snapshot)?;
            if diff && !before.text.is_empty() {
                print!("{}", snapshot.diff(&before));
            } else {
                print!("{}", snapshot.text);
            }
            Ok(())
        }
        ["screenshot"] | ["screenshot", _] => {
            let udid = pick_device(named)?;
            let path = screenshot(&udid, words.get(1).copied())?;
            println!("{}", path.display());
            Ok(())
        }
        ["tap", target] => {
            let number = parse_ref(target).ok_or(SimError::Usage)?;
            let udid = pick_device(named)?;
            Ok(tap_ref(&udid, number)?)
        }
        ["tap", x, y] => {
            let udid = pick_device(named)?;
            let at = [number(x)?, number(y)?];
            drive(&udid, &serde_json::json!({ "tap": { "at": at } }))?;
            Ok(())
        }
        ["swipe", x1, y1, x2, y2, rest @ ..] if rest.len() <= 1 => {
            let udid = pick_device(named)?;
            let duration = rest.first().map(|s| number(s)).transpose()?.unwrap_or(0.3);
            let request = serde_json::json!({ "swipe": {
                "from": [number(x1)?, number(y1)?],
                "to": [number(x2)?, number(y2)?],
                "duration": duration,
            }});
            drive(&udid, &request)?;
            Ok(())
        }
        ["scroll", direction, rest @ ..] if rest.len() <= 1 => {
            let udid = pick_device(named)?;
            let (area, size) = match rest.first() {
                Some(target) => {
                    let number = parse_ref(target).ok_or(SimError::Usage)?;
                    let (element, tree) = locate(&udid, number)?;
                    // Only the part on screen: a swipe off it is refused.
                    let area = element.visible_frame(tree.width, tree.height);
                    (area, [tree.width, tree.height])
                }
                None => {
                    let info = drive(&udid, &serde_json::json!({ "info": {} }))?;
                    let size = |key: &str| info.get(key).and_then(|v| v.as_i64()).unwrap_or(0);
                    let (width, height) = (size("width"), size("height"));
                    ([0, 0, width, height], [width, height])
                }
            };
            let (from, to) = scroll_swipe(direction, area).ok_or(SimError::Usage)?;
            let request = serde_json::json!({ "swipe": {
                "from": from, "to": to, "duration": 0.4, "size": size,
            }});
            drive(&udid, &request)?;
            Ok(())
        }
        ["type", target, text @ ..] if !text.is_empty() && parse_ref(target).is_some() => {
            let number = parse_ref(target).ok_or(SimError::Usage)?;
            let udid = pick_device(named)?;
            tap_ref(&udid, number)?;
            // The keyboard takes a moment to come up.
            std::thread::sleep(Duration::from_millis(300));
            drive(
                &udid,
                &serde_json::json!({ "type": { "text": text.join(" ") } }),
            )?;
            Ok(())
        }
        ["type", text @ ..] if !text.is_empty() => {
            let udid = pick_device(named)?;
            drive(
                &udid,
                &serde_json::json!({ "type": { "text": text.join(" ") } }),
            )?;
            Ok(())
        }
        ["fill", target, text @ ..] => {
            let number = parse_ref(target).ok_or(SimError::Usage)?;
            // Checked before the field is cleared, so a text that can't be
            // typed leaves what was there.
            let udid = pick_device(named)?;
            let text = text.join(" ");
            let skipped = if androidsim::parse_id(&udid).is_some() {
                androidsim::validate_text(&text)?;
                Vec::new()
            } else {
                untypeable(&text)
            };
            if !skipped.is_empty() {
                return Err(SimError::Message(format!(
                    "leaf types on a US keyboard, which has no {}; the field wasn't touched. Paste such text with `xcrun simctl pbcopy <udid>` and a long-press Paste.",
                    skipped.iter().collect::<String>()
                )));
            }
            tap_ref(&udid, number)?;
            std::thread::sleep(Duration::from_millis(300));
            for key in ["cmd+a", "backspace"] {
                drive(&udid, &serde_json::json!({ "key": { "name": key } }))?;
            }
            if !text.is_empty() {
                drive(&udid, &serde_json::json!({ "type": { "text": text } }))?;
            }
            Ok(())
        }
        ["key", name] => {
            let udid = pick_device(named)?;
            drive(&udid, &serde_json::json!({ "key": { "name": name } }))?;
            Ok(())
        }
        ["button", name] => {
            let udid = pick_device(named)?;
            drive(&udid, &serde_json::json!({ "button": { "name": name } }))?;
            Ok(())
        }
        ["wait", text, rest @ ..] if rest.len() <= 1 => {
            let seconds = rest.first().map(|s| number(s)).transpose()?.unwrap_or(10.0);
            let udid = pick_device(named)?;
            // A timeout too long for a Duration is a typo, not a wish.
            let timeout =
                Duration::try_from_secs_f64(seconds.max(0.0)).map_err(|_| SimError::Usage)?;
            let deadline = std::time::Instant::now() + timeout;
            loop {
                let screen = tree(&udid, 0.0)?;
                {
                    let _held = lock_snapshots(&udid)?;
                    let before = last_snapshot(&udid);
                    let snapshot = screen.snapshot(&before, Detail::Full);
                    // Labels and values in full, not as shortened for display.
                    let found = screen.matching(&snapshot, text);
                    if !found.is_empty() {
                        save_snapshot(&udid, &snapshot)?;
                        for line in found {
                            println!("{line}");
                        }
                        return Ok(());
                    }
                }
                if std::time::Instant::now() >= deadline {
                    return Err(SimError::Message(format!(
                        "Nothing on the screen showed \"{text}\" within {seconds} s. Run `leaf sim snapshot` to see what's there."
                    )));
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        ["apps"] => {
            let udid = pick_device(named)?;
            for app in apps(&udid)? {
                let mark = if app.user {
                    ""
                } else if androidsim::parse_id(&udid).is_some() {
                    "  (Android)"
                } else {
                    "  (iOS)"
                };
                println!("{}  {}{mark}", app.name, app.bundle);
            }
            Ok(())
        }
        ["open-url", url] => {
            let udid = pick_device(named)?;
            if androidsim::parse_id(&udid).is_some() {
                android_target(&udid)?.open_url(url)?;
            } else {
                simctl(&["openurl", &udid, url])?;
            }
            acted(&udid);
            Ok(())
        }
        ["launch", name @ ..] if !name.is_empty() => {
            let udid = pick_device(named)?;
            let installed = apps(&udid)?;
            let bundle = bundle_for(&name.join(" "), &installed)?;
            if androidsim::parse_id(&udid).is_some() {
                android_target(&udid)?.launch(&bundle)?;
                acted(&udid);
                return Ok(());
            }
            simctl(&["launch", &udid, &bundle])?;
            acted(&udid);
            // simctl returns once the app runs; wait until it's in front, so
            // the next snapshot shows it. Its accessibility name is usually
            // its display name.
            let Some(app) = installed.iter().find(|app| app.bundle == bundle) else {
                return Ok(());
            };
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            // The app has started either way, so a screen that can't be read
            // while it changes is retried, and never fails the launch.
            let mut unread = None;
            while std::time::Instant::now() < deadline {
                match tree(&udid, 0.0) {
                    Ok(front)
                        if front
                            .app_name()
                            .is_some_and(|name| name.eq_ignore_ascii_case(&app.name)) =>
                    {
                        return Ok(());
                    }
                    Ok(_) => unread = None,
                    Err(why) => unread = Some(why),
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            match unread {
                Some(why) => eprintln!(
                    "leaf: {} launched, but leaf couldn't read the screen to check it's in front ({why}). Run `leaf sim snapshot` to see.",
                    app.name
                ),
                // simctl sometimes starts an app it just terminated in the background.
                None => eprintln!(
                    "leaf: {} is running but didn't come to the front within 3 s. Run `leaf sim snapshot` to check; if it's not there, tap its icon on the home screen.",
                    app.name
                ),
            }
            Ok(())
        }
        _ => Err(SimError::Usage),
    }
}

pub fn run(args: &[String]) -> ExitCode {
    if !cfg!(target_os = "macos") {
        eprintln!("leaf: Leaf’s simulator pane runs on macOS only.");
        return ExitCode::FAILURE;
    }
    if let Some(version) = macos_version()
        && version < (13, 0)
    {
        eprintln!(
            "leaf: the simulator pane needs macOS 13 or later; this Mac runs {}.{}. Everything else in leaf works here.",
            version.0, version.1
        );
        return ExitCode::FAILURE;
    }
    match command(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(SimError::Usage) => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Err(SimError::Message(message)) => {
            eprintln!("leaf: {message}");
            ExitCode::FAILURE
        }
    }
}

fn install_options(options: &[&str]) -> Result<(Option<Platform>, bool), SimError> {
    let mut platform = None;
    let mut yes = false;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match *option {
            "--yes" | "-y" => yes = true,
            "--platform" => {
                platform = Some(
                    Platform::parse(options.next().ok_or(SimError::Usage)?)
                        .ok_or(SimError::Usage)?,
                );
            }
            _ => return Err(SimError::Usage),
        }
    }
    Ok((platform, yes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn long_adb_ids_use_short_socket_names_and_keep_their_device_identity() {
        use std::os::unix::net::UnixListener;

        let serial = format!("adb-{}.example:5555", "test".repeat(35));
        let key = device_file_key(&serial);
        let other = format!("{serial}1");
        assert_ne!(key, device_file_key(&other));
        assert!(format!("/Users/alice/Library/Caches/leaf/sim/{key}.sock").len() < 104);

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join(format!("{key}.sock"));
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            use std::io::BufRead;

            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            std::io::BufReader::new(&mut stream)
                .read_line(&mut request)
                .unwrap();
            assert_eq!(request, "{\"identify\":true}\n");
            writeln!(stream, "{}", serde_json::json!({ "ok": serial })).unwrap();
            serial
        });
        let found = pane_device(&path).unwrap();
        assert_eq!(found, server.join().unwrap());
    }

    #[test]
    fn install_accepts_an_explicit_platform_or_keeps_the_default() {
        assert_eq!(install_options(&[]).ok(), Some((None, false)));
        assert_eq!(install_options(&["--yes"]).ok(), Some((None, true)));
        assert_eq!(
            install_options(&["--platform", "android", "-y"]).ok(),
            Some((Some(Platform::Android), true))
        );
        assert!(matches!(
            install_options(&["--platform", "windows"]),
            Err(SimError::Usage)
        ));
        assert!(matches!(
            install_options(&["--platform"]),
            Err(SimError::Usage)
        ));
    }

    const LISTING: &str = r#"{"devices": {
        "com.apple.CoreSimulator.SimRuntime.iOS-18-6": [
            {"udid": "A1", "name": "iPhone 16", "state": "Shutdown", "isAvailable": true,
             "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-16"},
            {"udid": "P1", "name": "iPhone 17 Pro Max", "state": "Shutdown", "isAvailable": true,
             "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max"}
        ],
        "com.apple.CoreSimulator.SimRuntime.iOS-26-1": [
            {"udid": "B2", "name": "iPhone 17 Pro", "state": "Shutdown", "isAvailable": true,
             "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro"},
            {"udid": "C3", "name": "iPad Air 11-inch (M3)", "state": "Shutdown", "isAvailable": true,
             "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPad-Air-11-inch-M3"},
            {"udid": "M1", "name": "iPhone 18 Pro Max", "state": "Booted", "isAvailable": true,
             "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-18-Pro-Max"},
            {"udid": "D4", "name": "iPhone Air", "state": "Booted", "isAvailable": true,
             "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-Air"},
            {"udid": "E5", "name": "iPhone 17", "state": "Shutdown", "isAvailable": false,
             "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-17"},
            {"udid": "N1", "name": "iPhone 18 Pro", "state": "Shutdown", "isAvailable": true,
             "deviceTypeIdentifier": ""}
        ],
        "com.apple.CoreSimulator.SimRuntime.iOS-27-2": [
            {"udid": "U1", "name": "iPhone Duo", "state": "Shutdown", "isAvailable": true,
             "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo"}
        ],
        "com.apple.CoreSimulator.SimRuntime.watchOS-26-0": [
            {"udid": "F6", "name": "Apple Watch Ultra 3", "state": "Shutdown", "isAvailable": true,
             "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.Apple-Watch-Ultra-3"}
        ]
    }}"#;

    #[test]
    fn lists_booted_then_iphones_by_newest_then_ipads() {
        let devices = parse_devices(LISTING).expect("parses");
        let names: Vec<(&str, &str)> = devices
            .iter()
            .map(|d| (d.name.as_str(), d.runtime.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("iPhone 18 Pro Max", "iOS 26.1"),
                ("iPhone Duo", "iOS 27.2"),
                ("iPhone 17 Pro Max", "iOS 18.6"),
                ("iPad Air 11-inch (M3)", "iOS 26.1"),
            ]
        );
        assert!(devices[0].booted());
    }

    #[test]
    fn an_empty_listing_has_no_devices() {
        assert_eq!(parse_devices(r#"{"devices": {}}"#), Ok(Vec::new()));
        assert!(parse_devices("not json").is_err());
    }

    #[test]
    fn runtimes_parse() {
        assert_eq!(
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-26-1"),
            Some(("iOS", vec![26, 1]))
        );
        assert_eq!(
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4"),
            Some(("iOS", vec![27, 2]))
        );
        assert_eq!(runtime("com.apple.CoreSimulator.SimRuntime.odd-x"), None);
    }

    #[test]
    fn the_iphone_duo_on_its_own_runtime_is_listed_once() {
        let listing = r#"{"devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-27-2": [
                {"udid": "A1", "name": "iPhone 18 Pro Max", "state": "Shutdown", "isAvailable": true,
                 "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-18-Pro-Max"}
            ],
            "com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4": [
                {"udid": "B2", "name": "iPhone Duo", "state": "Shutdown", "isAvailable": true,
                 "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo"}
            ]
        }}"#;
        let devices = parse_devices(listing).expect("parses");
        let rows: Vec<(&str, &str, bool)> = devices
            .iter()
            .map(|d| (d.name.as_str(), d.runtime.as_str(), d.body == Body::Duo))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("iPhone 18 Pro Max", "iOS 27.2", false),
                ("iPhone Duo", "iOS 27.2", true),
            ]
        );
        let ids: Vec<String> = crate::palette::simulators(&devices)
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(ids, ["A1", "B2"]);
    }

    #[test]
    fn each_device_type_gets_its_body() {
        let body = |name: &str| {
            Body::for_device_type(&format!("com.apple.CoreSimulator.SimDeviceType.{name}"))
        };
        assert_eq!(body("iPhone-Duo"), Some(Body::Duo));
        assert_eq!(body("iPhone-18-Pro-Max"), Some(Body::ProMax18));
        assert_eq!(body("iPhone-17-Pro-Max"), Some(Body::ProMax17));
        // Xcode has spelled iPad identifiers several ways.
        assert_eq!(body("iPad-Pro-13-inch-M5-12GB"), Some(Body::IPad));
        assert_eq!(body("iPad--9th-generation-"), Some(Body::IPad));
        assert_eq!(body("iPad-Pro"), Some(Body::IPad));
        assert_eq!(body("iPhone-18-Pro"), None);
        assert_eq!(body("iPhone-17-Pro"), None);
        assert_eq!(body("iPhone-Air"), None);
        assert_eq!(body("iPhone-16"), None);
        assert_eq!(body("iPhone-16-Plus"), None);
        assert_eq!(Body::for_device_type(""), None);
        assert_eq!(Body::for_name("iPhone Duo"), Some(Body::Duo));
        assert_eq!(Body::for_name("iPhone 18 Pro"), None);
        assert_eq!(Body::for_name("iPhone 17 Pro Max"), Some(Body::ProMax17));
        assert_eq!(Body::for_name("iPad (A16)"), Some(Body::IPad));
        assert_eq!(Body::IPad.model(), "ipad-pro.usdz");
        // Each device's model is one `leaf sim install` downloads.
        for (body, platform) in [
            (Body::Duo, Platform::Ios),
            (Body::ProMax18, Platform::Ios),
            (Body::ProMax17, Platform::Ios),
            (Body::IPad, Platform::Ios),
            (Body::Galaxy, Platform::Android),
        ] {
            assert!(
                platform
                    .models()
                    .iter()
                    .any(|model| model.file == body.model()),
                "{body:?}'s {:?} is missing from the {platform:?} install",
                body.model()
            );
        }
    }

    #[test]
    fn device_flag_comes_out_anywhere() {
        let args: Vec<String> = ["tap", "--device", "B2", "10", "20"]
            .map(String::from)
            .to_vec();
        let (device, rest) = take_device(&args).expect("parses");
        assert_eq!(device.as_deref(), Some("B2"));
        assert_eq!(rest, vec!["tap", "10", "20"]);
        let (device, _) = take_device(&["--device=C3".to_owned()]).expect("parses");
        assert_eq!(device.as_deref(), Some("C3"));
        assert_eq!(take_device(&["--device".to_owned()]), Err(SimError::Usage));
    }

    #[test]
    fn a_double_dash_ends_the_options() {
        let args: Vec<String> = ["--device", "B2", "type", "--", "--device", "C3"]
            .map(String::from)
            .to_vec();
        let (device, rest) = take_device(&args).expect("parses");
        assert_eq!(device.as_deref(), Some("B2"));
        assert_eq!(rest, vec!["type", "--device", "C3"]);
    }

    #[test]
    fn only_us_keyboard_characters_can_be_typed() {
        assert!(untypeable("Hello, world! ~`|\\\"{}\n\t").is_empty());
        assert_eq!(untypeable("café naïve"), vec!['é', 'ï']);
    }

    #[test]
    fn numbers_must_be_finite() {
        assert_eq!(number("12.5"), Ok(12.5));
        assert_eq!(number("NaN"), Err(SimError::Usage));
        assert_eq!(number("x"), Err(SimError::Usage));
    }

    fn device() -> Device {
        Device {
            udid: "B2".into(),
            name: "iPhone 17 Pro".into(),
            runtime: "iOS 26.1".into(),
            state: "Booted".into(),
            body: Body::ProMax17,
            version: vec![26, 1],
        }
    }

    #[test]
    fn open_target_skips_rex_in_terminal_mode_and_requires_it_for_overlay() {
        let unexpected = || -> Result<String, String> { panic!("Rex should not be queried") };
        let unexpected_program =
            || -> Result<PathBuf, String> { panic!("Rex should not be queried") };

        assert_eq!(
            open_target_with(false, true, || None, unexpected, unexpected_program),
            Ok(None)
        );
        assert_eq!(
            open_target_with(false, false, || None, unexpected, unexpected_program),
            Err(KITTY_REQUIRED.into())
        );
        assert_eq!(
            open_target_with(true, true, || None, unexpected, unexpected_program),
            Err(OVERLAY_REX_REQUIRED.into())
        );
        assert_eq!(
            open_target_with(
                true,
                false,
                || Some("block:1".into()),
                || Ok("session:1".into()),
                || Ok(PathBuf::from("/usr/local/bin/rex")),
            ),
            Ok(Some(OverlayHost {
                session: "session:1".into(),
                block: "block:1".into(),
                rex: PathBuf::from("/usr/local/bin/rex"),
            }))
        );
    }

    #[test]
    fn open_takes_at_most_one_device_and_one_overlay_in_any_order() {
        let plain = OpenOptions::default();
        let overlay = OpenOptions {
            overlay: true,
            ..OpenOptions::default()
        };
        assert_eq!(open_args(&["ABC"]).ok(), Some((plain.clone(), Some("ABC"))));
        assert_eq!(open_args(&[]).ok(), Some((plain.clone(), None)));
        assert_eq!(
            open_args(&["--overlay", "ABC"]).ok(),
            Some((overlay.clone(), Some("ABC")))
        );
        assert_eq!(
            open_args(&["ABC", "--overlay"]).ok(),
            Some((overlay.clone(), Some("ABC")))
        );
        assert_eq!(open_args(&["--overlay"]).ok(), Some((overlay, None)));
        assert_eq!(
            open_args(&["ABC", "--flat"]).ok(),
            Some((
                OpenOptions {
                    flat: true,
                    ..OpenOptions::default()
                },
                Some("ABC")
            ))
        );
        assert_eq!(
            open_args(&[
                "--stay-awake",
                "--turn-screen-off",
                "--screen-off-timeout",
                "600",
                "--power-off-on-close",
                "--scrcpy-arg",
                "show_touches=true",
                "adb-123",
            ])
            .ok(),
            Some((
                OpenOptions {
                    overlay: false,
                    stay_awake: true,
                    turn_screen_off: true,
                    screen_off_timeout: Some(600),
                    power_off_on_close: true,
                    flat: false,
                    scrcpy_args: vec!["show_touches=true".into()],
                },
                Some("adb-123")
            ))
        );
        assert_eq!(
            open_args(&[
                "-w",
                "-S",
                "--screen-off-timeout=120",
                "--scrcpy-arg=max_fps=30"
            ])
            .ok(),
            Some((
                OpenOptions {
                    overlay: false,
                    stay_awake: true,
                    turn_screen_off: true,
                    screen_off_timeout: Some(120),
                    power_off_on_close: false,
                    flat: false,
                    scrcpy_args: vec!["max_fps=30".into()],
                },
                None
            ))
        );
        for bad in [
            &["--overlay", "--overlay", "ABC"][..],
            &["--2d", "--flat", "ABC"],
            &["ABC", "DEF"],
            &["--surface", "ABC"],
            &["--screen-off-timeout", "abc"],
        ] {
            assert_eq!(open_args(bad), Err(SimError::Usage), "{bad:?}");
        }
        assert!(matches!(
            open_args(&["--scrcpy-arg", "bad;rm"]),
            Err(SimError::Message(_))
        ));
    }

    #[test]
    fn open_with_no_device_takes_the_only_one_and_asks_which_when_there_are_several() {
        let phone = |udid: &str, name: &str, state: &str| Device {
            udid: udid.into(),
            name: name.into(),
            state: state.into(),
            ..device()
        };
        let phones = [
            phone("A1", "iPhone 18 Pro Max", "Shutdown"),
            phone("B2", "iPhone 17 Pro Max", "Booted"),
        ];
        let ask = |devices: &[Device], answer: &str| {
            let mut shown = Vec::new();
            let chosen = choose_device(devices, answer.as_bytes(), &mut shown);
            (chosen, String::from_utf8(shown).unwrap())
        };
        assert_eq!(ask(&phones[..1], "").0, Ok("A1".into()));
        let (chosen, shown) = ask(&phones, "2\n");
        assert_eq!(chosen, Ok("B2".into()));
        assert!(shown.contains("1) iPhone 18 Pro Max (iOS 26.1)"));
        assert!(shown.contains("2) iPhone 17 Pro Max (iOS 26.1, running)"));
        for bad in ["", "0", "3", "two"] {
            let (chosen, _) = ask(&phones, bad);
            assert!(
                chosen.is_err_and(|e| e.contains("isn't one of the numbers")),
                "{bad:?}"
            );
        }
        assert!(ask(&[], "").0.is_err());
    }

    #[test]
    fn apps_list_installed_ones_first_by_name() {
        let json = r#"{
            "com.apple.Preferences": {"CFBundleDisplayName": "Settings", "ApplicationType": "System"},
            "com.example.Notes": {"CFBundleName": "Notes Pro", "ApplicationType": "User"},
            "com.apple.mobilesafari": {"CFBundleDisplayName": "Safari", "ApplicationType": "System"},
            "com.apple.bare": {}
        }"#;
        let apps = parse_apps(json).expect("parses");
        let names: Vec<&str> = apps.iter().map(|app| app.name.as_str()).collect();
        assert_eq!(names, ["Notes Pro", "com.apple.bare", "Safari", "Settings"]);
        assert!(apps[0].user);
    }

    #[test]
    fn apps_are_found_by_bundle_name_or_unique_start() {
        let app = |name: &str, bundle: &str| App {
            name: name.into(),
            bundle: bundle.into(),
            user: false,
        };
        let apps = [
            app("Settings", "com.apple.Preferences"),
            app("Safari", "com.apple.mobilesafari"),
            app("Shortcuts", "com.apple.shortcuts"),
        ];
        assert_eq!(
            bundle_for("settings", &apps).as_deref(),
            Ok("com.apple.Preferences")
        );
        assert_eq!(
            bundle_for("Saf", &apps).as_deref(),
            Ok("com.apple.mobilesafari")
        );
        assert_eq!(
            bundle_for("com.apple.shortcuts", &apps).as_deref(),
            Ok("com.apple.shortcuts")
        );
        let many = bundle_for("S", &apps).expect_err("ambiguous");
        assert!(many.contains("Settings (com.apple.Preferences)"));
        assert!(bundle_for("Maps", &apps).is_err());
    }

    #[test]
    fn scrolling_down_swipes_up_inside_the_area() {
        let area = [0, 100, 1000, 1000];
        assert_eq!(scroll_swipe("down", area), Some(([500, 800], [500, 400])));
        assert_eq!(scroll_swipe("up", area), Some(([500, 400], [500, 800])));
        assert_eq!(scroll_swipe("right", area), Some(([700, 600], [300, 600])));
        assert_eq!(scroll_swipe("sideways", area), None);
    }

    #[test]
    fn prompt_names_the_shot_region_and_controls() {
        let ask = Ask {
            question: "Why is this button grey?".into(),
            region: Some([10, 20, 300, 80]),
        };
        let shot = Shot::Saved {
            path: PathBuf::from("/tmp/shot.png"),
            size: Some((1206, 2622)),
        };
        let ios_prompt = prompt(&device(), &shot, &ask);
        assert!(ios_prompt.starts_with(
            "From the iOS Simulator open in leaf: iPhone 17 Pro (iOS 26.1), device B2."
        ));
        assert!(ios_prompt.contains("/tmp/shot.png (1206×2622 pixels)"));
        assert!(ios_prompt.contains("x 10, y 20, 300 wide and 80 tall"));
        assert!(ios_prompt.contains("`leaf sim tap X Y`"));
        assert!(ios_prompt.contains("--device B2"));
        assert!(ios_prompt.ends_with("\n\nWhy is this button grey?\n"));

        let android = Device {
            name: "Pixel_8".into(),
            udid: "android-Pixel_8".into(),
            runtime: "Android 15".into(),
            body: Body::Galaxy,
            ..device()
        };
        let android_prompt = prompt(&android, &shot, &ask);
        assert!(android_prompt.starts_with(
            "From the Android Emulator open in leaf: Pixel_8 (Android 15), device android-Pixel_8."
        ));
        assert!(android_prompt.contains("--device android-Pixel_8"));
    }

    #[test]
    fn prompt_without_a_shot_or_question_still_asks() {
        let ask = Ask {
            question: "  ".into(),
            region: Some([1, 2, 3, 4]),
        };
        let shot = Shot::Missing {
            why: "simctl failed".into(),
        };
        let prompt = prompt(&device(), &shot, &ask);
        assert!(prompt.contains("couldn't save a screenshot (simctl failed)"));
        assert!(!prompt.contains("marked"), "no region without a picture");
        assert!(
            prompt
                .ends_with("Explain what's on this screen and where it comes from in the code.\n")
        );
    }

    #[test]
    fn requests_and_replies_match_the_helper() {
        let Ok(Request::Ask(ask)) =
            serde_json::from_str::<Request>(r#"{"ask":{"question":"q","region":[1,2,3,4]}}"#)
        else {
            panic!("an ask parses");
        };
        assert_eq!(ask.region, Some([1, 2, 3, 4]));
        let Ok(Request::Ask(whole)) =
            serde_json::from_str::<Request>(r#"{"ask":{"question":"q"}}"#)
        else {
            panic!("an ask without a region parses");
        };
        assert_eq!(whole.region, None);
        assert!(matches!(
            serde_json::from_str::<Request>(r#"{"agent":{}}"#),
            Ok(Request::Agent {})
        ));
        let sent = serde_json::to_string(&Reply::Sent {
            agent: "claude".into(),
        })
        .expect("serializes");
        assert_eq!(sent, r#"{"sent":{"agent":"claude"}}"#);
    }

    #[test]
    fn pane_answers_parse() {
        assert_eq!(
            serde_json::from_str::<Answer>(r#"{"ok":{}}"#).ok(),
            Some(Answer::Ok(serde_json::json!({})))
        );
        assert_eq!(
            serde_json::from_str::<Answer>(r#"{"failed":{"message":"no"}}"#).ok(),
            Some(Answer::Failed {
                message: "no".into()
            })
        );
    }

    #[test]
    fn png_size_reads_the_header() {
        let dir = std::env::temp_dir().join(format!("leaf-sim-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("a.png");
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend_from_slice(&1206u32.to_be_bytes());
        bytes.extend_from_slice(&2622u32.to_be_bytes());
        std::fs::write(&path, &bytes).expect("write");
        assert_eq!(png_size(&path), Some((1206, 2622)));
        std::fs::write(&path, b"not a png at all, no sir").expect("write");
        assert_eq!(png_size(&path), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
