//! `scripts/openssl-static.sh`: argument handling and idempotence, no network.

use std::path::Path;
use std::process::Command;

#[test]
fn self_test_passes() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/openssl-static.sh");
    let out = Command::new("sh")
        .arg(script)
        .arg("--self-test")
        .output()
        .expect("sh");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("self-test: ok"));
}
