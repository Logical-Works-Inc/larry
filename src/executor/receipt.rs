//! Signed receipts over a run's report (larry#86, ADR 0006).
//!
//! The body `larry exec` prints (task id, task digest, every command's result,
//! the diff, the denials and the verdict) is the run's journal. It is sealed
//! once, at the end of the run, with `lgwks_std::sign`: ed25519 over [`TAG`]
//! and the BLAKE3 of the body's RFC 8785 bytes, which [`super::canon`] writes
//! for the seal and for the verifier alike. A verifier takes the canonical
//! bytes of the report without its `receipt` member, checks the seal under the
//! key it trusts, and only then reads them into a value tree and re-derives the
//! verdict, so a seal over a success claim the results contradict is refused
//! too, and a report nobody trusted sealed never becomes a tree (larry#503).

use lgwks_macros::Error;
use lgwks_std::json::{self, Value};
use lgwks_std::sign::{self, PublicKey, SecretKey, Signature};

use super::canon;
use super::proof;
use super::workspace::DIFF_LIMIT;

/// Domain tag: a seal over a Larry receipt never verifies as any other record.
const TAG: &[u8] = b"larry.receipt.v1";

/// The one signature algorithm a receipt names.
const ALGORITHM: &str = "ed25519";

/// The report member that carries the receipt.
pub(crate) const RECEIPT: &str = "receipt";

/// The report member that carries the verdict.
const ACCEPTED: &str = "accepted";

/// The report member that says the diff is not the whole change (larry#206).
const DIFF_TRUNCATED: &str = "diff_truncated";

/// The report member that says the task's whole-task deadline spent before the run finished
/// (larry#439): it names the deadline beside the results, and a report carrying it is never
/// accepted, because commands already ran that no verdict watched.
const DEADLINE_PASSED: &str = "deadline_passed";

/// The report member that says which key id sealed the report (larry#211): a
/// rotated key verifies old receipts by id and seals new ones under the new id.
pub(crate) const KEY_ID: &str = "kid";

/// Largest report `verify` reads, in bytes (256 MiB). A report holds at most 16
/// commands with 1 MiB of stdout and 1 MiB of stderr each, plus a 1 MiB diff:
/// 33 MiB of text. JSON spends at most six bytes on one control byte, so the
/// largest honest report is under 199 MiB.
pub const MAX_REPORT_BYTES: usize = 268_435_456;

/// Largest `receipt` member, in canonical bytes. One names an algorithm, a key, a key id and a
/// signature, under 300 bytes; it is read into a tree before anything is trusted.
pub(super) const MAX_RECEIPT_BYTES: usize = 4_096;

