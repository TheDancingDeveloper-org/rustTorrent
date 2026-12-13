//! Peer client identification: a human-readable client name from the peer's
//! BEP 10 extended-handshake `v` field, or decoded from its 20-byte peer id
//! (Azureus-style `-XXYYYY-` and Shadow-style `XYYY--`).

/// Name of the client behind a peer. The extended-handshake `v` string wins
/// when the peer sent one; otherwise the peer id is decoded. Returns an empty
/// string when nothing is known.
pub fn client_name(ext_version: Option<&str>, peer_id: Option<&[u8; 20]>) -> String {
    if let Some(v) = ext_version.map(str::trim).filter(|v| !v.is_empty()) {
        return v.chars().filter(|c| !c.is_control()).take(64).collect();
    }
    peer_id.map(decode_peer_id).unwrap_or_default()
}

/// The client prefix bytes of a peer id, printable for display
/// (`peer_id_client` in WebUI API v2), e.g. `-TR4050-`.
pub fn peer_id_prefix(peer_id: &[u8; 20]) -> String {
    let end = if peer_id[0] == b'-' {
        peer_id[1..]
            .iter()
            .position(|&b| b == b'-')
            .map(|p| p + 2)
            .unwrap_or(8)
            .min(12)
    } else {
        8
    };
    peer_id[..end]
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '.' })
        .collect()
}

fn azureus_name(code: &[u8]) -> Option<&'static str> {
    Some(match code {
        b"7T" => "aTorrent",
        b"AG" | b"A~" => "Ares",
        b"AR" => "Arctic",
        b"AT" => "Artemis",
        b"AX" => "BitPump",
        b"AZ" => "Vuze",
        b"BB" => "BitBuddy",
        b"BC" => "BitComet",
        b"BE" => "Baretorrent",
        b"BF" => "Bitflu",
        b"BI" => "BiglyBT",
        b"BL" => "BitCometLite",
        b"BT" => "BitTorrent",
        b"BW" => "BitWombat",
        b"CD" => "Enhanced CTorrent",
        b"DE" => "Deluge",
        b"EB" => "EBit",
        b"FD" => "Free Download Manager",
        b"FG" => "FlashGet",
        b"FL" => "Folx",
        b"FW" => "FrostWire",
        b"FX" => "Freebox BitTorrent",
        b"HL" => "Halite",
        b"KG" => "KGet",
        b"KT" => "KTorrent",
        b"LH" => "LH-ABC",
        b"LT" => "libtorrent",
        b"lt" => "libTorrent (Rakshasa)",
        b"MG" => "MediaGet",
        b"MO" => "MonoTorrent",
        b"NX" => "Net Transport",
        b"PI" => "PicoTorrent",
        b"qB" => "qbit",
        b"QD" => "QQDownload",
        b"RT" => "rtbit",
        b"rq" => "rqbit",
        b"SD" => "Thunder",
        b"SZ" => "Shareaza",
        b"TB" => "Torch",
        b"TL" => "Tribler",
        b"TR" => "Transmission",
        b"TT" => "TuoTu",
        b"UM" => "µTorrent Mac",
        b"UT" => "µTorrent",
        b"UW" => "µTorrent Web",
        b"WD" => "WebTorrent Desktop",
        b"WW" => "WebTorrent",
        b"XL" => "Xunlei",
        b"XX" => "Xtorrent",
        b"ZT" => "ZipTorrent",
        _ => return None,
    })
}

fn shadow_name(code: u8) -> Option<&'static str> {
    Some(match code {
        b'A' => "ABC",
        b'O' => "Osprey Permaseed",
        b'Q' => "BTQueue",
        b'R' => "Tribler",
        b'S' => "Shadow",
        b'T' => "BitTornado",
        b'U' => "UPnP NAT Bit Torrent",
        _ => return None,
    })
}

fn shadow_digit(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some(u32::from(b - b'0')),
        b'A'..=b'Z' => Some(u32::from(b - b'A') + 10),
        b'a'..=b'z' => Some(u32::from(b - b'a') + 36),
        b'.' => Some(62),
        b'-' => Some(63),
        _ => None,
    }
}

