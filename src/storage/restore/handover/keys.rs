use super::*;
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use std::io::Read;

const KEY: &str = "handover_signing_key";
const INVALID: &str = "handover_invalid_proof";

fn key(dir: &Path, name: &str, create: bool) -> Result<Ed25519KeyPair> {
    let root = StorageGuard::state_file(dir)?;
    if create && !database::regular_file(&dir.join(name))? {
        let pair = Ed25519KeyPair::generate().map_err(|_| KEY)?;
        let bytes = pair.to_pkcs8().map_err(|_| KEY)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        std::io::Write::write_all(&mut temp, bytes.as_ref())?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(dir.join(name))?;
        root.sync_all()?;
    }
    let mut secret = Vec::new();
    backup::private_file(&root, name, 512)?.read_to_end(&mut secret)?;
    Ed25519KeyPair::from_pkcs8(&secret).map_err(|_| KEY.into())
}

fn public(key: &Ed25519KeyPair) -> String {
    hex::encode(key.public_key().as_ref())
}

fn source_name(id: &str) -> String {
    format!(".mpa-transfer-{id}")
}

pub(in crate::storage) fn source_key(roots: &Roots, id: &str) -> Result<String> {
    Ok(public(&key(&roots.state, &source_name(id), true)?))
}

pub(in crate::storage) fn forget_source_key(roots: &Roots, id: &str) -> Result<()> {
    let path = roots.state.join(source_name(id));
    if database::regular_file(&path)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn request(digest: &str, binding: &str) -> String {
    format!("mpa-receive-v1/{digest}/{binding}")
}

// A truncated or mistyped recipient must not strand an otherwise healthy source.
pub(super) fn recipient_key<'a>(recipient: &'a str, digest: &str) -> Result<&'a str> {
    let invalid = "handover_invalid_recipient";
    let (key, rest) = recipient.split_once('.').ok_or(invalid)?;
    let (binding, signature) = rest.split_once('.').ok_or(invalid)?;
    if !valid_hex(binding, 64) || recipient.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(invalid.into());
    }
    verify(key, &request(digest, binding), signature).map_err(|_| invalid)?;
    Ok(key)
}

// The source key is anchored by the independently retained manifest digest.
// Different domains prevent using a transfer as a return, or vice versa.
fn transfer(digest: &str, recipient: &str) -> String {
    format!("mpa-handover-v1/{digest}/{recipient}")
}
fn withdrawn(proof: &str) -> String {
    format!("mpa-abandon-v1/{proof}")
}

pub(super) fn retire(
    roots: &Roots,
    pause: &Pause,
    digest: &str,
    recipient: &str,
) -> Result<String> {
    let signer = key(&roots.state, &source_name(&pause.id), false)?;
    if pause.transfer_key.as_deref() != Some(&public(&signer)) {
        return Err(KEY.into());
    }
    Ok(hex::encode(
        signer.sign(transfer(digest, recipient).as_bytes()).as_ref(),
    ))
}

fn verify(public: &str, message: &str, proof: &str) -> Result<()> {
    // Receipts reference the exact encoded proof when signing a return.
    if !valid_hex(public, 64)
        || !valid_hex(proof, 128)
        || proof.bytes().any(|b| b.is_ascii_uppercase())
    {
        return Err(INVALID.into());
    }
    UnparsedPublicKey::new(&ED25519, hex::decode(public)?)
        .verify(message.as_bytes(), &hex::decode(proof)?)
        .map_err(|_| INVALID.into())
}

pub(super) fn verify_return(receipt: &Receipt, proof: &str) -> Result<()> {
    verify(
        recipient_key(&receipt.recipient, &receipt.digest)?,
        &withdrawn(&receipt.proof),
        proof,
    )
}

impl Session {
    pub(in crate::storage::restore) fn receiver(&self, create: bool) -> Result<String> {
        let key = key(&self.dir, "receiver.key", create)?;
        let meta = self.lease.metadata()?;
        let binding = hash(&(
            &self.record.id,
            &self.record.target,
            &self.record.copy_sha256,
            meta.dev(),
            meta.ino(),
        ))?;
        let signature = key.sign(request(&self.record.digest, &binding).as_bytes());
        let recipient = format!(
            "{}.{binding}.{}",
            public(&key),
            hex::encode(signature.as_ref())
        );
        if !create && self.record.recipient.as_ref() != Some(&recipient) {
            return Err("handover_recipient_changed".into());
        }
        Ok(recipient)
    }

    pub(super) fn verify_transfer(&self, source: &Value, proof: &str) -> Result<String> {
        let issuer = source["transfer_key"]
            .as_str()
            .ok_or("handover_no_source_key")?;
        if self.record.recipient.is_none() {
            return Err("handover_no_recipient".into());
        }
        let recipient = self.receiver(false)?;
        verify(issuer, &transfer(&self.record.digest, &recipient), proof)?;
        Ok(recipient)
    }

    pub(super) fn sign_return(&self, receipt: &Receipt) -> Result<String> {
        let signer = key(&self.dir, "receiver.key", false)?;
        if public(&signer) != recipient_key(&receipt.recipient, &receipt.digest)? {
            return Err(KEY.into());
        }
        Ok(hex::encode(
            signer.sign(withdrawn(&receipt.proof).as_bytes()).as_ref(),
        ))
    }
}
