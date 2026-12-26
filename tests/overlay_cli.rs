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
    for args in [&["unknown"][..], &["blur", "extra"]] {
        let error = rejection(args);
        assert!(error.starts_with("Использование:"));
        assert!(error.contains("windows blur"));
        assert!(!error.contains(args.last().unwrap()));
    }
}

#[cfg(not(windows))]
#[test]
fn overlay_refuses_unsupported_platform() {
    let error = rejection(&["blur"]);
    assert!(error.starts_with("Отказ:"));
    assert!(error.contains("Windows 11 x64"));
    assert!(!error.contains("Использование:"));
}
