//! The daemon binary with a cimx layout, mounted for real while the server cannot be reached: a restart answers from
//! the library the last run kept, at once, and the layout's own log lines reach the daemon's stderr.
//!
//! Needs `/dev/fuse` and `fusermount3`, so it is ignored by default: `cargo test -p immich-mount --test daemon --
//! --ignored` (the contract run does, where the runner has FUSE).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the whole test may take before its watchdog detaches the mount and kills the daemon.
const LIMIT: Duration = Duration::from_secs(90);

/// The daemon while it runs: on every way out of the test (a pass, a failed assertion, the watchdog) the mount is
/// detached lazily, which never blocks, and the daemon is killed and reaped.
struct Running {
    daemon: Child,
    mount: PathBuf,
}

impl Drop for Running {
    fn drop(&mut self) {
        detach(&self.mount);
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

fn detach(mount: &Path) {
    let _ = Command::new("fusermount3").arg("-uz").arg(mount).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

const DECLARATION: &str = "[kinds.device]\ntags = [\"laptop\", \"desktop\"]\n[[folders]]\nname = \"screenshots\"\nlevels = [\"device\"]\n[[folders]]\nname = \"photos\"\n";

/// One picture in `screenshots/laptop`, also in the album Trip, as a read of the library keeps it on disk.
const KEPT: &str = r#"{"pictures":{"p1":{"asset":{"id":"p1","original_file_name":"kept.png","local_capture_time":"2026-01-05T10:00:00","captured_at":"2026-01-05T10:00:00Z","uploaded_at":"2026-01-05T10:00:00Z","size":5,"city":null,"country":null},"camera":null,"tags":["screenshots","laptop"]}},"albums":[{"id":"al1","name":"Trip","created_at":"2026-01-05T10:00:00Z","foreign_owner":null,"asset_ids":["p1"]}],"tags":[]}"#;

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

#[test]
#[ignore]
fn a_restart_answers_from_the_kept_library_at_once_and_the_layout_logs_into_the_daemons_log() {
    let fusermount = Command::new("fusermount3").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|status| status.success());
    if !Path::new("/dev/fuse").exists() || !fusermount {
        eprintln!("skipped: no /dev/fuse or fusermount3 here");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let at = |part: &str| root.path().join(part);
    for folder in ["home", "config/immich-mount", "data/immich-mount/cimx/127.0.0.1-9", "cache", "state", "mnt", "run"] {
        std::fs::create_dir_all(at(folder)).unwrap();
    }
    std::fs::write(at("tree.toml"), DECLARATION).unwrap();
    std::fs::write(at("credential"), "api-key\nunused\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(at("credential"), std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(at("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(at("data/immich-mount/cimx/127.0.0.1-9/layout-cache.json"), KEPT).unwrap();
    // Port 9: nothing answers, so every read of the library fails and the kept library is all there is.
    let config = format!(
        "version = 1\n[server]\nurl = \"http://127.0.0.1:9\"\n[mount]\npath = \"{}\"\nat_login = false\n[credential]\nfile = \"{}\"\n[layout]\nfile = \"{}\"\n[crosslink]\nenabled = false\n[updates]\ncheck = false\n[thumbnails]\nsharp = false\n",
        at("mnt").display(),
        at("credential").display(),
        at("tree.toml").display()
    );
    std::fs::write(at("config/immich-mount/config.toml"), config).unwrap();
    let daemon = Command::new(env!("CARGO_BIN_EXE_immich-mount"))
        .arg("daemon")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", at("home"))
        .env("XDG_CONFIG_HOME", at("config"))
        .env("XDG_DATA_HOME", at("data"))
        .env("XDG_STATE_HOME", at("state"))
        .env("XDG_CACHE_HOME", at("cache"))
        .env("XDG_RUNTIME_DIR", at("run"))
        .env("IMMICH_MOUNT_LOG", "info")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(at("daemon.log")).unwrap())
        .spawn()
        .unwrap();
    let pid = daemon.id();
    let mut running = Running { daemon, mount: at("mnt") };
    // A kernel call into a mount whose daemon hangs blocks this thread: the watchdog detaches the mount and kills the
    // daemon, so the call fails and the test ends with the log instead of holding the runner.
    let done = Arc::new(AtomicBool::new(false));
    let (watching, mount) = (done.clone(), at("mnt"));
    std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < LIMIT {
            if watching.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        eprintln!("watchdog: over {LIMIT:?}; detaching the mount and killing the daemon");
        detach(&mount);
        let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
        std::thread::sleep(Duration::from_secs(10));
        if !watching.load(Ordering::SeqCst) {
            eprintln!("watchdog: the test is still stuck; aborting");
            std::process::abort();
        }
    });
    let mounted = Instant::now();
    while names(&at("mnt")).is_empty() {
        let stopped = running.daemon.try_wait().unwrap();
        if stopped.is_some() || mounted.elapsed() > Duration::from_secs(30) {
            done.store(true, Ordering::SeqCst);
            let log = std::fs::read_to_string(at("daemon.log")).unwrap_or_default();
            // A sandbox that forbids the setuid fusermount3 (no new privileges) cannot run this test; say so.
            if log.contains("fusermount3: mount failed: Operation not permitted") {
                eprintln!("skipped: this sandbox may not mount FUSE file systems:\n{log}");
                return;
            }
            panic!("the daemon did not mount ({stopped:?}):\n{log}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // Folders of folders only: a folder of files also seeds their thumbnails, which waits on the server by itself.
    let started = Instant::now();
    let device = names(&at("mnt/screenshots"));
    let in_laptop = names(&at("mnt/screenshots/laptop"));
    let took = started.elapsed();
    let in_album = names(&at("mnt/screenshots/laptop/Trip"));
    drop(running);
    done.store(true, Ordering::SeqCst);
    let log = std::fs::read_to_string(at("daemon.log")).unwrap();

    assert_eq!(device, ["desktop", "laptop"]);
    assert_eq!(in_laptop, ["Trip"], "the album folder the last run kept is there:\n{log}");
    assert_eq!(in_album, ["kept.png"]);
    assert!(took < Duration::from_secs(1), "the kept library answers at once, not after a wait: {took:?}\n{log}");
    assert!(log.lines().any(|line| line == "info the library kept by an earlier run answers until the first read: 1 pictures, 1 albums"), "the layout's info line reaches the daemon's log:\n{log}");
}
