use std::str::FromStr;

use anyhow::Context;

use crate::hash_id::{Id20, Id32};

/// A parsed magnet link.
pub struct Magnet {
    id20: Option<Id20>,
    id32: Option<Id32>,
    pub trackers: Vec<String>,
    pub name: Option<String>,
    select_only: Option<Vec<usize>>,
    /// BEP 46: Ed25519 public key for mutable DHT item resolution.
    pub public_key: Option<[u8; 32]>,
    /// BEP 46: optional salt for mutable DHT item resolution.
    pub salt: Option<String>,
}

#[derive(thiserror::Error, Debug)]
pub enum MagnetError {
    #[error("magnet link has neither v1 (btih) nor v2 (btmh) info hash")]
    NoInfoHash,
}

impl Magnet {
    pub fn as_id20(&self) -> Option<Id20> {
        self.id20
    }

    pub fn as_id32(&self) -> Option<Id32> {
        self.id32
    }
    pub fn get_select_only(&self) -> Option<Vec<usize>> {
        self.select_only.clone()
    }

    /// BEP 46: return the Ed25519 public key, if present.
    pub fn as_public_key(&self) -> Option<&[u8; 32]> {
        self.public_key.as_ref()
    }

    /// BEP 46: return the optional salt, if present.
    pub fn as_salt(&self) -> Option<&str> {
        self.salt.as_deref()
    }

    pub fn from_id20(id20: Id20, trackers: Vec<String>, select_only: Option<Vec<usize>>) -> Self {
        Self {
            id20: Some(id20),
            id32: None,
            trackers,
            name: None,
            select_only,
            public_key: None,
            salt: None,
        }
    }

    pub fn new(
        id20: Option<Id20>,
        id32: Option<Id32>,
        trackers: Vec<String>,
        select_only: Option<Vec<usize>>,
    ) -> Result<Self, MagnetError> {
        if id20.is_none() && id32.is_none() {
            return Err(MagnetError::NoInfoHash);
        }
        Ok(Self {
            id20,
            id32,
            trackers,
            name: None,
            select_only,
            public_key: None,
            salt: None,
        })
    }

