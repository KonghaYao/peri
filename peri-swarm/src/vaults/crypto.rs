use std::fmt;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::digest::{Context, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroizing;

use super::limits::{MAX_MANIFEST_BYTES, MAX_SECRET_BYTES};
use super::model::{
    CredentialDescriptor, Mount, MountIdentity, SealedCredential, SealedMount, SecretValue,
    ENVIRONMENT_VARIABLE,
};
use super::{validation, VaultError};

pub(crate) const CRYPTO_VERSION: i16 = 1;
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const KEY_ID_DOMAIN: &[u8] = b"peri.swarm.vault.key-id.v1\0";
const CREDENTIAL_DOMAIN: &[u8] = b"peri.swarm.vault.credential";
const MOUNT_DOMAIN: &[u8] = b"peri.swarm.vault.mount";

pub struct VaultKey {
    raw: Zeroizing<[u8; KEY_BYTES]>,
    id: String,
}

impl fmt::Debug for VaultKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("VaultKey(<opaque>)")
    }
}

/// 内部封套。不要在 Debug、错误或公共 DTO 中输出任何字段。
#[derive(Clone)]
pub(crate) struct Sealed {
    pub(crate) version: i16,
    pub(crate) key_id: String,
    pub(crate) nonce: Vec<u8>,
    pub(crate) ciphertext: Vec<u8>,
}

impl fmt::Debug for Sealed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Sealed(<opaque>)")
    }
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("vault cryptography unavailable")]
struct CryptoError;

impl VaultKey {
    /// 仅接受 RFC 4648 base64url 的规范无填充写法，含尾部位校验。
    pub(crate) fn parse(encoded: Zeroizing<String>) -> Result<Self, VaultError> {
        if encoded.len() != 43 {
            return Err(VaultError::KeyUnavailable);
        }
        // decode_slice 需要为最后一个 base64 量子留出空间。
        let mut decoded = Zeroizing::new([0_u8; KEY_BYTES + 1]);
        let length = URL_SAFE_NO_PAD
            .decode_slice(encoded.as_bytes(), decoded.as_mut())
            .map_err(|_| VaultError::KeyUnavailable)?;
        if length != KEY_BYTES {
            return Err(VaultError::KeyUnavailable);
        }
        let mut raw = Zeroizing::new([0_u8; KEY_BYTES]);
        raw.copy_from_slice(&decoded[..length]);
        Ok(Self::from_raw(raw))
    }

    fn from_raw(raw: Zeroizing<[u8; KEY_BYTES]>) -> Self {
        let mut hash = Context::new(&SHA256);
        hash.update(KEY_ID_DOMAIN);
        hash.update(raw.as_ref());
        let mut id = String::with_capacity(32);
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for &byte in &hash.finish().as_ref()[..16] {
            id.push(char::from(HEX[usize::from(byte >> 4)]));
            id.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        Self { raw, id }
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn seal_credential(
        &self,
        descriptor: CredentialDescriptor,
        value: &SecretValue,
    ) -> Result<SealedCredential, VaultError> {
        let result = credential_aad(self.id(), &descriptor)
            .and_then(|aad| self.seal(&aad, &value.0, MAX_SECRET_BYTES));
        Ok(SealedCredential {
            descriptor,
            sealed: result.map_err(|_| VaultError::CredentialUnavailable)?,
        })
    }

    pub(crate) fn open_credential(
        &self,
        row: &SealedCredential,
    ) -> Result<SecretValue, VaultError> {
        let plaintext = credential_aad(self.id(), &row.descriptor)
            .and_then(|aad| self.open(&row.sealed, &aad, MAX_SECRET_BYTES))
            .map_err(|_| VaultError::CredentialUnavailable)?;
        SecretValue::from_bytes(plaintext).map_err(|_| VaultError::CredentialUnavailable)
    }

    /// 密封由 Session owner 装配的有界 manifest。本层不解释网络策略或启动沙箱。
    pub fn seal_mount(
        &self,
        mount: Mount,
        identity: &MountIdentity,
        manifest: Zeroizing<Vec<u8>>,
    ) -> Result<SealedMount, VaultError> {
        let result = mount_aad(self.id(), &mount, identity)
            .and_then(|aad| self.seal(&aad, &manifest, MAX_MANIFEST_BYTES));
        Ok(SealedMount {
            mount,
            sealed: Some(result.map_err(|_| VaultError::SnapshotUnavailable)?),
        })
    }

    pub(crate) fn open_mount(
        &self,
        row: &SealedMount,
        identity: &MountIdentity,
    ) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        let sealed = row.sealed.as_ref().ok_or(VaultError::SnapshotUnavailable)?;
        mount_aad(self.id(), &row.mount, identity)
            .and_then(|aad| self.open(sealed, &aad, MAX_MANIFEST_BYTES))
            .map_err(|_| VaultError::SnapshotUnavailable)
    }

    fn seal(&self, aad: &[u8], plaintext: &[u8], limit: usize) -> Result<Sealed, CryptoError> {
        self.seal_with(aad, plaintext, limit, |nonce| {
            SystemRandom::new().fill(nonce).map_err(|_| CryptoError)
        })
    }

    fn seal_with(
        &self,
        aad: &[u8],
        plaintext: &[u8],
        limit: usize,
        fill_nonce: impl FnOnce(&mut [u8; NONCE_BYTES]) -> Result<(), CryptoError>,
    ) -> Result<Sealed, CryptoError> {
        if plaintext.is_empty() || plaintext.len() > limit {
            return Err(CryptoError);
        }
        let mut nonce = [0; NONCE_BYTES];
        fill_nonce(&mut nonce)?;
        let mut data = Zeroizing::new(Vec::with_capacity(plaintext.len() + TAG_BYTES));
        data.extend_from_slice(plaintext);
        let tag = self
            .aead()?
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut data,
            )
            .map_err(|_| CryptoError)?;
        data.extend_from_slice(tag.as_ref());
        Ok(Sealed {
            version: CRYPTO_VERSION,
            key_id: self.id.clone(),
            nonce: nonce.to_vec(),
            ciphertext: std::mem::take(&mut *data),
        })
    }

