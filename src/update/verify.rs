//! Checks a download must pass before it is staged (DEV-1494).
//!
//! In order: the zip's sha256 matches the release's `.sha256` asset; the app
//! inside passes `codesign --verify --deep --strict` against our team's
//! requirement; and its `CFBundleShortVersionString` equals the tag. Any
//! failure discards the download.

use std::io::Read;
use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};

/// Deverge's Apple Developer team. Every release is signed by it (DEV-94).
pub(crate) const TEAM_ID: &str = "X5QKPRCC72";

/// The code requirement a bundle must satisfy: an Apple-issued Developer ID
/// chain whose leaf certificate names our team.
pub(crate) fn requirement() -> String {
    format!("anchor apple generic and certificate leaf[subject.OU] = \"{TEAM_ID}\"")
}

/// The digest in a `.sha256` file, as `shasum -a 256` writes it
/// (`<hex>  <file name>`). Lower-cased. `None` unless the first word is 64
/// hex digits.
pub(crate) fn parse_sha256_file(text: &str) -> Option<String> {
    let first = text.split_whitespace().next()?;
    (first.len() == 64 && first.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| first.to_ascii_lowercase())
}

/// Whether two hex digests are the same.
pub(crate) fn digests_match(expected: &str, actual: &str) -> bool {
    !expected.is_empty() && expected.eq_ignore_ascii_case(actual)
}

/// The sha256 of a file, lower-case hex.
pub(crate) fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(data_encoding::HEXLOWER.encode(&hasher.finalize()))
}

/// Check `file` against the digest in the `.sha256` text.
pub(crate) fn check_sha256(file: &Path, sha256_text: &str) -> Result<(), String> {
    let expected = parse_sha256_file(sha256_text)
        .ok_or_else(|| "the .sha256 file does not hold a sha256 digest".to_string())?;
    let actual = sha256_file(file).map_err(|e| format!("could not read the download: {e}"))?;
    if digests_match(&expected, &actual) {
        Ok(())
    } else {
        Err(format!(
            "sha256 mismatch: expected {expected}, the download is {actual}"
        ))
    }
}

/// The arguments to `codesign` that verify `app`, against `requirement` when
/// given.
pub(crate) fn codesign_args(app: &Path, requirement: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "--verify".to_string(),
        "--deep".to_string(),
        "--strict".to_string(),
    ];
    if let Some(req) = requirement {
        // A leading `=` makes the argument the requirement's text rather than
        // the path of a file holding it.
        args.push(format!("--test-requirement=={req}"));
    }
    args.push(app.to_string_lossy().into_owned());
    args
}

/// Run `codesign --verify` on `app`. `requirement` is `None` only for the
/// debug-build local test path, which runs ad-hoc signed bundles.
pub(crate) fn codesign_verify(app: &Path, requirement: Option<&str>) -> Result<(), String> {
    let out = Command::new("/usr/bin/codesign")
        .args(codesign_args(app, requirement))
        .output()
        .map_err(|e| format!("could not run codesign: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "codesign rejected {}: {}",
            app.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// The bundle's `CFBundleShortVersionString`.
pub(crate) fn bundle_version(app: &Path) -> Result<String, String> {
    let plist = app.join("Contents/Info.plist");
    let out = Command::new("/usr/libexec/PlistBuddy")
        .arg("-c")
        .arg("Print :CFBundleShortVersionString")
        .arg(&plist)
        .output()
        .map_err(|e| format!("could not run PlistBuddy: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "could not read the version from {}",
            plist.display()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO_SHA: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    #[test]
    fn requirement_names_our_team_under_apples_anchor() {
        assert_eq!(
            requirement(),
            "anchor apple generic and certificate leaf[subject.OU] = \"X5QKPRCC72\""
        );
    }

    #[test]
    fn sha256_file_parses_shasum_output() {
        let text = format!("{}  Allele-v0.12.0-macos.zip\n", HELLO_SHA.to_uppercase());
        assert_eq!(parse_sha256_file(&text).as_deref(), Some(HELLO_SHA));
    }

    #[test]
    fn sha256_file_rejects_anything_that_is_not_a_digest() {
        for bad in [
            "",
            "   ",
            "abc  file",
            &format!("{HELLO_SHA}0  f"),
            &"z".repeat(64),
        ] {
            assert_eq!(parse_sha256_file(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_matching_file_passes_and_a_changed_one_fails() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let file = dir.path().join("Allele-v0.12.0-macos.zip");
        std::fs::write(&file, b"hello").unwrap_or_else(|e| panic!("{e}"));
        let good = format!("{HELLO_SHA}  Allele-v0.12.0-macos.zip\n");
        assert_eq!(check_sha256(&file, &good), Ok(()));

        std::fs::write(&file, b"hellO").unwrap_or_else(|e| panic!("{e}"));
        let err = check_sha256(&file, &good).err().unwrap_or_default();
        assert!(err.starts_with("sha256 mismatch"), "{err}");
    }

    #[test]
    fn an_empty_expected_digest_never_matches() {
        assert!(!digests_match("", ""));
        assert!(digests_match(HELLO_SHA, &HELLO_SHA.to_uppercase()));
    }

    #[test]
    fn codesign_is_asked_for_a_deep_strict_check_against_the_requirement() {
        let args = codesign_args(Path::new("/tmp/Allele.app"), Some(&requirement()));
        assert_eq!(
            args,
            vec![
                "--verify",
                "--deep",
                "--strict",
                "--test-requirement==anchor apple generic and certificate leaf[subject.OU] = \"X5QKPRCC72\"",
                "/tmp/Allele.app",
            ]
        );
    }
}
