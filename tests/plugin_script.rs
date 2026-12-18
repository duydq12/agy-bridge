//! scripts/run-mcp.sh on a first start: Claude Code gives a server 30 s to answer `initialize`, a build can take longer,
//! so the script answers it at once, builds, and hands the same request to the real server (which does not answer twice).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("agy_script_{}_{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn a_first_start_answers_initialize_before_the_build_is_done() {
    let d = tmp("first");
    let root = d.join("plugin");
    fs::create_dir_all(root.join("scripts")).unwrap();
    let script = root.join("scripts/run-mcp.sh");
    fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/run-mcp.sh"), &script).unwrap();
    // a "cargo" that takes 4 s and then provides the binary where the script expects it
    let bindir = d.join("bin");
    fs::create_dir_all(&bindir).unwrap();
    let cargo = bindir.join("cargo");
    fs::write(&cargo, format!("#!/bin/sh\nsleep 4\nmkdir -p '{r}/target/release'\ncp '{b}' '{r}/target/release/agy-bridge'\n", r = root.display(), b = env!("CARGO_BIN_EXE_agy-bridge"))).unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();

    let mut child = Command::new(&script)
        .env("PATH", format!("{}:/usr/bin:/bin", bindir.display()))
        .env("AGY_BRIDGE_HOME", d.join("home"))
        .env("AGY_BRIDGE_PLAN", "${user_config.plan}")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let (tx, rx) = channel::<String>();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            let _ = tx.send(l);
        }
    });

    let t0 = Instant::now();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":7,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"t","version":"0"}}}}}}"#).unwrap();
    let first = rx.recv_timeout(Duration::from_secs(3)).expect("no initialize reply while the build was still running");
    assert!(t0.elapsed() < Duration::from_millis(3500), "took {:?}", t0.elapsed());
    assert!(first.contains(r#""id":7"#) && first.contains("2025-06-18") && first.contains("tools"), "{}", first);
    assert!(!root.join("target/release/agy-bridge").exists(), "answered before the build finished");

    // the client carries on while the build runs: its next requests wait and are answered by the real server
    writeln!(stdin, r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#).unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":8,"method":"tools/list"}}"#).unwrap();
    let second = rx.recv_timeout(Duration::from_secs(30)).expect("no tools/list reply after the build");
    assert!(second.contains(r#""id":8"#) && second.contains("agy_run"), "{}", second);
    // and the real server did not answer `initialize` a second time
    assert!(rx.recv_timeout(Duration::from_millis(800)).is_err(), "a second reply arrived");
    drop(stdin);
    let _ = child.wait();
}

#[test]
fn with_a_binary_already_built_the_script_just_starts_it() {
    let d = tmp("built");
    let root = d.join("plugin");
    fs::create_dir_all(root.join("scripts")).unwrap();
    fs::create_dir_all(root.join("target/release")).unwrap();
    fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/run-mcp.sh"), root.join("scripts/run-mcp.sh")).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_agy-bridge"), root.join("target/release/agy-bridge")).unwrap();
    let mut child = Command::new(root.join("scripts/run-mcp.sh"))
        .env("PATH", "/usr/bin:/bin") // no cargo at all
        .env("AGY_BRIDGE_HOME", d.join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#).unwrap();
    drop(stdin);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let reply = lines.next().unwrap().unwrap();
    assert!(reply.contains(r#""id":1"#) && reply.contains("instructions"), "the real server answers: {}", reply);
    let _ = child.wait();
}
