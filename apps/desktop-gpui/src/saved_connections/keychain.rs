pub(super) trait Passwords: Send + Sync {
    fn read(&self, account: &str) -> Result<Option<String>, String>;
    fn write(&self, account: &str, password: Option<&str>) -> Result<(), String>;
}

pub(super) struct SystemKeychain;

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use security_framework::passwords::{
        PasswordOptions, delete_generic_password, generic_password, set_generic_password,
    };
    use security_framework_sys::base::errSecItemNotFound;

    const SERVICE: &str = "ITerm SSH connections";

    impl Passwords for SystemKeychain {
        fn read(&self, account: &str) -> Result<Option<String>, String> {
            match generic_password(PasswordOptions::new_generic_password(SERVICE, account)) {
                Ok(bytes) => String::from_utf8(bytes)
                    .map(Some)
                    .map_err(|_| "The Keychain password is not valid UTF-8.".to_owned()),
                Err(err) if err.code() == errSecItemNotFound => Ok(None),
                Err(err) => Err(format!("Could not read the Keychain password: {err}")),
            }
        }

        fn write(&self, account: &str, password: Option<&str>) -> Result<(), String> {
            let result = match password {
                Some(value) => set_generic_password(SERVICE, account, value.as_bytes()),
                None => delete_generic_password(SERVICE, account),
            };
            match result {
                Err(err) if password.is_none() && err.code() == errSecItemNotFound => Ok(()),
                other => {
                    other.map_err(|err| format!("Could not update the Keychain password: {err}"))
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl Passwords for SystemKeychain {
    fn read(&self, _: &str) -> Result<Option<String>, String> {
        Err("Password storage requires macOS Keychain.".into())
    }

    fn write(&self, _: &str, _: Option<&str>) -> Result<(), String> {
        Err("Password storage requires macOS Keychain.".into())
    }
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct TestKeychain(std::sync::Mutex<std::collections::HashMap<String, String>>);

#[cfg(test)]
impl Passwords for TestKeychain {
    fn read(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().get(account).cloned())
    }

    fn write(&self, account: &str, password: Option<&str>) -> Result<(), String> {
        let mut entries = self.0.lock().unwrap();
        match password {
            Some(value) => entries.insert(account.to_owned(), value.to_owned()),
            None => entries.remove(account),
        };
        Ok(())
    }
}
