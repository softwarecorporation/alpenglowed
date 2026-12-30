use std::process::Command;

// The macOS opener uses an absolute path. Never launch the real browser from a test.
#[cfg(target_os = "macos")]
const MOCKABLE_URLS: [[&str; 2]; 0] = [];
#[cfg(not(target_os = "macos"))]
const MOCKABLE_URLS: [[&str; 2]; 2] = [["open", "example.com"], ["search", "hello"]];

#[test]
fn cli_rejects_empty_browser_actions() {
    for action in ["open", "search"] {
        let output = Command::new(env!("CARGO_BIN_EXE_alpenglowed"))
            .args([action, "  "])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{action}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("usage:"));
    }
}

#[test]
fn cli_reports_failed_actions() {
    for args in MOCKABLE_URLS.into_iter().chain([
        ["launch", "nonexistent-alpenglowed-test-app"],
        ["niri", "cycle-column-width"],
        ["mode", "niri"],
    ]) {
        let output = Command::new(env!("CARGO_BIN_EXE_alpenglowed"))
            .args(args)
            .env("PATH", "/nonexistent-alpenglowed-test-path")
            .env_remove("ALPENGLOW_SESSION_CONTROL")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        assert!(!output.stderr.is_empty(), "{args:?}: {output:?}");
        if matches!(args[0], "niri" | "mode") {
            assert!(String::from_utf8_lossy(&output.stderr).contains("session control unavailable"));
        }
    }
}

#[test]
fn cli_reports_success_after_actions_are_accepted() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    let dir = std::env::temp_dir().join(format!("alpenglowed-cli-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let opener = dir.join("xdg-open");
    std::fs::write(&opener, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o755)).unwrap();
    let socket = dir.join("session.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            stream.read_to_string(&mut request).unwrap();
            stream.write_all(b"ok\n").unwrap();
        }
    });
    for args in MOCKABLE_URLS.into_iter().chain([
        ["launch", "/usr/bin/true"],
        ["niri", "cycle-column-width"],
        ["mode", "niri"],
    ]) {
        let output = Command::new(env!("CARGO_BIN_EXE_alpenglowed"))
            .args(args)
            .env("PATH", &dir)
            .env("ALPENGLOW_SESSION_CONTROL", &socket)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(!output.stdout.is_empty(), "{args:?}: {output:?}");
    }
    server.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
