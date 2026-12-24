#![cfg(unix)]
//! The Rex loader that follows leaf across mise upgrades.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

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
fn a_mise_upgrade_moves_an_existing_palette_even_when_the_plugin_has_not_changed() {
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
