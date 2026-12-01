use std::collections::BTreeSet;

use bytes::Bytes;
use zeroize::Zeroizing;

use super::super::vault_wire::MAX_BODY;
use crate::actor::vault_mount::{VaultBridgeError, VaultStart};
use crate::vaults::{limits::MAX_MOUNT_CREDENTIALS, validation};

struct Frame(Zeroizing<Vec<u8>>);

impl AsRef<[u8]> for Frame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

pub(super) fn encode(payload: VaultStart<'_>) -> Result<Bytes, VaultBridgeError> {
    encode_entries(
        payload
            .credentials()
            .map(|(spec, value)| (spec.name.as_str(), value)),
        payload.plan.inject_hosts.len(),
    )
}

fn encode_entries<'a>(
    entries: impl Iterator<Item = (&'a str, &'a [u8])>,
    count: usize,
) -> Result<Bytes, VaultBridgeError> {
    let invalid = VaultBridgeError::Unavailable;
    if count > MAX_MOUNT_CREDENTIALS {
        return Err(invalid);
    }
    let entries: Vec<_> = entries.take(count + 1).collect();
    if entries.len() != count {
        return Err(invalid);
    }
    let mut names = BTreeSet::new();
    let mut size = 6;
    for &(name, value) in &entries {
        validation::secret_name(name).map_err(|_| invalid)?;
        validation::secret_value(value).map_err(|_| invalid)?;
        if !names.insert(name) {
            return Err(invalid);
        }
        size += 2 + name.len() + 4 + value.len();
    }
    if size > MAX_BODY {
        return Err(invalid);
    }
    // 不扩容、不复制给另一个分配；最后一个 HTTP 引用释放时擦除帧。
    let mut frame = Zeroizing::new(Vec::with_capacity(size));
    frame.extend_from_slice(b"PVF1");
    frame.extend_from_slice(&(count as u16).to_be_bytes());
    for (name, value) in entries {
        frame.extend_from_slice(&(name.len() as u16).to_be_bytes());
        frame.extend_from_slice(name.as_bytes());
        frame.extend_from_slice(&(value.len() as u32).to_be_bytes());
        frame.extend_from_slice(value);
    }
    Ok(Bytes::from_owner(Frame(frame)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vaults::limits::MAX_SECRET_BYTES;

    #[test]
    fn encodes_empty_and_full_frames_with_big_endian_lengths() {
        let empty = encode_entries(std::iter::empty(), 0).unwrap();
        assert_eq!(&empty[..], b"PVF1\0\0");

        let names: Vec<_> = (0..MAX_MOUNT_CREDENTIALS)
            .map(|i| format!("FIXTURE_{i:02}"))
            .collect();
        let generated = Zeroizing::new(vec![b'A'; MAX_SECRET_BYTES]);
        let full = encode_entries(
            names
                .iter()
                .map(|name| (name.as_str(), generated.as_slice())),
            names.len(),
        )
        .unwrap();
        assert_eq!(&full[..6], b"PVF1\0\x20");
        assert_eq!(&full[6..22], b"\0\x0aFIXTURE_00\0\0\x20\0");
        assert_eq!(
            full.len(),
            6 + MAX_MOUNT_CREDENTIALS * (16 + MAX_SECRET_BYTES)
        );
        assert!(full.len() <= MAX_BODY);
    }

    #[test]
    fn rejects_wrong_count_duplicate_names_and_out_of_bounds_values() {
        let oversized = Zeroizing::new(vec![b'A'; MAX_SECRET_BYTES + 1]);
        assert!(encode_entries(std::iter::empty(), MAX_MOUNT_CREDENTIALS + 1).is_err());
        assert!(encode_entries(std::iter::empty(), 1).is_err());
        assert!(encode_entries([("FIXTURE", &b"A"[..]); 2].into_iter(), 2).is_err());
        assert!(encode_entries(std::iter::once(("FIXTURE", oversized.as_slice())), 1).is_err());
    }
}
