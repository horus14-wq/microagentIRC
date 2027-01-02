//! Strict parsing for the proposed public listing content.
//!
//! This module is not an event verifier. Callers must verify the Nostr event,
//! author, tags and time before using these fields, and merge revisions before
//! applying expiry or withdrawal. The wire format is pending interoperability
//! review.

use super::public_seed::Seed;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use url::{Host, Url};

const MAX_CONTENT_BYTES: usize = 2048;
const MAX_LABEL_BYTES: usize = 80;
const MAX_REFERENCE_BYTES: usize = 512;
const MAX_LIFETIME_SECONDS: u64 = 24 * 60 * 60;

/// The only capabilities the proposed listing may disclose.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Capability {
    /// Operators can arrange private messages through a separate manual pairing.
    PairedDirectMessages,
    /// This public server can bootstrap a specific v3 network.
    DirectoryV3,
}

/// An explicitly public introduction reference, never opened by discovery.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Introduction {
    /// Operator-supplied public contact page, never fetched.
    Https(String),
    /// Public x-only contact key in lowercase hex.
    PublicKey(String),
    /// Explicit public network, Peer ID and numeric server endpoint.
    DirectoryV3(Seed),
}

/// Public content only; event metadata and signature are checked elsewhere.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listing {
    /// Wire schema 1 for introductions and withdrawals, 2 for public seeds.
    pub(crate) version: u8,
    /// Whether to offer or withdraw introductions.
    pub(crate) state: State,
    /// Exclusive Unix expiry in seconds, at most one day after creation.
    pub(crate) expires_at: u64,
    /// Public name, present only on active listings.
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) label: Option<String>,
    /// Distinct advertised capabilities, required while active.
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) capabilities: Option<Vec<Capability>>,
    /// Single public reference, required while active.
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) introduction: Option<Introduction>,
}

fn present_value<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// The public revision's state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    /// The operator offers introductions until expiry.
    Active,
    /// Suppress older revisions without publishing a contact.
    Withdrawn,
}

impl Listing {
    /// Parse bounded content and enforce the proposed disclosure schema.
    ///
    /// `created_at` must be the independently verified event timestamp. This
    /// intentionally accepts an expired revision so it can suppress older data.
    pub(crate) fn parse(content: &str, created_at: u64) -> Result<Self, &'static str> {
        if content.len() > MAX_CONTENT_BYTES {
            return Err("listing content too large");
        }
        if !content.trim_start().starts_with('{') {
            return Err("expected listing object");
        }
        let listing: Self = serde_json::from_str(content).map_err(|_| "invalid listing JSON")?;
        // Serde also accepts sequence representations of structs and some
        // object representations of unit variants. The public schema does not.
        let shape: serde_json::Value =
            serde_json::from_str(content).map_err(|_| "invalid listing JSON")?;
        if shape != serde_json::to_value(&listing).map_err(|_| "invalid listing JSON")? {
            return Err("invalid listing shape");
        }
        listing.validate(created_at)?;
        Ok(listing)
    }

    fn validate(&self, created_at: u64) -> Result<(), &'static str> {
        if !matches!(self.version, 1 | 2)
            || self.expires_at <= created_at
            || self.expires_at - created_at > MAX_LIFETIME_SECONDS
        {
            return Err("invalid version or lifetime");
        }
        match self.state {
            State::Withdrawn => {
                if self.version != 1
                    || self.label.is_some()
                    || self.capabilities.is_some()
                    || self.introduction.is_some()
                {
                    return Err("withdrawal contains public details");
                }
            }
            State::Active => {
                let label = self.label.as_deref().ok_or("missing label")?;
                if label.is_empty()
                    || label.len() > MAX_LABEL_BYTES
                    || label.trim() != label
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b" _-".contains(&b))
                {
                    return Err("invalid label");
                }
                let capabilities = self.capabilities.as_ref().ok_or("missing capabilities")?;
                if capabilities.is_empty()
                    || capabilities.iter().collect::<HashSet<_>>().len() != capabilities.len()
                {
                    return Err("invalid capabilities");
                }
                let introduction = self.introduction.as_ref().ok_or("missing introduction")?;
                let is_seed = matches!(introduction, Introduction::DirectoryV3(_));
                if (self.version == 2) != is_seed
                    || capabilities.contains(&Capability::DirectoryV3) != is_seed
                    || (is_seed && capabilities.len() != 1)
                {
                    return Err("invalid directory capability");
                }
                match introduction {
                    Introduction::DirectoryV3(seed) => {
                        if !seed.valid() {
                            return Err("invalid public directory seed");
                        }
                    }
                    Introduction::PublicKey(key) => {
                        if super::wire::public_key(key).is_err()
                            || !key
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                        {
                            return Err("invalid public contact key");
                        }
                    }
                    Introduction::Https(reference) => validate_reference(reference)?,
                }
            }
        }
        Ok(())
    }
}