    fn open(
        &self,
        sealed: &Sealed,
        aad: &[u8],
        limit: usize,
    ) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        if sealed.version != CRYPTO_VERSION
            || sealed.key_id != self.id
            || !(TAG_BYTES + 1..=limit + TAG_BYTES).contains(&sealed.ciphertext.len())
        {
            return Err(CryptoError);
        }
        let nonce = Nonce::try_assume_unique_for_key(&sealed.nonce).map_err(|_| CryptoError)?;
        let mut data = Zeroizing::new(sealed.ciphertext.clone());
        let plaintext_len = self
            .aead()?
            .open_in_place(nonce, Aad::from(aad), &mut data)
            .map_err(|_| CryptoError)?
            .len();
        data.truncate(plaintext_len);
        Ok(data)
    }

    fn aead(&self) -> Result<LessSafeKey, CryptoError> {
        UnboundKey::new(&AES_256_GCM, self.raw.as_ref())
            .map(LessSafeKey::new)
            .map_err(|_| CryptoError)
    }
}

// 每个字段（含域、整数、列表）为 u32 BE 字节长度 + 字节；列表体为
// u32 BE 元素数 + 逐项字段；可空列表体前加 0/1，区分缺省与显式集合。
fn field(aad: &mut Vec<u8>, value: &[u8]) -> Result<(), CryptoError> {
    let len = u32::try_from(value.len()).map_err(|_| CryptoError)?;
    aad.extend_from_slice(&len.to_be_bytes());
    aad.extend_from_slice(value);
    Ok(())
}

fn header(domain: &[u8], key_id: &str) -> Result<Vec<u8>, CryptoError> {
    let mut aad = Vec::new();
    field(&mut aad, domain)?;
    field(&mut aad, &CRYPTO_VERSION.to_be_bytes())?;
    field(&mut aad, key_id.as_bytes())?;
    Ok(aad)
}

fn list_body(out: &mut Vec<u8>, values: &[String]) -> Result<(), CryptoError> {
    let len = u32::try_from(values.len()).map_err(|_| CryptoError)?;
    out.extend_from_slice(&len.to_be_bytes());
    for value in values {
        field(out, value.as_bytes())?;
    }
    Ok(())
}

fn credential_aad(key_id: &str, row: &CredentialDescriptor) -> Result<Vec<u8>, CryptoError> {
    let public = &row.public;
    let (secret_name, network) = public.auth.environment();
    let (networking_type, allowed_hosts) = network.columns();
    if row.secret_revision < 1
        || validation::vault_id(&public.vault_id).is_err()
        || validation::credential_id(&public.id).is_err()
        || validation::secret_name(secret_name).is_err()
        || validation::networking(network.clone()).as_ref() != Ok(network)
    {
        return Err(CryptoError);
    }
    let mut aad = header(CREDENTIAL_DOMAIN, key_id)?;
    for value in [&public.vault_id, &public.id, ENVIRONMENT_VARIABLE] {
        field(&mut aad, value.as_bytes())?;
    }
    field(&mut aad, &row.secret_revision.to_be_bytes())?;
    field(&mut aad, secret_name.as_bytes())?;
    field(&mut aad, networking_type.as_bytes())?;
    let mut hosts = Vec::new();
    list_body(&mut hosts, allowed_hosts)?;
    field(&mut aad, &hosts)?;
    Ok(aad)
}

fn mount_aad(
    key_id: &str,
    mount: &Mount,
    identity: &MountIdentity,
) -> Result<Vec<u8>, CryptoError> {
    validation::mount(mount).map_err(|_| CryptoError)?;
    if mount.vault_ids.is_empty() {
        return Err(CryptoError);
    }
    let mut aad = header(MOUNT_DOMAIN, key_id)?;
    for id in [
        &mount.logical_id,
        &identity.root_session_id,
        &identity.logical_env_id,
        &identity.sandbox_id,
    ] {
        if id.is_empty() || id.contains('\0') {
            return Err(CryptoError);
        }
        field(&mut aad, id.as_bytes())?;
    }
    field(&mut aad, &mount.generation.to_be_bytes())?;
    let mut ids = Vec::new();
    list_body(&mut ids, &mount.vault_ids)?;
    field(&mut aad, &ids)?;
    let mut domains = vec![u8::from(mount.allowed_domains.is_some())];
    if let Some(values) = &mount.allowed_domains {
        list_body(&mut domains, values)?;
    }
    field(&mut aad, &domains)?;
    Ok(aad)
}

#[cfg(test)]
#[path = "crypto_test.rs"]
mod tests;
