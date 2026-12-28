use keyring::AutoEntry;
use serde::{Deserialize, Deserializer};

use super::Error;

const SERVICE: &str = "chat.halloy";
#[cfg(any(windows, test))]
const WINDOWS_MAX_USERNAME_LEN: usize = 513;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Password {
    #[default]
    Disabled,
    Enabled,
    Key(String),
}

impl Password {
    pub fn is_enabled(&self) -> bool {
        !matches!(self, Password::Disabled)
    }

    pub fn key_or_default(
        &self,
        default: impl FnOnce() -> String,
    ) -> Option<String> {
        match self {
            Password::Disabled => None,
            Password::Enabled => Some(default()),
            Password::Key(key) => Some(key.clone()),
        }
    }
}

impl<'de> Deserialize<'de> for Password {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Data {
            Enabled(bool),
            Key(String),
        }

        match Data::deserialize(deserializer)? {
            Data::Enabled(true) => Ok(Password::Enabled),
            Data::Enabled(false) => Ok(Password::Disabled),
            Data::Key(key) => {
                if key.is_empty() {
                    Err(serde::de::Error::invalid_value(
                        serde::de::Unexpected::Str(""),
                        &"non-empty keyring entry name",
                    ))
                } else {
                    Ok(Password::Key(key))
                }
            }
        }
    }
}

pub fn server_password_key(server: &str) -> String {
    format!("servers.{server}.password")
}

pub fn nick_password_key(server: &str) -> String {
    format!("servers.{server}.nick_password")
}

pub fn channel_key(server: &str, channel: &str) -> String {
    format!("servers.{server}.channel_keys.{channel}")
}

pub fn sasl_plain_password_key(server: &str) -> String {
    format!("servers.{server}.sasl.plain.password")
}

pub fn filehost_credentials_plain_password_key(server: &str) -> String {
    format!("servers.{server}.filehost.credentials.plain.password")
}

pub fn proxy_password_key(kind: &str) -> String {
    format!("proxy.{kind}.password")
}

pub fn server_proxy_password_key(server: &str, kind: &str) -> String {
    format!("servers.{server}.proxy.{kind}.password")
}

pub async fn get_password(key: &str) -> Result<Option<String>, Error> {
    let key = key.to_string();
    let task_key = key.clone();

    tokio::task::spawn_blocking(move || get_password_blocking(&task_key))
        .await
        .map_err(|error| keyring_error(key, error))?
}

pub async fn set_password(key: &str, password: &str) -> Result<(), Error> {
    let key = key.to_string();
    let password = password.to_string();
    let task_key = key.clone();

    tokio::task::spawn_blocking(move || {
        set_password_blocking(&task_key, &password)
    })
    .await
    .map_err(|error| keyring_error(key, error))?
}

fn get_password_blocking(key: &str) -> Result<Option<String>, Error> {
    #[cfg(windows)]
    validate_key(key)?;

    let entry = AutoEntry::new(SERVICE, key)
        .map_err(|error| keyring_error(key, error))?;

    match entry.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(keyring_error(key, error)),
    }
}

fn set_password_blocking(key: &str, password: &str) -> Result<(), Error> {
    #[cfg(windows)]
    validate_key(key)?;

    let entry = AutoEntry::new(SERVICE, key)
        .map_err(|error| keyring_error(key, error))?;

    entry
        .set_password(password)
        .map_err(|error| keyring_error(key, error))
}

#[cfg(windows)]
fn validate_key(key: &str) -> Result<(), Error> {
    if exceeds_windows_username_limit(key) {
        return Err(keyring_error(
            key,
            format!(
                "keyring identifier exceeds the Windows limit of \
                 {WINDOWS_MAX_USERNAME_LEN} UTF-16 code units"
            ),
        ));
    }

    Ok(())
}

#[cfg(any(windows, test))]
fn exceeds_windows_username_limit(key: &str) -> bool {
    key.encode_utf16().count() > WINDOWS_MAX_USERNAME_LEN
}

