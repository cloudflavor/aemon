//! Shared bearer-token configuration for the HTTP listener and its CLI client.
//! Tokens never belong in argv, URLs, debug output, or error messages.

use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_TOKEN: usize = 512;

// Deliberately no Debug/Display implementation: this value is a credential.
pub struct Token(String);

impl Token {
    pub fn load() -> Result<Self> {
        match std::env::var("AEMON_API_TOKEN") {
            Ok(value) => return Self::parse(value),
            Err(std::env::VarError::NotUnicode(_)) => bail!("AEMON_API_TOKEN must be ASCII"),
            Err(std::env::VarError::NotPresent) => {}
        }
        let path = match std::env::var_os("AEMON_API_TOKEN_FILE") {
            Some(path) => PathBuf::from(path),
            None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
                .join(".config/aemon/token"),
        };
        Self::from_file(&path)
    }

    fn from_file(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path).with_context(|| {
            format!("HTTP authentication requires a token: set AEMON_API_TOKEN, set AEMON_API_TOKEN_FILE, or create {}", path.display())
        })?;
        let metadata = file.metadata().context("checking HTTP token file")?;
        if !metadata.is_file() {
            bail!("HTTP token file must be a regular file");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                bail!(
                    "HTTP token file must be private; run chmod 600 on {}",
                    path.display()
                );
            }
        }
        let mut value = String::new();
        file.take((MAX_TOKEN + 3) as u64)
            .read_to_string(&mut value)
            .context("reading HTTP token file")?;
        // Permit the single trailing line ending written by standard secret tools.
        if value.ends_with('\n') {
            value.pop();
            if value.ends_with('\r') {
                value.pop();
            }
        }
        Self::parse(value)
    }

    fn parse(value: String) -> Result<Self> {
        if !(32..=MAX_TOKEN).contains(&value.len())
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
        {
            bail!("HTTP token must contain 32 to 512 ASCII letters, digits, or -._~+/=; use a randomly generated secret");
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn accepts(&self, authorization: &str) -> bool {
        let Some((scheme, supplied)) = authorization.split_once(' ') else {
            return false;
        };
        if !scheme.eq_ignore_ascii_case("bearer") || supplied.len() != self.0.len() {
            return false;
        }
        // Examine every byte, rather than returning at the first mismatched byte.
        supplied
            .bytes()
            .zip(self.0.bytes())
            .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
            == 0
    }
}

/// Never send a bearer credential over a plaintext LAN/public connection.
pub fn remote_url(base: &str) -> Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(base).context("invalid HTTP remote URL")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("HTTP remote URL must not contain credentials, a query, or a fragment");
    }
    let host = url.host_str().unwrap_or("").trim_matches(['[', ']']);
    let loopback = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => bail!("HTTP authentication requires HTTPS outside loopback; use an HTTPS reverse proxy or ssh:// instead"),
    }
    let path = format!("{}/rpc", url.path().trim_end_matches('/'));
    url.set_path(&path);
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SECRET: &str = "test-only-0123456789abcdef0123456789abcdef";

    #[test]
    fn rejects_missing_wrong_and_ambiguous_bearer_credentials() {
        let token = Token::parse(SECRET.into()).unwrap();
        assert!(token.accepts(&format!("Bearer {SECRET}")));
        assert!(token.accepts(&format!("bearer {SECRET}")));
        for header in [
            "".to_string(),
            format!("Basic {SECRET}"),
            format!("Bearer {SECRET}x"),
            format!("Bearer x{}", &SECRET[1..]),
            format!("Bearer  {SECRET}"),
        ] {
            assert!(!token.accepts(&header));
        }
    }

    #[test]
    fn rejects_weak_or_header_unsafe_token_configuration() {
        for value in [
            "",
            "short",
            "                                ",
            "test-only-0123456789abcdef\r\nInjected: yes",
        ] {
            let message = Token::parse(value.into()).err().unwrap().to_string();
            assert!(message.contains("HTTP token must contain"));
            if !value.is_empty() {
                assert!(!message.contains(value));
            }
        }
        assert!(Token::parse("a".repeat(MAX_TOKEN + 1)).is_err());
    }

    #[test]
    fn remote_tokens_require_secure_transport_except_on_loopback() {
        for base in [
            "https://docs.example",
            "http://localhost:8099",
            "http://127.0.0.1:8099",
            "http://[::1]:8099",
        ] {
            assert!(remote_url(base).is_ok(), "{base}");
        }
        for base in [
            "http://docs.example:8099",
            "http://192.0.2.1",
            "https://user:pass@docs.example",
            "https://docs.example/?token=secret",
            "https://docs.example/#token",
        ] {
            assert!(remote_url(base).is_err(), "{base}");
        }
        assert_eq!(
            remote_url("https://docs.example/aemon/").unwrap().as_str(),
            "https://docs.example/aemon/rpc"
        );
    }

    #[test]
    fn token_files_are_bounded_and_must_be_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        std::fs::write(&path, format!("{SECRET}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(Token::from_file(&path)
            .unwrap()
            .accepts(&format!("Bearer {SECRET}")));
        std::fs::write(&path, "a".repeat(MAX_TOKEN + 4)).unwrap();
        assert!(Token::from_file(&path).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&path, SECRET).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(Token::from_file(&path).is_err());
        }
    }
}
