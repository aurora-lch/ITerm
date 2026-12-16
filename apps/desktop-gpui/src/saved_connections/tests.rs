use super::*;

fn example() -> SavedConnection {
    SavedConnection {
        id: Uuid::new_v4(),
        name: "Build server".into(),
        host: "build.test".into(),
        port: 2222,
        username: "alice".into(),
        fingerprint: "SHA256:example".into(),
        private_key: None,
        remember_password: true,
    }
}

#[test]
fn remembers_replaces_and_forgets_without_serializing_the_password() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join(".ITerm");
    let store = ConnectionStore::for_test(directory.clone());
    assert!(store.list().unwrap().is_empty());
    assert!(!directory.exists());

    let mut profile = example();
    store.save(&profile, Some(" secret 🔑 ")).unwrap();
    let path = directory.join("connections.json");
    let json = std::fs::read_to_string(&path).unwrap();
    assert!(!json.contains(" secret 🔑 "));
    assert!(!json.contains("private_key"));
    assert_eq!(
        ConnectionStore::new(directory.clone()).list().unwrap(),
        [profile.clone()]
    );
    assert_eq!(
        store.password(&profile).unwrap().as_deref(),
        Some(" secret 🔑 ")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(
            directory.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    profile.name = "New name".into();
    store.save(&profile, Some("updated")).unwrap();
    assert_eq!(store.list().unwrap().len(), 1);
    assert_eq!(
        store.password(&profile).unwrap().as_deref(),
        Some("updated")
    );

    profile.remember_password = false;
    store.save(&profile, None).unwrap();
    assert!(store.passwords.read(&profile.account()).unwrap().is_none());
}

#[test]
fn editing_the_file_cannot_retarget_a_remembered_credential() {
    let tmp = tempfile::tempdir().unwrap();
    let directory = tmp.path().join(".ITerm");
    let store = ConnectionStore::for_test(directory.clone());
    let original = example();
    store.save(&original, Some("sensitive")).unwrap();
    for field in ["host", "port", "username", "fingerprint", "private_key"] {
        let mut edited = original.clone();
        match field {
            "host" => edited.host = "other.test".into(),
            "port" => edited.port = 22,
            "username" => edited.username = "bob".into(),
            "fingerprint" => edited.fingerprint = String::new(),
            _ => edited.private_key = Some("/keys/other".into()),
        }
        let json = serde_json::to_vec(&[&edited]).unwrap();
        std::fs::write(directory.join("connections.json"), json).unwrap();
        assert!(store.password(&original).unwrap().is_none());
        assert!(store.password(&edited).unwrap().is_none());
        assert!(
            store
                .save_edit(&original, Some(&original), Some("secret"))
                .is_err()
        );
        if field != "private_key" {
            assert!(store.save(&original, Some("secret")).is_err());
        }
    }
}

#[test]
fn concurrent_saves_keep_both_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(tmp.path().join(".ITerm"));
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let mut profile = example();
                profile.remember_password = false;
                store.save(&profile, None).unwrap();
            });
        }
    });
    assert_eq!(store.list().unwrap().len(), 2);
}

#[test]
fn malformed_data_is_reported_and_preserved() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(tmp.path().to_owned());
    let path = tmp.path().join("connections.json");
    std::fs::write(&path, "{").unwrap();
    assert!(store.save(&example(), Some("private")).is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "{");
}

