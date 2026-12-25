//! The built program, called wrongly or asked about itself: it answers and
//! ends, without a window and without touching any data.

use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Killed if it does not end by itself.
fn run(args: &[&str]) -> (Output, Duration) {
    let start = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_onslicer"))
        .args(args)
        .env_remove("ONSLICER_SELFTEST")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(20) {
            child.kill().unwrap();
            panic!("{args:?} keeps running");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let took = start.elapsed();
    (child.wait_with_output().unwrap(), took)
}

#[test]
fn wrong_calls_and_questions_end_at_once() {
    // The system checks a new program at its first start.
    run(&["--version"]);
    let cases: [(&[&str], i32); 7] = [
        (&["--help"], 0),
        (&["serve", "--help"], 0),
        (&["--version"], 0),
        (&[], 2),
        (&["--nonsense"], 2),
        (&["window", "x"], 2),
        (&["serve", "--port", "x"], 2),
    ];
    for (args, code) in cases {
        let (out, took) = run(args);
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {stderr}");
        let said = match (code, args) {
            (0, ["--version"]) => env!("CARGO_PKG_VERSION"),
            _ => "usage: onslicer",
        };
        let (to, not_to) = if code == 0 {
            (stdout, stderr)
        } else {
            (stderr, stdout)
        };
        assert!(to.contains(said), "{args:?}: {to}");
        assert_eq!(not_to, "", "{args:?}");
        assert!(took < Duration::from_secs(1), "{args:?} took {took:?}");
    }
}
