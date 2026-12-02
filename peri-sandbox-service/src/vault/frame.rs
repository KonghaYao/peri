//! Translate the private HTTP frame into SRT's inherited-FD frame.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::body::Body;
use futures::StreamExt;
use peri_sandbox_protocol::{valid_secret_name, valid_secret_value, VAULT_MAX_BODY};
use zeroize::Zeroizing;

use super::policy::{entry_id, Plan};
use super::Error;

pub(super) async fn read(body: Body) -> Result<Zeroizing<Vec<u8>>, Error> {
    tokio::time::timeout(Duration::from_secs(8), async {
        let mut frame = Zeroizing::new(Vec::with_capacity(VAULT_MAX_BODY));
        let mut stream = body.into_data_stream();
        while let Some(data) = stream.next().await {
            let data = data.map_err(|_| Error::invalid())?;
            if data.len() > VAULT_MAX_BODY - frame.len() {
                return Err(Error::too_large());
            }
            frame.extend_from_slice(&data);
        }
        Ok(frame)
    })
    .await
    .map_err(|_| Error::invalid())?
}

pub(super) fn translate(
    mut frame: &[u8],
    plan: &Plan,
) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
    fn pop<'a>(frame: &mut &'a [u8], len: usize) -> Result<&'a [u8], Error> {
        let (value, rest) = frame.split_at_checked(len).ok_or_else(Error::invalid)?;
        *frame = rest;
        Ok(value)
    }
    if pop(&mut frame, 4)? != b"PVF1" {
        return Err(Error::invalid());
    }
    let count = u16::from_be_bytes(
        pop(&mut frame, 2)?
            .try_into()
            .map_err(|_| Error::invalid())?,
    );
    if usize::from(count) != plan.credentials.len() {
        return Err(Error::invalid());
    }
    let mut values = BTreeMap::new();
    for _ in 0..count {
        let name_len = u16::from_be_bytes(
            pop(&mut frame, 2)?
                .try_into()
                .map_err(|_| Error::invalid())?,
        );
        let name = std::str::from_utf8(pop(&mut frame, usize::from(name_len))?)
            .map_err(|_| Error::invalid())?;
        let size = u32::from_be_bytes(
            pop(&mut frame, 4)?
                .try_into()
                .map_err(|_| Error::invalid())?,
        );
        let value = pop(&mut frame, size as usize)?;
        if !valid_secret_name(name)
            || !valid_secret_value(value)
            || values.insert(name, value).is_some()
        {
            return Err(Error::invalid());
        }
    }
    if !frame.is_empty() {
        return Err(Error::invalid());
    }
    if count == 0 {
        return Ok(None);
    }
    let entries = plan
        .credentials
        .iter()
        .enumerate()
        .map(|(index, credential)| {
            let value = values
                .remove(credential.name.as_str())
                .ok_or_else(Error::invalid)?;
            Ok((entry_id(index), value))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let len = 8 + entries
        .iter()
        .map(|(id, value)| 6 + id.len() + value.len())
        .sum::<usize>();
    let mut out = Zeroizing::new(Vec::with_capacity(4 + len));
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.extend_from_slice(b"SRTS1\n");
    out.extend_from_slice(&count.to_be_bytes());
    for (id, value) in entries {
        out.extend_from_slice(&(id.len() as u16).to_be_bytes());
        out.extend_from_slice(id.as_bytes());
        out.extend_from_slice(&(value.len() as u32).to_be_bytes());
        out.extend_from_slice(value);
    }
    Ok(Some(out))
}
