//! Synthetic, offline CLI checks. Keep recipient keys in disposable directories.
use evernook_storage::{verify_private_directory, verify_private_file};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_evernook-transfer");
const INVALID: &str = "invalid_key_image_or_digest";
const EXISTS: &str = "new_directory_or_file_required";
type Output = Result<String, String>;

fn run(cmd: &mut Command) -> Output {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let output = cmd.output().unwrap();
    if output.status.success() {
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        assert!(text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()));
        Ok(text)
    } else {
        assert!(output.stdout.is_empty());
        Err(String::from_utf8(output.stderr).unwrap().trim().to_owned())
    }
}

fn prepare(folder: &Path) -> Output {
    run(Command::new(BIN).arg("prepare").arg(folder))
}

fn seal(path: &Path, public: &str) -> Output {
    run(Command::new(BIN).arg("seal").arg(path).arg(public))
}

fn receive(folder: &Path, path: &Path, digest: &str, target: &Path) -> Output {
    run(Command::new(BIN)
        .arg("receive")
        .arg(folder)
        .arg(path)
        .arg(digest)
        .arg(target))
}

#[test]
fn one_time_receiver_requires_matching_key_digest_and_new_destination() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let receiver = root.join("接收目录");
    let public = prepare(&receiver).unwrap();
    verify_private_directory(&receiver).unwrap();
    let key = receiver.join("recipient.key");
    verify_private_file(&key).unwrap();
    assert_eq!(key.metadata().unwrap().len(), 32);
    assert_eq!(prepare(&receiver).unwrap_err(), EXISTS);
    let other = root.join("other");
    prepare(&other).unwrap();

    let image = root.join("fixture.dmg");
    let bytes = "合成样包 ".repeat(256).into_bytes();
    fs::write(&image, &bytes).unwrap();
    let expected = hex::encode(Sha256::digest(&bytes));
    let encrypted = root.join("fixture.dmg.sealed");
    assert_eq!(seal(&image, "invalid").unwrap_err(), INVALID);
    assert!(!encrypted.exists());
    assert_eq!(seal(&image, &public).unwrap(), expected);
    verify_private_file(&encrypted).unwrap();
    let sealed = fs::read(&encrypted).unwrap();
    assert_eq!(sealed.len(), bytes.len() + crypto_box::SEALBYTES);
    assert!(!sealed.windows(64).any(|w| w == &bytes[..64]));
    assert_eq!(seal(&image, &public).unwrap_err(), EXISTS);
    assert!(fs::read(&encrypted).unwrap() == sealed);

    let target = root.join("本地 结果.dmg");
    assert_eq!(
        receive(&other, &encrypted, &expected, &target).unwrap_err(),
        INVALID
    );
    assert_eq!(
        receive(&receiver, &encrypted, &"0".repeat(64), &target).unwrap_err(),
        INVALID
    );
    fs::write(&encrypted, &sealed[..sealed.len() - 1]).unwrap();
    assert_eq!(
        receive(&receiver, &encrypted, &expected, &target).unwrap_err(),
        INVALID
    );
    assert!(!target.exists());
    fs::write(&encrypted, &sealed).unwrap();
    assert_eq!(
        receive(&receiver, &encrypted, &expected.to_uppercase(), &target).unwrap(),
        expected
    );
    verify_private_file(&target).unwrap();
    assert!(fs::read(&target).unwrap() == bytes);
    fs::write(&target, b"keep").unwrap();
    assert_eq!(
        receive(&receiver, &encrypted, &expected, &target).unwrap_err(),
        EXISTS
    );
    assert_eq!(fs::read(&target).unwrap(), b"keep");
}

const PERMISSIONS: &str = "check_external_paths_and_permissions";

#[test]
fn desktop_and_terminal_with_the_same_stem_retain_their_independent_digests() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let receiver = root.join("receiver");
    let public = prepare(&receiver).unwrap();
    for (name, payload) in [("fixture.dmg", "desktop"), ("fixture.zip", "terminal")] {
        let package = root.join(name);
        fs::write(&package, payload).unwrap();
        let digest = hex::encode(Sha256::digest(payload));
        assert_eq!(seal(&package, &public).unwrap(), digest);
        let sealed = root.join(format!("{name}.sealed"));
        verify_private_file(&sealed).unwrap();
        let target = receiver.join(name);
        assert_eq!(
            receive(&receiver, &sealed, &digest, &target).unwrap(),
            digest
        );
        assert_eq!(fs::read_to_string(target).unwrap(), payload);
    }
}

