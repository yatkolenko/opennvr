//! Bounded, authenticated login tickets. The archive index has no session
//! dependency. Losing this file only requires a new sign-in.
use super::{Store, id, private_file, write_new};
use anyhow::{Result, ensure};
use chacha20poly1305::aead::{Aead, Payload};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io::Read};

const REGISTRY: &str = "secrets/sessions.bin";
// Distinct from the camera IDs authenticated by the same device key.
const AAD: &[u8] = b"OpenNVR remembered sessions v1";
const MAX_BYTES: u64 = 256 * 1024;
pub(crate) const MAX_TICKETS: usize = 96;

pub(crate) type Key = [u8; 32];

#[derive(Serialize, Deserialize)]
pub(crate) struct Ticket {
    pub key: Key,
    pub name: String,
    pub csrf: String,
    pub until: i64,
    pub account: Key,
}

// Include the salted password hash, role and camera grants. An older copy of
// the registry cannot restore privileges after a change or name reuse.
pub(crate) fn account(hash: &str, admin: bool, cameras: &str) -> Key {
    Sha256::new()
        .chain_update(hash.as_bytes())
        .chain_update([u8::from(admin)])
        .chain_update(cameras.as_bytes())
        .finalize()
        .into()
}

impl Store {
    pub(crate) fn tickets(&self) -> Result<Vec<Ticket>> {
        let path = self.root.join(REGISTRY);
        if !path.try_exists()? {
            return Ok(vec![]);
        }
        let mut bytes = vec![];
        private_file(&path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!((40..=MAX_BYTES).contains(&(bytes.len() as u64)));
        let data = self
            .cipher
            .decrypt(
                bytes[..24].into(),
                Payload {
                    aad: AAD,
                    msg: &bytes[24..],
                },
            )
            .map_err(|_| anyhow::anyhow!("invalid session registry"))?;
        let tickets: Vec<Ticket> = serde_json::from_slice(&data)?;
        ensure!(tickets.len() <= MAX_TICKETS);
        Ok(tickets)
    }

    pub(crate) fn save_tickets(&self, tickets: &[&Ticket]) -> Result<()> {
        let dir = self.root.join("secrets");
        ensure!(self.ready() && !dir.is_symlink() && dir.is_dir());
        ensure!(tickets.len() <= MAX_TICKETS);
        let mut bytes = vec![0; 24];
        OsRng.fill_bytes(&mut bytes);
        let message = self
            .cipher
            .encrypt(
                bytes.as_slice().into(),
                Payload {
                    aad: AAD,
                    msg: &serde_json::to_vec(tickets)?,
                },
            )
            .map_err(|_| anyhow::anyhow!("session encryption failed"))?;
        bytes.extend(message);
        ensure!(bytes.len() as u64 <= MAX_BYTES);
        let temp = dir.join(id());
        write_new(&temp, &bytes)?;
        if let Err(e) = fs::rename(&temp, self.root.join(REGISTRY)) {
            let _ = fs::remove_file(temp);
            return Err(e.into());
        }
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    }
}