fn keyring_error(key: impl Into<String>, error: impl ToString) -> Error {
    Error::Keyring {
        key: key.into(),
        error: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use hashbrown::HashMap;
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Deserialize)]
    struct PasswordFixture {
        password_keyring: Password,
    }

    #[test]
    fn password_deserializes_enabled_boolean() {
        let fixture: PasswordFixture =
            toml::from_str("password_keyring = true").unwrap();

        assert_eq!(fixture.password_keyring, Password::Enabled);
    }

    #[test]
    fn password_deserializes_disabled_boolean() {
        let fixture: PasswordFixture =
            toml::from_str("password_keyring = false").unwrap();

        assert_eq!(fixture.password_keyring, Password::Disabled);
    }

    #[test]
    fn password_deserializes_custom_key() {
        let fixture: PasswordFixture =
            toml::from_str(r#"password_keyring = "custom.secret""#).unwrap();

        assert_eq!(
            fixture.password_keyring,
            Password::Key("custom.secret".to_string())
        );
    }

    #[test]
    fn password_preserves_custom_key() {
        let key = "Custom Key/日本語.한국어#MiXeD";
        let password = Password::Key(key.to_string());

        assert_eq!(password.key_or_default(String::new).as_deref(), Some(key));
    }

    #[test]
    fn password_enabled_uses_default_key() {
        let password = Password::Enabled;

        assert_eq!(
            password.key_or_default(|| "default.secret".to_string()),
            Some("default.secret".to_string())
        );
    }

    #[test]
    fn password_custom_key_overrides_default_key() {
        let password = Password::Key("custom.secret".to_string());

        assert_eq!(
            password.key_or_default(|| "default.secret".to_string()),
            Some("custom.secret".to_string())
        );
    }

    #[test]
    fn password_disabled_uses_no_key() {
        let password = Password::Disabled;

        assert_eq!(
            password.key_or_default(|| "default.secret".to_string()),
            None
        );
    }

    #[test]
    fn password_rejects_empty_key() {
        let error =
            toml::from_str::<PasswordFixture>(r#"password_keyring = """#)
                .unwrap_err();

        assert!(
            error.to_string().contains("non-empty keyring entry name"),
            "{error}"
        );
    }

    #[test]
    fn password_deserializes_map_values() {
        #[derive(Debug, Deserialize)]
        struct Fixture {
            channel_keys_keyring: HashMap<String, Password>,
        }

        let fixture: Fixture =
            toml::from_str(r##"channel_keys_keyring = { "#halloy" = true }"##)
                .unwrap();

        assert_eq!(
            fixture.channel_keys_keyring.get("#halloy"),
            Some(&Password::Enabled)
        );
    }

    #[test]
    fn default_key_names_are_stable() {
        assert_eq!(server_password_key("libera"), "servers.libera.password");
        assert_eq!(nick_password_key("libera"), "servers.libera.nick_password");
        assert_eq!(
            channel_key("libera", "#halloy"),
            "servers.libera.channel_keys.#halloy"
        );
        assert_eq!(
            sasl_plain_password_key("libera"),
            "servers.libera.sasl.plain.password"
        );
        assert_eq!(
            filehost_credentials_plain_password_key("libera"),
            "servers.libera.filehost.credentials.plain.password"
        );
        assert_eq!(proxy_password_key("http"), "proxy.http.password");
        assert_eq!(
            server_proxy_password_key("libera", "socks5"),
            "servers.libera.proxy.socks5.password"
        );
    }

    #[test]
    fn default_key_names_preserve_special_characters_and_case() {
        assert_eq!(
            server_password_key("My Network"),
            "servers.My Network.password"
        );
        assert_eq!(
            server_password_key("example.org/channel"),
            "servers.example.org/channel.password"
        );
        assert_eq!(
            sasl_plain_password_key("日本語"),
            "servers.日本語.sasl.plain.password"
        );
        assert_eq!(
            nick_password_key("한국어-network"),
            "servers.한국어-network.nick_password"
        );
        assert_eq!(
            channel_key("libera", "#halloy"),
            "servers.libera.channel_keys.#halloy"
        );
        assert_ne!(
            server_password_key("Libera"),
            server_password_key("libera")
        );
    }

    #[test]
    fn windows_username_length_counts_utf16_code_units() {
        assert!(!exceeds_windows_username_limit(
            &"a".repeat(WINDOWS_MAX_USERNAME_LEN)
        ));
        assert!(!exceeds_windows_username_limit(&"😀".repeat(256)));
        assert!(exceeds_windows_username_limit(&"😀".repeat(257)));
    }

    #[test]
    fn normal_identifier_is_within_windows_username_limit() {
        let key = sasl_plain_password_key("libera");

        assert!(key.encode_utf16().count() <= WINDOWS_MAX_USERNAME_LEN);
    }

    #[cfg(windows)]
    #[test]
    fn windows_identifier_length_is_validated() {
        assert!(validate_key(&sasl_plain_password_key("libera")).is_ok());

        let key = "😀".repeat(257);
        let error = validate_key(&key).unwrap_err();

        assert!(error.to_string().contains("513 UTF-16 code units"));
    }
}
