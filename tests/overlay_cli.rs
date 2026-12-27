use std::process::Command;

fn rejection(args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_stream-effects"))
        .current_dir(dir.path())
        .arg("windows")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!dir.path().join(".local").exists());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn overlay_only_accepts_the_exact_command() {
    for args in [
        &["unknown"][..],
        &["blur", "extra"],
        &["blur", "--debug", "extra"],
        &["blur", "--debug", "--debug"],
        &["blur", "--obs", "--obs"],
        &["blur", "--debug", "--obs"],
        &["blur", "--obs", "--debug", "--debug"],
        &["blur", "--obs", "extra"],
    ] {
        let error = rejection(args);
        assert!(error.starts_with("Использование:"));
        assert!(error.contains("windows blur [--obs] [--debug]"));
        assert!(!error.contains("unknown") && !error.contains("extra"));
    }
}

#[cfg(not(windows))]
#[test]
fn overlay_refuses_unsupported_platform() {
    for args in [
        &["blur"][..],
        &["blur", "--debug"],
        &["blur", "--obs"],
        &["blur", "--obs", "--debug"],
    ] {
        let error = rejection(args);
        assert!(error.starts_with("Отказ:"));
        assert!(error.contains("Windows 11 x64"));
        assert!(!error.contains("Использование:"));
    }
}
