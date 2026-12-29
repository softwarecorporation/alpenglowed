use std::process::Command;

#[test]
fn invalid_role_allows_diagnostics_but_not_role_reporting() {
    let run = |flag: &str| {
        Command::new(env!("CARGO_BIN_EXE_alpenglowed"))
            .env("ALPENGLOWED_ROLE", "kiosk")
            .arg(flag)
            .output()
            .unwrap()
    };
    assert!(run("--help").status.success());
    assert!(run("--session-contract").status.success());
    let role = run("--polybar-module=role");
    assert_eq!(role.status.code(), Some(2));
    assert!(role.stdout.is_empty());
    assert!(String::from_utf8_lossy(&role.stderr).contains("unknown role 'kiosk'"));
}
