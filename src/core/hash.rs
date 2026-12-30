use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// Lowercase hex BLAKE3 digest of `bytes`.
pub fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Hash a reader without loading the whole stream into memory.
pub fn hash_reader<R: Read>(mut reader: R) -> io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Hash a file and return `(hash, size_in_bytes)` from the same read pass.
pub fn hash_file_with_size(path: &Path) -> io::Result<(String, u64)> {
    let mut reader = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut size = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hasher.update(&buf[..n]);
    }
    Ok((hasher.finalize().to_hex().to_string(), size))
}

pub fn is_valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_stable_and_validated() {
        let h = hash_bytes(b"hello");
        assert_eq!(h, blake3::hash(b"hello").to_hex().to_string());
        assert!(is_valid_hash(&h));
        assert!(!is_valid_hash(&h.to_uppercase()));
        assert!(!is_valid_hash("abc"));
        assert!(!is_valid_hash(&"g".repeat(64)));
    }
}