fn validate_reference(reference: &str) -> Result<(), &'static str> {
    if reference.len() > MAX_REFERENCE_BYTES
        || !reference.is_ascii()
        || reference.contains(['%', '@', ';', '='])
    {
        return Err("invalid introduction reference");
    }
    let url = Url::parse(reference).map_err(|_| "invalid introduction reference")?;
    let host = match url.host() {
        Some(Host::Domain(host)) => host,
        _ => return Err("introduction must use a public domain"),
    };
    if url.as_str() != reference
        || host.split('.').any(|part| {
            part.is_empty()
                || part.starts_with('-')
                || part.ends_with('-')
                || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port().is_some()
        || !host.contains('.')
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".onion")
    {
        return Err("invalid introduction reference");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_schema_rejects_disclosures_and_invalid_inputs() {
        let valid = r#"{"version":1,"state":"active","expires_at":200,"label":"Orchard","capabilities":["paired_direct_messages"],"introduction":{"type":"https","value":"https://example.org/contact"}}"#;
        assert!(Listing::parse(valid, 100).is_ok());
        for invalid in [
            valid.replace("\"version\":1", "\"version\":1,\"version\":1"),
            valid.replace("\"version\":1", "\"version\":1,\"noise_pin\":\"secret\""),
            valid.replace(
                "https://example.org/contact",
                "https://user:pass@example.org/",
            ),
            valid.replace(
                "https://example.org/contact",
                "https://example.org/?track=1",
            ),
            valid.replace("https://example.org/contact", "https://127.0.0.1/"),
            valid.replace("Orchard", "Orchard\\u202e"),
            valid.replace("https://example.org/contact", "https://example.org/p;ref=1"),
            valid.replace("https://example.org/contact", "https://hidden.onion/"),
            valid.replace("\"active\"", r#"{"active":null}"#),
            valid.replace(
                "\"type\":\"https\"",
                "\"type\":\"https\",\"type\":\"https\"",
            ),
            valid.replace("\"value\":", "\"secret\":null,\"value\":"),
            valid.replace("\"type\":\"https\"", "\"type\":\"public_key\""),
            valid.replace(
                "\"paired_direct_messages\"",
                "\"paired_direct_messages\",\"paired_direct_messages\"",
            ),
            valid.replace("\"active\"", "\"withdrawn\""),
        ] {
            assert!(Listing::parse(&invalid, 100).is_err(), "accepted {invalid}");
        }
        assert!(Listing::parse(valid, 200).is_err());
        assert!(Listing::parse(valid, 0).is_ok());
        assert!(Listing::parse(&valid.replace("200", "86401"), 0).is_err());
    }

    #[test]
    fn withdrawal_has_no_contact_fields() {
        let withdrawn = r#"{"version":1,"state":"withdrawn","expires_at":200}"#;
        assert!(Listing::parse(withdrawn, 100).is_ok());
        assert!(
            Listing::parse(&withdrawn.replace("200", "200,\"label\":\"Orchard\""), 100).is_err()
        );
        assert!(Listing::parse(&withdrawn.replace("200", "200,\"label\":null"), 100).is_err());
    }
}