/// Why a receipt was refused. A refused receipt is never a success.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ReceiptError {
    /// The report exceeded [`MAX_REPORT_BYTES`].
    #[error("receipt report is too large ({len} bytes)")]
    TooLarge {
        /// Report length in bytes.
        len: usize,
    },
    /// The report was not UTF-8.
    #[error("receipt report is not UTF-8: {0}")]
    NotUtf8(#[source] std::str::Utf8Error),
    /// The report was not JSON.
    #[error("receipt report is not valid JSON: {0}")]
    Malformed(#[source] json::Error),
    /// The report was not a JSON object.
    #[error("receipt report is not a JSON object")]
    NotAnObject,
    /// The report carried no receipt.
    #[error("receipt is missing from the report")]
    MissingReceipt,
    /// The `receipt` member exceeded its bound.
    #[error("receipt member is too large ({len} bytes)")]
    OversizeReceipt {
        /// Its canonical length in bytes.
        len: usize,
    },
    /// The receipt named an algorithm other than ed25519.
    #[error("receipt algorithm is not ed25519")]
    BadAlgorithm,
    /// The receipt named no key.
    #[error("receipt names no key")]
    MissingKey,
    /// The key was not 64 hex characters.
    #[error("receipt key is not a 64-hex ed25519 public key: {0}")]
    KeyNotHex(#[source] lgwks_std::hex::DecodeError),
    /// The key's 32 bytes do not encode an ed25519 point.
    #[error("receipt key is not a 64-hex ed25519 public key: {0}")]
    KeyNotPoint(#[source] sign::KeyError),
    /// The receipt was sealed under a key the verifier does not trust.
    #[error("receipt is sealed under an untrusted key")]
    UntrustedKey,
    /// The receipt named no signature.
    #[error("receipt names no signature")]
    MissingSignature,
    /// The receipt's key id is not a positive integer.
    #[error("receipt key id is not a positive integer")]
    BadKeyId,
    /// The signature was not 128 hex characters.
    #[error("receipt signature is not 128 hex characters: {0}")]
    SignatureNotHex(#[source] lgwks_std::hex::DecodeError),
    /// The seal does not match the report: a byte of it changed.
    #[error("receipt does not match the report: it was altered: {0}")]
    Mismatch(#[source] sign::VerifyError),
    /// The sealed verdict or proof strength contradicts the sealed evidence, or the report
    /// names no task.
    #[error("receipt verdict contradicts the sealed results or names no task")]
    Inconsistent,
    /// The receipt claims accepted over a diff it says it cut (larry#206).
    #[error("receipt claims accepted over a truncated diff")]
    TruncatedDiffAccepted,
}

/// What a verified receipt says about its run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Verdict {
    /// Whether the run was accepted: no denial, a diff, every command passed, the repo's
    /// proof floor met.
    accepted: bool,
    /// The run's task id.
    task_id: String,
    /// The proof strength the sealed evidence shows, when the run carries one (larry#701).
    proof: Option<Value>,
}

impl Verdict {
    /// Whether the run was accepted.
    #[must_use]
    pub const fn accepted(&self) -> bool {
        self.accepted
    }

    /// The run's task id.
    #[must_use]
    pub fn task_id(&self) -> &str {
        self.task_id.as_str()
    }

    /// The proof strength the sealed evidence shows, derived again by the verifier.
    #[must_use]
    pub const fn proof(&self) -> Option<&Value> {
        self.proof.as_ref()
    }
}

/// Whether a report body is an accepted run: no denial, a diff that is the whole change, at
/// least one command, every command exited 0 inside its timeout, no spent deadline, and a
/// proof at least its repo's floor (larry#711).
/// Anything missing or mistyped is not, a report that ran no command checked nothing
/// (larry#395), and a report whose deadline spent is never accepted even when every result it
/// kept passed, because the verdict watched only part of the run (larry#439).
#[must_use]
fn acceptance(body: &Value) -> bool {
    let none_denied = body
        .get("denied")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    let has_diff = body.get("diff").is_some_and(Value::is_string);
    let whole_diff = !diff_cut(body);
    let no_deadline = body.get(DEADLINE_PASSED).is_none();
    let all_passed = body
        .get("results")
        .and_then(Value::as_array)
        .is_some_and(|results| !results.is_empty() && results.iter().all(passed));
    none_denied && has_diff && whole_diff && no_deadline && all_passed && proof::met(body)
}

/// Whether the sealed diff is not the whole change (larry#206). A report that carries
/// `diff_truncated` says so. One sealed before the member existed is cut only when its diff
/// reaches the limit, because its length cannot show whether anything was dropped. A member
/// that is not a boolean is cut: the refusal fails closed.
#[must_use]
pub(super) fn diff_cut(body: &Value) -> bool {
    match body.get(DIFF_TRUNCATED) {
        None => body
            .get("diff")
            .and_then(Value::as_str)
            .is_none_or(|diff| diff.len() >= DIFF_LIMIT),
        Some(member) => member.as_bool() != Some(false),
    }
}

/// Whether one command result exited 0 inside its timeout and past none of its limits.
pub(super) fn passed(result: &Value) -> bool {
    result.get("exit_code").and_then(Value::as_i64) == Some(0)
        && result.get("timed_out").and_then(Value::as_bool) == Some(false)
        && within_limits(result)
}

/// Whether a result passed no limit (larry#499): one sealed before the member existed names
/// none, and a member that does not say its list is not within them.
fn within_limits(result: &Value) -> bool {
    result.get("limits").is_none_or(|limits| {
        limits
            .get("exceeded")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    })
}

/// Seals a report body: inserts its derived verdict, then the receipt over both.
/// Returns the sealed report and the verdict. A body that is not an object
/// gets no receipt and is never accepted.
#[must_use]
pub(crate) fn seal(mut body: Value, key: &SecretKey, key_id: i64) -> (Value, bool) {
    proof::stamp(&mut body);
    let accepted = acceptance(&body);
    let Some(object) = body.as_object_mut() else {
        return (body, false);
    };
    object.insert(ACCEPTED.to_owned(), Value::Bool(accepted));
    // A body with no canonical form (an object past the member bound the verifier reads) is
    // left unsealed and unaccepted: no verifier could check a seal over it.
    let Ok(signed) = canon::canonical(&body.to_string(), Some(RECEIPT)) else {
        if let Some(object) = body.as_object_mut() {
            object.insert(ACCEPTED.to_owned(), Value::Bool(false));
        }
        return (body, false);
    };
    let signature = sign::sign(key, TAG, &signed.bytes);
    let receipt = json::json!({
        "alg": ALGORITHM,
        "key": lgwks_std::hex::encode(key.public_key().to_bytes()),
        "kid": key_id,
        "signature": lgwks_std::hex::encode(signature.to_bytes()),
    });
    if let Some(sealed) = body.as_object_mut() {
        sealed.insert(RECEIPT.to_owned(), receipt);
    }
    (body, accepted)
}

/// The key id a sealed report names: what `seal` writes as `kid`, or 1 for a
/// report sealed before key ids existed. Refuses a mistyped member rather than
/// guessing which key sealed it. Every other member is read past, so asking which
/// key to look up builds no tree of the report (larry#503).
pub(crate) fn key_id_of(bytes: &[u8]) -> Result<i64, ReceiptError> {
    let held = canon::member(text_of(bytes)?, RECEIPT).map_err(ReceiptError::Malformed)?;
    match receipt_member(held)?.get(KEY_ID) {
        None => Ok(1),
        Some(member) => member
            .as_i64()
            .filter(|id| *id >= 1)
            .ok_or(ReceiptError::BadKeyId),
    }
}

/// The text of a report within [`MAX_REPORT_BYTES`].
fn text_of(bytes: &[u8]) -> Result<&str, ReceiptError> {
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(ReceiptError::TooLarge { len: bytes.len() });
    }
    std::str::from_utf8(bytes).map_err(ReceiptError::NotUtf8)
}

/// The `receipt` member `held` apart from its report, read into a tree once its size is known.
fn receipt_member(held: Option<Vec<u8>>) -> Result<Value, ReceiptError> {
    let held = held.ok_or(ReceiptError::MissingReceipt)?;
    if held.len() > MAX_RECEIPT_BYTES {
        return Err(ReceiptError::OversizeReceipt { len: held.len() });
    }
    json::from_slice(&held).map_err(ReceiptError::Malformed)
}

/// What a run seals under: the tenant's active receipt key id and secret.
#[derive(Clone, Copy)]
pub(crate) struct Seal<'seal> {
    /// The key id the receipt names.
    pub(crate) id: i64,
    /// The secret that seals.
    pub(crate) key: &'seal SecretKey,
}

/// Parses a public key from its 64 hex characters.
pub(crate) fn parse_public_key(text: &str) -> Result<PublicKey, ReceiptError> {
    let mut bytes = [0_u8; 32];
    lgwks_std::hex::decode_into(text, &mut bytes).map_err(ReceiptError::KeyNotHex)?;
    PublicKey::from_bytes(bytes).map_err(ReceiptError::KeyNotPoint)
}

/// Parses a signature from its 128 hex characters.
fn parse_signature(text: &str) -> Result<Signature, ReceiptError> {
    let mut bytes = [0_u8; 64];
    lgwks_std::hex::decode_into(text, &mut bytes).map_err(ReceiptError::SignatureNotHex)?;
    Ok(Signature::from_bytes(bytes))
}

/// Verifies a printed report against the key the caller trusts.
pub fn verify(bytes: &[u8], trusted: &PublicKey) -> Result<Verdict, ReceiptError> {
    // The sealed bytes are the canonical form of every member but the receipt.
    let sealed =
        canon::canonical(text_of(bytes)?, Some(RECEIPT)).map_err(ReceiptError::Malformed)?;
    if sealed.bytes.first() != Some(&b'{') {
        return Err(ReceiptError::NotAnObject);
    }
    let receipt = receipt_member(sealed.apart)?;
    if receipt.get("alg").and_then(Value::as_str) != Some(ALGORITHM) {
        return Err(ReceiptError::BadAlgorithm);
    }
    let key = parse_public_key(
        receipt
            .get("key")
            .and_then(Value::as_str)
            .ok_or(ReceiptError::MissingKey)?,
    )?;
    if key != *trusted {
        return Err(ReceiptError::UntrustedKey);
    }
    let signature = parse_signature(
        receipt
            .get("signature")
            .and_then(Value::as_str)
            .ok_or(ReceiptError::MissingSignature)?,
    )?;
    sign::verify_strict(trusted, TAG, &sealed.bytes, &signature).map_err(ReceiptError::Mismatch)?;
    // The verdict is derived from the bytes the seal covers, never from the text as presented.
    let body = json::from_slice::<Value>(&sealed.bytes).map_err(ReceiptError::Malformed)?;
    let accepted = acceptance(&body);
    let claimed = body.get(ACCEPTED).and_then(Value::as_bool);
    if claimed == Some(true) && diff_cut(&body) {
        return Err(ReceiptError::TruncatedDiffAccepted);
    }
    if claimed != Some(accepted) || !proof::consistent(&body) {
        return Err(ReceiptError::Inconsistent);
    }
    let task_id = body
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or(ReceiptError::Inconsistent)?
        .to_owned();
    Ok(Verdict {
        accepted,
        task_id,
        proof: proof::strength(&body).cloned(),
    })
}

#[cfg(test)]
use lgwks_std::seeded::Seeded;

/// A signing key whose seed `stream` draws, shared by the receipt simulations.
#[cfg(test)]
pub(super) fn seeded_key(stream: &mut Seeded) -> SecretKey {
    let mut seed = [0_u8; 32];
    for byte in &mut seed {
        *byte = stream.next_u64().to_le_bytes()[0];
    }
    SecretKey::from_seed(seed)
}

#[cfg(test)]
#[path = "receipt_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "receipt_deadline_tests.rs"]
mod deadline_tests;