    /// Parse a magnet link.
    pub fn parse(url: &str) -> anyhow::Result<Magnet> {
        if url.len() == 40
            && let Ok(id20) = Id20::from_str(url)
        {
            return Ok(Magnet {
                id20: Some(id20),
                id32: None,
                name: None,
                trackers: vec![],
                select_only: None,
                public_key: None,
                salt: None,
            });
        }
        let url = url::Url::parse(url).context("magnet link must be a valid URL")?;
        if url.scheme() != "magnet" {
            anyhow::bail!("expected scheme magnet");
        }
        let mut info_hash_found = false;
        let mut id20: Option<Id20> = None;
        let mut id32: Option<Id32> = None;
        let mut name: Option<String> = None;
        let mut trackers = Vec::<String>::new();
        let mut files = Vec::<usize>::new();
        let mut public_key: Option<[u8; 32]> = None;
        let mut salt: Option<String> = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "xt" => {
                    if let Some(ih) = value.as_ref().strip_prefix("urn:btih:") {
                        let i = Id20::from_str(ih)?;
                        id20.replace(i);
                        info_hash_found = true;
                    } else if let Some(ih) = value.as_ref().strip_prefix("urn:btmh:1220") {
                        let i = Id32::from_str(ih)?;
                        id32.replace(i);
                        info_hash_found = true;
                    } else {
                        anyhow::bail!("expected xt to start with btih or btmh");
                    }
                }
                "xs" => {
                    // BEP 46: xs=urn:btpk:<64-hex-chars> -> 32-byte Ed25519 public key
                    if let Some(pk_hex) = value.as_ref().strip_prefix("urn:btpk:")
                        && pk_hex.len() == 64
                    {
                        let mut pk = [0u8; 32];
                        if hex::decode_to_slice(pk_hex, &mut pk).is_ok() {
                            public_key = Some(pk);
                            // BEP 46 magnet links may not have xt (info hash is
                            // resolved from the DHT mutable item), so mark as found.
                            info_hash_found = true;
                        }
                    }
                }
                "s" if !value.is_empty() => {
                    // BEP 46: optional salt parameter
                    salt = Some(value.into_owned());
                }
                "tr" => trackers.push(value.into()),
                "dn" if !value.is_empty() => name = Some(value.into_owned()),
                "so" => {
                    // Process 'so' values, but silently ignore any which fail parsing
                    for file_desc in value.split(',') {
                        if file_desc.is_empty() {
                            continue;
                        }
                        // Handling ranges of file indices
                        if let Some((start, end)) = file_desc.split_once('-') {
                            let maybe_start_idx: Result<usize, _> = start.parse();
                            let maybe_end_idx: Result<usize, _> = end.parse();
                            if let (Ok(start_idx), Ok(end_idx)) = (maybe_start_idx, maybe_end_idx) {
                                files.extend(start_idx..=end_idx);
                            }
                        } else {
                            // Handling single file index
                            let idx = file_desc.parse();
                            if let Ok(idx) = idx {
                                files.push(idx);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        match info_hash_found {
            true => Ok(Magnet {
                id20,
                id32,
                trackers,
                name,
                select_only: if files.is_empty() { None } else { Some(files) },
                public_key,
                salt,
            }),
            false => {
                anyhow::bail!("did not find infohash")
            }
        }
    }
}

/// Percent-encode a magnet parameter value so that `Magnet::parse` decodes it
/// back unchanged, even when it contains `&`, `#`, `+` or `%`. A space is
/// written as `%20` rather than `+`, which not every magnet parser decodes.
fn write_query_value(f: &mut std::fmt::Formatter<'_>, value: &str) -> core::fmt::Result {
    url::form_urlencoded::byte_serialize(value.as_bytes())
        .try_for_each(|s| f.write_str(if s == "+" { "%20" } else { s }))
}

impl std::fmt::Display for Magnet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "magnet:")?;
        let mut write_ampersand = {
            let mut written_so_far = 0;
            move |f: &mut std::fmt::Formatter<'_>| -> core::fmt::Result {
                if written_so_far == 0 {
                    write!(f, "?")?;
                } else {
                    write!(f, "&")?;
                }
                written_so_far += 1;
                Ok(())
            }
        };
        if let Some(id20) = self.id20 {
            write_ampersand(f)?;
            write!(f, "xt=urn:btih:{}", id20.as_string(),)?;
        }
        if let Some(id32) = self.id32 {
            write_ampersand(f)?;
            write!(f, "xt=urn:btmh:1220{}", id32.as_string(),)?;
        }
        if let Some(name) = &self.name
            && !name.is_empty()
        {
            write_ampersand(f)?;
            write!(f, "dn=")?;
            write_query_value(f, name)?;
        }
        for tracker in self.trackers.iter() {
            write_ampersand(f)?;
            write!(f, "tr=")?;
            write_query_value(f, tracker)?;
        }
        if let Some(select_only) = &self.select_only
            && !select_only.is_empty()
        {
            write_ampersand(f)?;
            write!(f, "so=")?;
            for (index, file) in select_only.iter().enumerate() {
                if index > 0 {
                    write!(f, ",")?; // Add a comma before all but the first index
                }
                write!(f, "{file}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use crate::Id20;

    use super::Magnet;

    #[test]
    fn test_parse_magnet_as_url() {
        let magnet = "magnet:?xt=urn:btih:a621779b5e3d486e127c3efbca9b6f8d135f52e5&dn=rutor.info_%D0%92%D0%BE%D0%B9%D0%BD%D0%B0+%D0%B1%D1%83%D0%B4%D1%83%D1%89%D0%B5%D0%B3%D0%BE+%2F+The+Tomorrow+War+%282021%29+WEB-DLRip+%D0%BE%D1%82+MegaPeer+%7C+P+%7C+NewComers&tr=udp://opentor.org:2710&tr=udp://opentor.org:2710&tr=http://retracker.local/announce";
        dbg!(url::Url::parse(magnet).unwrap());
    }

    #[test]
    fn test_parse_magnet_v2() {
        use super::Magnet;
        use crate::magnet::Id32;
        use std::str::FromStr;
        let magnet = "magnet:?xt=urn:btmh:1220caf1e1c30e81cb361b9ee167c4aa64228a7fa4fa9f6105232b28ad099f3a302e&dn=bittorrent-v2-test
";
        let info_hash =
            Id32::from_str("caf1e1c30e81cb361b9ee167c4aa64228a7fa4fa9f6105232b28ad099f3a302e")
                .unwrap();
        let m = Magnet::parse(magnet).unwrap();
        assert!(m.as_id32() == Some(info_hash));
    }

    #[test]
    fn test_magnet_to_string() {
        let id20 = Id20::from_str("a621779b5e3d486e127c3efbca9b6f8d135f52e5").unwrap();
        assert_eq!(
            &Magnet::from_id20(id20, Default::default(), None).to_string(),
            "magnet:?xt=urn:btih:a621779b5e3d486e127c3efbca9b6f8d135f52e5"
        );

        assert_eq!(
            &Magnet::from_id20(id20, vec!["foo".to_string(), "bar".to_string()], None).to_string(),
            "magnet:?xt=urn:btih:a621779b5e3d486e127c3efbca9b6f8d135f52e5&tr=foo&tr=bar"
        );

        assert_eq!(
            &Magnet::from_id20(id20, Default::default(), Some(vec![1, 2, 3])).to_string(),
            "magnet:?xt=urn:btih:a621779b5e3d486e127c3efbca9b6f8d135f52e5&so=1,2,3"
        );
    }

    #[test]
    fn test_magnet_to_string_round_trips_trackers_and_name() {
        let id20 = Id20::from_str("a621779b5e3d486e127c3efbca9b6f8d135f52e5").unwrap();
        let trackers = vec![
            "http://tracker.example.com/announce?passkey=abc&uid=7".to_string(),
            "http://tracker.example.net/announce?key=a+b%2Fc".to_string(),
            "udp://tracker.example.org:6969/announce#x".to_string(),
        ];
        let mut magnet = Magnet::from_id20(id20, trackers.clone(), Some(vec![0, 2]));
        magnet.name = Some("Café S01 & Extras+Bonus 100%".to_string());

        let parsed = Magnet::parse(&magnet.to_string()).unwrap();
        assert_eq!(parsed.as_id20(), Some(id20));
        assert_eq!(parsed.trackers, trackers);
        assert_eq!(parsed.name, magnet.name);
        assert_eq!(parsed.get_select_only(), Some(vec![0, 2]));
    }

    #[test]
    fn test_parse_bep46_magnet_with_public_key() {
        // BEP 46 magnet link with xs=urn:btpk:<hex-encoded-ed25519-pubkey>
        let pk_hex = "a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1";
        let magnet = format!("magnet:?xs=urn:btpk:{pk_hex}&dn=test-bep46");
        let m = Magnet::parse(&magnet).unwrap();
        assert!(m.as_public_key().is_some());
        let mut expected_pk = [0u8; 32];
        hex::decode_to_slice(pk_hex, &mut expected_pk).unwrap();
        assert_eq!(m.as_public_key().unwrap(), &expected_pk);
        assert!(m.as_id20().is_none());
        assert!(m.as_id32().is_none());
        assert_eq!(m.name.as_deref(), Some("test-bep46"));
    }

    #[test]
    fn test_parse_bep46_magnet_with_salt() {
        let pk_hex = "a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1";
        let magnet = format!("magnet:?xs=urn:btpk:{pk_hex}&s=my-salt");
        let m = Magnet::parse(&magnet).unwrap();
        assert!(m.as_public_key().is_some());
        assert_eq!(m.as_salt(), Some("my-salt"));
    }

    #[test]
    fn test_parse_bep46_magnet_with_xt_and_xs() {
        // A magnet link can have both xt (info hash) and xs (public key)
        let pk_hex = "a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1";
        let magnet = format!(
            "magnet:?xt=urn:btih:a621779b5e3d486e127c3efbca9b6f8d135f52e5&xs=urn:btpk:{pk_hex}"
        );
        let m = Magnet::parse(&magnet).unwrap();
        let id20 = Id20::from_str("a621779b5e3d486e127c3efbca9b6f8d135f52e5").unwrap();
        assert_eq!(m.as_id20(), Some(id20));
        assert!(m.as_public_key().is_some());
    }

    #[test]
    fn test_parse_bep46_invalid_public_key_length() {
        // Too short public key hex should be silently ignored
        let magnet =
            "magnet:?xs=urn:btpk:abcd&xt=urn:btih:a621779b5e3d486e127c3efbca9b6f8d135f52e5";
        let m = Magnet::parse(magnet).unwrap();
        assert!(m.as_public_key().is_none());
    }

    #[test]
    fn test_parse_bep46_no_salt() {
        let pk_hex = "a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1";
        let magnet = format!("magnet:?xs=urn:btpk:{pk_hex}");
        let m = Magnet::parse(&magnet).unwrap();
        assert!(m.as_salt().is_none());
    }
}
