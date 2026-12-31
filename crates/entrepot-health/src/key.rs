//! The key that shows which machine a report is from. It can do nothing else.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jdx_err::{Context as _, OptionExt as _, Report, Result};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use std::path::{Path, PathBuf};

/// The name of the key among those that systemd hands to the service.
const CREDENTIAL: &str = "entrepot-health-key";

const NO_KEY: &str = if cfg!(target_os = "linux") {
    "there is no key: name its file with `key`, or let systemd load it"
} else {
    "there is no key: name its file with `key`"
};

pub struct Key {
    pair: EcdsaKeyPair,
    random: SystemRandom,
}

impl Key {
    /// Returns the secret half as text too.
    pub fn generate() -> Result<(String, Self)> {
        let random = SystemRandom::new();
        let secret = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random)
            .map_err(|_| Report::msg("can't make a key"))?;
        let text = STANDARD.encode(secret);
        let key = Self::parse(&text)?;
        Ok((text, key))
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let path = match path {
            Some(path) => path.to_owned(),
            None => std::env::var_os("CREDENTIALS_DIRECTORY")
                .map(|dir| PathBuf::from(dir).join(CREDENTIAL))
                .context(NO_KEY)?,
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("can't read the key {}", path.display()))?;
        Self::parse(text.trim()).with_context(|| format!("in {}", path.display()))
    }

    fn parse(text: &str) -> Result<Self> {
        let random = SystemRandom::new();
        // The reasons could show parts of the key.
        let bad = || Report::msg("this isn't a key that `entrepot health new-key` made");
        let secret = STANDARD.decode(text).map_err(|_| bad())?;
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &secret, &random)
            .map_err(|_| bad())?;
        Ok(Self { pair, random })
    }

    pub fn public(&self) -> String {
        STANDARD.encode(self.pair.public_key())
    }

    pub fn sign(&self, message: &[u8]) -> Result<String> {
        let signature = self
            .pair
            .sign(&self.random, message)
            .map_err(|_| Report::msg("can't sign the report"))?;
        Ok(STANDARD.encode(signature))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};

    #[test]
    fn a_stored_key_signs_like_the_one_that_was_made() {
        let (secret, made) = Key::generate().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        std::fs::write(&path, format!("{secret}\n")).unwrap();
        let stored = Key::load(Some(&path)).unwrap();
        assert_eq!(stored.public(), made.public());
        let signature = STANDARD.decode(stored.sign(b"report").unwrap()).unwrap();
        let public = STANDARD.decode(made.public()).unwrap();
        let public = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, public);
        assert!(public.verify(b"report", &signature).is_ok());
        assert!(public.verify(b"another", &signature).is_err());
    }

    #[test]
    fn a_broken_key_is_not_printed() {
        let error = Key::parse("c2VjcmV0").err().unwrap();
        assert!(!format!("{error:#}").contains("c2Vj"));
    }
}