/// Decode a client name and version from a peer id. Unknown styles yield an
/// empty string.
pub fn decode_peer_id(id: &[u8; 20]) -> String {
    // Azureus style: -XXVVVV-
    if id[0] == b'-' && id[7] == b'-' {
        let code = &id[1..3];
        let ver = &id[3..7];
        if !ver.iter().all(|b| b.is_ascii_alphanumeric()) {
            return String::new();
        }
        let name = match azureus_name(code) {
            Some(n) => n.to_string(),
            None if code.iter().all(u8::is_ascii_alphanumeric) => {
                String::from_utf8_lossy(code).into_owned()
            }
            None => return String::new(),
        };
        return format!("{name} {}", azureus_version(code, ver));
    }
    // Mainline: M4-3-6--
    if id[0] == b'M' && id[1].is_ascii_digit() {
        let tail: String = id[1..8]
            .iter()
            .take_while(|&&b| b.is_ascii_digit() || b == b'-')
            .map(|&b| b as char)
            .collect();
        let ver = tail.trim_end_matches('-').replace('-', ".");
        return format!("Mainline {ver}");
    }
    // Shadow style: XVVV-- (version digits, then dashes).
    if let Some(name) = shadow_name(id[0])
        && id[4] == b'-'
        && id[5] == b'-'
    {
        let ver: Vec<String> = id[1..4]
            .iter()
            .filter_map(|&b| shadow_digit(b))
            .map(|d| d.to_string())
            .collect();
        if ver.len() == 3 {
            return format!("{name} {}", ver.join("."));
        }
    }
    String::new()
}

fn azureus_version(code: &[u8], ver: &[u8]) -> String {
    let c = |i: usize| ver[i] as char;
    match code {
        // Transmission: -TR2840- = 2.84, -TR4050- = 4.0.5
        b"TR" => {
            if ver[0] == b'0' {
                format!("0.{}", String::from_utf8_lossy(&ver[2..]))
            } else if ver[0] >= b'3' {
                format!("{}.{}.{}", c(0), c(1), c(2))
            } else {
                format!("{}.{}{}", c(0), c(1), c(2))
            }
        }
        // µTorrent: -UT355W- = 3.5.5 (last byte is a build tag)
        b"UT" | b"UM" | b"UW" => format!("{}.{}.{}", c(0), c(1), c(2)),
        // qBittorrent: -qB4630- = 4.6.3; letter digits stand for 10+
        _ => {
            let d = |b: u8| -> String {
                match b {
                    b'0'..=b'9' => (b - b'0').to_string(),
                    b'A'..=b'Z' => (u32::from(b - b'A') + 10).to_string(),
                    b'a'..=b'z' => (u32::from(b - b'a') + 10).to_string(),
                    _ => String::new(),
                }
            };
            if ver[3] == b'0' {
                format!("{}.{}.{}", d(ver[0]), d(ver[1]), d(ver[2]))
            } else {
                format!("{}.{}.{}.{}", d(ver[0]), d(ver[1]), d(ver[2]), d(ver[3]))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(prefix: &[u8]) -> [u8; 20] {
        let mut out = [b'x'; 20];
        out[..prefix.len()].copy_from_slice(prefix);
        out
    }

    #[test]
    fn azureus_style() {
        assert_eq!(decode_peer_id(&id(b"-qB4630-")), "qbit 4.6.3");
        assert_eq!(decode_peer_id(&id(b"-TR4050-")), "Transmission 4.0.5");
        assert_eq!(decode_peer_id(&id(b"-TR2940-")), "Transmission 2.94");
        assert_eq!(decode_peer_id(&id(b"-UT355W-")), "µTorrent 3.5.5");
        assert_eq!(decode_peer_id(&id(b"-LT2010-")), "libtorrent 2.0.1");
        assert_eq!(decode_peer_id(&id(b"-DE13F0-")), "Deluge 1.3.15");
        assert_eq!(decode_peer_id(&id(b"-ZZ1000-")), "ZZ 1.0.0");
    }

    #[test]
    fn shadow_and_mainline() {
        assert_eq!(decode_peer_id(&id(b"T03I--")), "BitTornado 0.3.18");
        assert_eq!(decode_peer_id(&id(b"M7-4-3--")), "Mainline 7.4.3");
        assert_eq!(decode_peer_id(&[0u8; 20]), "");
    }

    #[test]
    fn ext_handshake_wins() {
        let pid = id(b"-qB4630-");
        assert_eq!(
            client_name(Some("Deluge 2.1.1"), Some(&pid)),
            "Deluge 2.1.1"
        );
        assert_eq!(client_name(Some("  "), Some(&pid)), "qbit 4.6.3");
        assert_eq!(client_name(None, None), "");
    }

    #[test]
    fn prefix() {
        assert_eq!(peer_id_prefix(&id(b"-qB4630-")), "-qB4630-");
        assert_eq!(peer_id_prefix(&id(b"M7-4-3--")), "M7-4-3--");
    }
}