#[test]
fn denied_keychain_access_preserves_the_previous_profile() {
    struct Locked;
    impl Passwords for Locked {
        fn read(&self, _: &str) -> Result<Option<String>, String> {
            Err("Keychain locked".into())
        }
        fn write(&self, _: &str, _: Option<&str>) -> Result<(), String> {
            Err("Keychain locked".into())
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore {
        directory: tmp.path().join(".ITerm"),
        passwords: Arc::new(Locked),
    };
    let mut profile = example();
    profile.remember_password = false;
    store.save(&profile, None).unwrap();
    let previous = profile.clone();
    profile.remember_password = true;
    assert_eq!(
        store.save(&profile, Some("private")).unwrap_err(),
        "Keychain locked"
    );
    assert_eq!(store.list().unwrap(), [previous]);
}

#[test]
fn renaming_keeps_concurrent_password_updates_and_respects_forget() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(tmp.path().join(".ITerm"));
    let original = example();
    store.save(&original, Some("first")).unwrap();
    let mut renamed = original.clone();
    renamed.name = "Updated name".into();

    store.save(&original, Some("replacement")).unwrap();
    store.save_edit(&renamed, Some(&original), None).unwrap();
    assert_eq!(
        store.password(&renamed).unwrap().as_deref(),
        Some("replacement")
    );

    let mut forgotten = renamed.clone();
    forgotten.remember_password = false;
    store.save(&forgotten, None).unwrap();
    assert!(
        store
            .save_edit(&original, Some(&renamed), Some("stale"))
            .is_err()
    );
    assert_eq!(store.list().unwrap(), [forgotten]);
    assert!(store.passwords.read(&original.account()).unwrap().is_none());
}

#[test]
fn failed_publication_restores_the_old_keychain_value() {
    struct InterruptedSave {
        directory: PathBuf,
        passwords: keychain::TestKeychain,
    }
    impl Passwords for InterruptedSave {
        fn read(&self, account: &str) -> Result<Option<String>, String> {
            self.passwords.read(account)
        }
        fn write(&self, account: &str, value: Option<&str>) -> Result<(), String> {
            self.passwords.write(account, value)?;
            if fs::remove_file(self.directory.join("interrupt")).is_ok() {
                // Block publication while leaving the open lock and staged file in place.
                let target = self.directory.join("connections.json");
                fs::rename(&target, target.with_extension("bak")).unwrap();
                fs::create_dir(&target).unwrap();
            }
            Ok(())
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let directory = tmp.path().join(".ITerm");
    let store = ConnectionStore {
        directory: directory.clone(),
        passwords: Arc::new(InterruptedSave {
            directory: directory.clone(),
            passwords: Default::default(),
        }),
    };
    let original = example();
    store.save(&original, Some("original")).unwrap();
    let mut updated = original.clone();
    updated.name = "New name".into();
    for (replacement, key) in [(None, None), (Some("new"), None), (None, Some("build_key"))] {
        updated.remember_password = replacement.is_some();
        updated.private_key = key.map(str::to_owned);
        fs::write(directory.join("interrupt"), "").unwrap();
        assert!(store.save(&updated, replacement).is_err());
        let target = directory.join("connections.json");
        fs::remove_dir(&target).unwrap();
        fs::rename(target.with_extension("bak"), target).unwrap();
        assert_eq!(store.list().unwrap(), std::slice::from_ref(&original));
        assert_eq!(
            store.password(&original).unwrap().as_deref(),
            Some("original")
        );
    }
    store.save(&updated, None).unwrap();
    assert!(store.passwords.read(&original.account()).unwrap().is_none());
}

#[cfg(any(windows, target_os = "macos"))]
struct RemoveTestCredential(String);

#[cfg(any(windows, target_os = "macos"))]
impl Drop for RemoveTestCredential {
    fn drop(&mut self) {
        let _ = SystemKeychain.write(&self.0, None);
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
#[ignore = "creates a temporary SSH password in the current user's credential store"]
fn native_keychain_round_trip() {
    // Each run owns a unique account, even if a previous test was interrupted.
    let tmp = tempfile::tempdir().unwrap();
    let directory = tmp.path().join(".ITerm");
    let store = ConnectionStore::new(directory.clone());
    let mut profile = example();
    let _cleanup = RemoveTestCredential(profile.account());
    let secret = format!(" ITerm 测试 🔑 {} ", Uuid::new_v4());
    store.save_edit(&profile, None, Some(&secret)).unwrap();

    // Reopen the store to exercise retrieval across independent instances.
    let reopened = ConnectionStore::new(directory);
    assert_eq!(
        reopened.password(&profile).unwrap().as_deref(),
        Some(secret.as_str())
    );
    reopened
        .save_edit(&profile, Some(&profile), Some("replacement"))
        .unwrap();
    assert_eq!(
        store.password(&profile).unwrap().as_deref(),
        Some("replacement")
    );
    let original = profile.clone();
    profile.remember_password = false;
    reopened.save_edit(&profile, Some(&original), None).unwrap();
    assert!(SystemKeychain.read(&profile.account()).unwrap().is_none());
    assert!(SystemKeychain.write(&profile.account(), None).is_ok());
}

#[cfg(windows)]
#[test]
#[ignore = "creates a temporary Windows generic credential"]
fn native_windows_password_limits_and_target_identity() {
    let mut profile = example();
    let account = profile.account();
    let _cleanup = RemoveTestCredential(account.clone());
    let limit = "🔑".repeat(640); // 2,560 UTF-8 bytes
    SystemKeychain.write(&account, Some(&limit)).unwrap();
    assert!(
        SystemKeychain
            .write(&account, Some(&(limit.clone() + "x")))
            .is_err()
    );
    assert_eq!(SystemKeychain.read(&account).unwrap(), Some(limit));

    profile.username = "Alice".into();
    assert!(SystemKeychain.read(&profile.account()).unwrap().is_none());
}

#[test]
fn deletion_checks_for_concurrent_edits_and_only_forgets_the_matching_password() {
    let directory = tempfile::tempdir().unwrap();
    let store = ConnectionStore::for_test(directory.path().to_owned());
    let first = example();
    let second = example();
    store.save(&first, Some("first")).unwrap();
    store.save(&second, Some("second")).unwrap();
    let mut renamed = first.clone();
    renamed.name = "Renamed".into();
    store.save_edit(&renamed, Some(&first), None).unwrap();
    assert!(store.delete(&first).is_err());
    assert_eq!(store.password(&renamed).unwrap().as_deref(), Some("first"));
    store.delete(&renamed).unwrap();
    assert!(store.passwords.read(&first.account()).unwrap().is_none());
    assert_eq!(store.password(&second).unwrap().as_deref(), Some("second"));
    assert_eq!(store.list().unwrap(), [second]);
}
