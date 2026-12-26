#![cfg(unix)]
//! Installing and updating Leaf's Rex plugin.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

static COPY_AND_SPAWN: Mutex<()> = Mutex::new(());

fn run(home: &Path, bin: &Path, args: &[&str]) {
    let output = Command::new(bin)
        .env_clear()
        .env("HOME", home)
        .env("LEAF_REX", "/usr/bin/true")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn plugin_only_updates_the_plugin_without_touching_a_read_only_config() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let rex = home.join("rex");
    let config = rex.join("init.lua");
    let target = home.join("declarative-init.lua");
    let plugin = rex.join("plugins/leaf/init.lua");
    let loader = format!("dofile({:?}).setup({{}})\n", plugin.to_str().unwrap());

    fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    fs::write(&plugin, "outdated").unwrap();
    fs::write(&target, &loader).unwrap();
    let mut permissions = fs::metadata(&target).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&target, permissions).unwrap();
    symlink(&target, &config).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_leaf"))
        .env_clear()
        .env("HOME", home)
        .env("REX_CONFIG", &config)
        .env("LEAF_REX", "/usr/bin/false")
        .args(["rex", "install", "--plugin-only"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&plugin).unwrap(),
        include_str!("../lua/leaf/init.lua")
    );
    assert_eq!(fs::read_link(&config).unwrap(), target);
    assert_eq!(fs::read_to_string(&target).unwrap(), loader);
    assert!(fs::metadata(&target).unwrap().permissions().readonly());
}

#[test]
fn a_mise_upgrade_moves_an_existing_palette_even_when_the_plugin_has_not_changed() {
    let _guard = COPY_AND_SPAWN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let tool = home.join(".local/share/mise/installs/github-deepanshu-mishraa-leaf");
    let old = tool.join("0.22.1/leaf");
    let new = tool.join("0.22.2/leaf");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::create_dir_all(new.parent().unwrap()).unwrap();
    fs::write(&old, "").unwrap();
    fs::copy(env!("CARGO_BIN_EXE_leaf"), &new).unwrap();
    symlink("0.22.2", tool.join("global")).unwrap();
    let config = home.join(".config/rex/init.lua");
    let plugin = home.join(".config/rex/plugins/leaf/init.lua");
    run(&home, &new, &["rex", "install"]);
    let installed = fs::read_to_string(&config).unwrap();
    let source = fs::read_to_string(&plugin).unwrap();
    let version = installed
        .lines()
        .find(|s| s.starts_with("-- plugin: "))
        .unwrap();
    let legacy = format!(
        "before = true\n-- >>> leaf >>>\n{version}\ndofile(\"{}\").setup({{ bin = {{ \"{}\" }}, resume = false }})\n-- open: document diff\n-- <<< leaf <<<\nafter = true\n",
        plugin.display(),
        old.display()
    );
    fs::write(&config, &legacy).unwrap();
    run(&home, Path::new(env!("CARGO_BIN_EXE_leaf")), &["version"]);
    assert_eq!(fs::read_to_string(&config).unwrap(), legacy);

    run(&home, &new, &["version"]);
    let updated = fs::read_to_string(&config).unwrap();
    assert!(updated.contains("global/leaf"));
    assert!(!updated.contains(home.to_str().unwrap()));
    assert!(updated.contains("resume = false"));
    assert!(updated.contains("-- open: document diff"));
    assert!(updated.starts_with("before = true\n") && updated.ends_with("after = true\n"));
    assert!(installed.contains("global/leaf"));

    fs::remove_file(old).unwrap();
    fs::write(&plugin, "outdated").unwrap();
    run(&home, &new, &["version"]);
    assert_eq!(fs::read_to_string(&plugin).unwrap(), source);
    assert_eq!(fs::read_to_string(&config).unwrap(), updated);
}

#[test]
fn a_symlinked_home_stays_portable_without_reloading_rex_on_every_start() {
    let _guard = COPY_AND_SPAWN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    let home = real.join("alias");
    symlink(&real, &home).unwrap();
    let tool = real.join(".local/share/mise/installs/github-deepanshu-mishraa-leaf");
    let bin = tool.join("0.22.2/leaf");
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_leaf"), &bin).unwrap();
    run(&home, &bin, &["rex", "install"]);
    let config = home.join(".config/rex/init.lua");
    let installed = fs::read_to_string(&config).unwrap();
    assert_eq!(installed.matches("os.getenv(\"HOME\")").count(), 2);
    assert!(!installed.contains(real.to_str().unwrap()));

    let output = Command::new(&bin)
        .current_dir(&real)
        .env_clear()
        .env("HOME", &home)
        .env("LEAF_REX", "/usr/bin/touch")
        .arg("version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!home.join("config").exists(), "Rex was called on a no-op");

    fs::rename(tool.join("0.22.2"), tool.join("0.22.3")).unwrap();
    let next = tool.join("0.22.3/leaf");
    run(&home, &next, &["version"]);
    let updated = fs::read_to_string(config).unwrap();
    assert_eq!(updated, installed.replace("0.22.2/leaf", "0.22.3/leaf"));
}

#[cfg(target_os = "linux")]
#[test]
fn the_loader_uses_the_absolute_path_when_home_is_not_unicode() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let _guard = COPY_AND_SPAWN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    let home = real.join(OsStr::from_bytes(b"home-\xff"));
    symlink(&real, &home).unwrap();
    let config = real.join("init.lua");
    let output = Command::new(env!("CARGO_BIN_EXE_leaf"))
        .env_clear()
        .env("HOME", home)
        .env("REX_CONFIG", &config)
        .env("LEAF_REX", "/usr/bin/true")
        .args(["rex", "install"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let block = fs::read_to_string(config).unwrap();
    assert!(block.contains(real.join("plugins/leaf/init.lua").to_str().unwrap()));
    assert!(!block.contains("os.getenv(\"HOME\")"));
}
