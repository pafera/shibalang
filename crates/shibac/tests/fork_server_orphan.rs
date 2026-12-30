//! A `shibac test` killed mid-run must not leave its fork servers (and the
//! tests they wait for) alive, reparented to init. A server takes its running
//! test down when its parent goes.

use std::fs;
use std::process::Stdio;
use std::time::{Duration, Instant};

const SLEEPS: &str = "fn main() {}\n\n\
    #[test]\nfn sleeps_a() {\n    std::thread::sleep(std::time::Duration::from_secs(600))\n}\n\n\
    #[test]\nfn sleeps_b() {\n    std::thread::sleep(std::time::Duration::from_secs(600))\n}\n";

/// `(pid, ppid)` of every process whose command line holds `needle`.
fn processes_with(needle: &str) -> Vec<(i32, i32)> {
    let output = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,args="])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains(needle) && line.contains("--shiba-fork-server"))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
        })
        .collect()
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Kills what the test recorded, so a failure leaves nothing behind.
struct Cleanup(Vec<i32>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for &pid in &self.0 {
            // SAFETY: the pids are this test's own fork servers and tests.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

#[test]
fn a_killed_shibac_takes_its_fork_servers_and_running_tests_with_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"orphan\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), SLEEPS).expect("main");
    let needle = dir
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .expect("name")
        .to_string();

    let mut shibac = crate::shibac_cmd()
        .current_dir(dir.path())
        .arg("test")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn shibac");
    let mut cleanup = Cleanup(Vec::new());

    // Wait for a server and the test it is running.
    let started = Instant::now();
    let running = loop {
        let found = processes_with(&needle);
        let busy = found
            .iter()
            .any(|&(_, ppid)| found.iter().any(|&(pid, _)| pid == ppid));
        if busy {
            break found;
        }
        assert!(
            started.elapsed() < Duration::from_mins(3),
            "no running test: {found:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    cleanup.0 = running.iter().map(|&(pid, _)| pid).collect();
    assert!(running.len() >= 2, "{running:?}");

    shibac.kill().expect("kill shibac");
    shibac.wait().expect("reap shibac");

    let waited = Instant::now();
    while cleanup.0.iter().any(|&pid| alive(pid)) {
        let left: Vec<i32> = cleanup
            .0
            .iter()
            .copied()
            .filter(|&pid| alive(pid))
            .collect();
        assert!(
            waited.elapsed() < Duration::from_secs(10),
            "fork servers or tests survive their parent: {left:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `SHIBA_TEST_FORK` as given or not: the program a test started goes too.
#[test]
fn a_killed_shibac_takes_the_programs_of_its_tests_with_it() {
    for (at, fork) in [Some("0"), Some("1"), None].into_iter().enumerate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let nap = format!("97{at}.{}", std::process::id());
        fs::write(
            dir.path().join("shiba.toml"),
            "[package]\nname = \"orphan\"\nversion = \"0.1.0\"\n",
        )
        .expect("manifest");
        fs::create_dir_all(dir.path().join("src")).expect("src");
        let source = format!(
            "fn main() {{}}\n\n#[test]\nfn starts() {{\n    let _ = \
             std::process::Command::new(\"sleep\").arg(\"{nap}\").status()\n}}\n"
        );
        fs::write(dir.path().join("src/main.shiba"), source).expect("main");
        let needle = (dir.path().file_name())
            .and_then(|name| name.to_str())
            .expect("name")
            .to_string();
        // The server, the test and its program.
        let running = || -> Vec<i32> {
            let output = std::process::Command::new("ps")
                .args(["-axo", "pid=,args="])
                .output()
                .expect("ps");
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.trim_start().split_once(' '))
                .filter(|(_, args)| {
                    args.trim() == format!("sleep {nap}")
                        || args.contains(&needle) && args.contains("/orphan.run-")
                })
                .filter_map(|(pid, _)| pid.parse().ok())
                .collect()
        };
        let mut shibac = crate::shibac_cmd();
        shibac
            .current_dir(dir.path())
            .arg("test")
            .env_remove("SHIBA_TEST_FORK")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(fork) = fork {
            shibac.env("SHIBA_TEST_FORK", fork);
        }
        let mut shibac = shibac.spawn().expect("spawn shibac");
        let started = Instant::now();
        while running().len() < 3 {
            assert!(
                started.elapsed() < Duration::from_mins(3),
                "fork {fork:?}: no running test: {:?}",
                running()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        let cleanup = Cleanup(running());
        shibac.kill().expect("kill shibac");
        shibac.wait().expect("reap shibac");
        let waited = Instant::now();
        while cleanup.0.iter().any(|&pid| alive(pid)) {
            assert!(
                waited.elapsed() < Duration::from_secs(10),
                "fork {fork:?}: {:?} survive their parent",
                running()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
