//! Directory rows, native UI messages and transfer journals store UTF-8 strings.
//! Keep every valid filename literal. A NUL (illegal in a filesystem name) and
//! two lowercase hex digits identify one non-UTF-8 byte. Separators stay literal
//! so parent navigation and basename extraction work without decoding a label.
use std::fmt::Write;

use iterm_core::sftp::protocol::SftpString;

use crate::i18n::tr;

/// Encode NUL-free SFTP wire bytes for storage in a directory row or journal.
pub fn remote_path_id(raw: &[u8]) -> Result<String, String> {
    if raw.contains(&0) {
        return Err(tr("files-invalid-path"));
    }
    let mut path = String::with_capacity(raw.len());
    for chunk in raw.utf8_chunks() {
        path.push_str(chunk.valid());
        for byte in chunk.invalid() {
            write!(path, "\0{byte:02x}").expect("writing to a String");
        }
    }
    Ok(path)
}

/// Decode a stored identity at the SFTP boundary. Only invalid UTF-8 bytes
/// have an escaped representation, including when reading persisted paths.
pub fn remote_path_bytes(path: &str) -> Result<SftpString, String> {
    if !path.contains('\0') {
        return Ok(path.into());
    }
    let mut raw = Vec::with_capacity(path.len());
    let mut parts = path.split('\0');
    raw.extend_from_slice(parts.next().unwrap_or_default().as_bytes());
    for part in parts {
        let hex = part.get(..2).ok_or_else(|| tr("files-invalid-path"))?;
        let byte = u8::from_str_radix(hex, 16).map_err(|_| tr("files-invalid-path"))?;
        if byte < 0x80 {
            return Err(tr("files-invalid-path"));
        }
        raw.push(byte);
        raw.extend_from_slice(&part.as_bytes()[2..]);
    }
    if remote_path_id(&raw)? != path {
        return Err(tr("files-invalid-path"));
    }
    Ok(raw.into())
}

/// A readable presentation of an opaque remote path or component. Use the
/// original identity for every request, even when another row has this label.
pub fn display_remote_path(path: &str) -> String {
    let mut parts = path.split('\0');
    let mut label = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        if let Some((byte, rest)) = part.split_at_checked(2) {
            write!(label, "⟨{byte}⟩{rest}").expect("writing to a String");
        }
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_round_trip_utf8_and_individual_legacy_bytes() {
        for byte in 1..=255 {
            let raw = [b'x', byte, b'y'];
            let id = remote_path_id(&raw).unwrap();
            assert_eq!(remote_path_bytes(&id).unwrap().as_bytes(), raw);
        }
        let literal = "草稿 ⟨ff⟩ %ff �";
        assert_eq!(remote_path_id(literal.as_bytes()).unwrap(), literal);
        assert_eq!(display_remote_path(literal), literal);
        let legacy = remote_path_id(b"notes-\xff").unwrap();
        assert_eq!(display_remote_path(&legacy), "notes-⟨ff⟩");
        assert_ne!(legacy, display_remote_path(&legacy));
    }

    #[test]
    fn only_canonical_ids_decode() {
        assert!(remote_path_id(b"bad\0name").is_err());
        for id in ["\0", "\0f", "\0xy", "\0FF", "\x002f", "\x0000", "\0c3\0a9"] {
            assert!(remote_path_bytes(id).is_err(), "{id:?}");
        }
    }
}
