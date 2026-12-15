use assert_cmd::Command;

#[test]
fn version_prints_semver() {
    let out = Command::cargo_bin("thrust")
        .unwrap()
        .arg("--version")
        .assert()
        .success();
    let s = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let rest = s.strip_prefix("thrust ").expect("prefix");
    let parts: Vec<&str> = rest.trim().split('.').collect();
    assert!(
        parts.len() >= 3
            && parts[..3]
                .iter()
                .all(|p| p.chars().take_while(char::is_ascii_digit).count() > 0),
        "{s}"
    );
}