#[test]
fn refuses_untrusted_paths_invalid_keys_and_malformed_envelopes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    assert_eq!(
        run(Command::new(BIN)
            .current_dir(root)
            .args(["prepare", "relative"]))
        .unwrap_err(),
        PERMISSIONS
    );
    assert!(!root.join("relative").exists());
    let folder = root.join("receiver");
    let public = prepare(&folder).unwrap();
    let key = folder.join("recipient.key");
    let image = root.join("sample.dmg");
    let encrypted = root.join("sample.dmg.sealed");
    let target = root.join("target.dmg");
    fs::write(&image, b"synthetic").unwrap();
    for bad in ["0".repeat(64), "x".repeat(64), "a".repeat(62)] {
        assert_eq!(seal(&image, &bad).unwrap_err(), INVALID);
        assert!(!encrypted.exists());
    }
    let digest = seal(&image, &public.to_uppercase()).unwrap();
    let duplicate = root.join("duplicate");
    fs::hard_link(&key, &duplicate).unwrap();
    let open = || receive(&folder, &encrypted, &digest, &target);
    assert_eq!(open().unwrap_err(), PERMISSIONS);
    fs::remove_file(duplicate).unwrap();
    let mut sealed = fs::read(&encrypted).unwrap();
    for size in [0, 32, 47] {
        fs::write(&encrypted, &sealed[..size]).unwrap();
        assert_eq!(open().unwrap_err(), INVALID);
    }
    *sealed.last_mut().unwrap() ^= 1;
    fs::write(&encrypted, &sealed).unwrap();
    assert_eq!(open().unwrap_err(), INVALID);
    *sealed.last_mut().unwrap() ^= 1;
    fs::write(&encrypted, &sealed).unwrap();
    // Even a *valid* 32-byte prefix must not make a longer key acceptable.
    let file = fs::File::options().write(true).open(&key).unwrap();
    file.set_len(33).unwrap();
    assert_eq!(open().unwrap_err(), INVALID);
    file.set_len(31).unwrap();
    assert_eq!(open().unwrap_err(), INVALID);
    assert!(!target.exists());
}

#[test]
fn bounds_plaintext_and_ciphertext_before_allocation() {
    const LIMIT: u64 = 128 * 1024 * 1024;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let folder = root.join("receiver");
    let public = prepare(&folder).unwrap();
    let image = root.join("large.dmg");
    let sealed = root.join("large.dmg.sealed");
    let target = root.join("result.dmg");
    fs::File::create(&image)
        .unwrap()
        .set_len(LIMIT + 1)
        .unwrap();
    assert_eq!(seal(&image, &public).unwrap_err(), INVALID);
    assert!(!sealed.exists());
    fs::rename(&image, &sealed).unwrap();
    fs::File::options()
        .write(true)
        .open(&sealed)
        .unwrap()
        .set_len(LIMIT + 49)
        .unwrap();
    assert_eq!(
        receive(&folder, &sealed, &"0".repeat(64), &target).unwrap_err(),
        INVALID
    );
    assert!(!target.exists());
}

#[test]
fn concurrent_receivers_never_replace_each_others_complete_output() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let folder = root.join("receiver");
    let public = prepare(&folder).unwrap();
    let target = root.join("new.dmg");
    let files = [("a.dmg", b'a'), ("b.dmg", b'b')].map(|(name, byte)| {
        let path = root.join(name);
        fs::write(&path, vec![byte; 32 * 1024]).unwrap();
        let digest = seal(&path, &public).unwrap();
        (path.with_extension("dmg.sealed"), digest)
    });
    let invoke = |i: usize| receive(&folder, &files[i].0, &files[i].1, &target);
    let replies = std::thread::scope(|s| {
        let first = s.spawn(|| invoke(0));
        let second = s.spawn(|| invoke(1));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(replies.iter().filter(|v| v.is_ok()).count(), 1);
    let winner = replies.iter().position(Result::is_ok).unwrap();
    assert_eq!(replies[1 - winner].as_ref().unwrap_err(), EXISTS);
    let bytes = fs::read(&target).unwrap();
    assert_eq!(hex::encode(Sha256::digest(bytes)), files[winner].1);
    verify_private_file(&target).unwrap();
    assert!(!root.read_dir().unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".evernook-transfer-")
    }));
}
