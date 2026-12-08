//! `GET` and `POST /t/{tenant}/receipts` and `POST /t/{tenant}/receipts/read`: a tenant
//! lists and reads its own kept sealed reports (larry#836, ADR 0237).
//!
//! Both are asks of the one [`super::submit`] door, run on its command pool, so a read
//! holds no tenant's worker. The ledger's report rows are the record and are queried as
//! they are: no second table is kept, so a restart loses nothing. Every query names the
//! tenant, so another tenant's id is answered exactly as an id nobody holds. A report is
//! answered as the bytes that were sealed, which `larry verify` checks with no host.
//!
//! The list is read newest first, [`PAGE`] at a time. `next` names the place the page
//! ended; `{"after": next}` asks for the one past it.
//!
//! The operator owns these:
//!
//! | Metric | Unit | Alert |
//! |---|---|---|
//! | `served_total` of `/receipts` and `/receipts/read` | asks answered, by tenant | none |
//! | `a list of <tenant> failed` or `a read of <tenant> failed` on standard error | host faults | any |

use lgwks_std::json::{Value, json};

use super::submit::{Answer, host_fault, reported};
use crate::executor::{ExecError, Kept, Ledger, Shelves, tenant_store};

/// The list route's path below the tenant prefix.
pub(super) const LIST_PATH: &str = "/receipts";

/// The read route's path below the tenant prefix.
pub(super) const READ_PATH: &str = "/receipts/read";

/// Receipts one page lists: about 20 KiB of answer, whatever the tenant keeps.
const PAGE: usize = 100;

/// The host's variables a receipt ask reads its store and tenant from.
type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The command's body as JSON, or the answer that refuses it.
fn document(body: &[u8]) -> Result<Value, Answer> {
    lgwks_std::json::from_slice(body)
        .map_err(|cause| Answer::refused(400, "bad_request", &cause.to_string()))
}

/// The store `env` names, leased from `shelves`, for one receipt ask.
fn store(env: Env<'_>, shelves: &Shelves) -> Result<(Ledger, String), ExecError> {
    tenant_store(shelves, &|name: &str| env(name))
}

/// The place a `next` names: when the receipt it ended on was kept, and its id.
fn place(cursor: &str) -> Option<(i64, &str)> {
    let (at, task_id) = cursor.split_once('.')?;
    match at.parse() {
        Ok(at) => Some((at, task_id)),
        Err(std::num::ParseIntError { .. }) => None,
    }
}

/// The page that follows the first `kept` past [`PAGE`], in the order they are read.
fn page_of(kept: &[Kept]) -> Value {
    let shown: Vec<&Kept> = kept.iter().take(PAGE).collect();
    let next = match shown.last() {
        Some(last) if kept.len() > PAGE => Some(format!("{}.{}", last.kept_at_ms, last.task_id)),
        Some(_) | None => None,
    };
    let receipts: Vec<Value> = shown
        .iter()
        .map(|receipt| {
            json!({
                "task_id": receipt.task_id,
                "task_digest": receipt.task_digest,
                "bytes": receipt.bytes,
                "kept_at_ms": receipt.kept_at_ms,
            })
        })
        .collect();
    json!({ "receipts": receipts, "next": next })
}

/// The answer to `tenant`'s list of `body`, over the store `env` names, leased from
/// `shelves`.
pub(super) fn list(env: Env<'_>, shelves: &Shelves, tenant: &str, body: &[u8]) -> Answer {
    let asked = match document(body) {
        Ok(asked) => asked,
        Err(refused) => return refused,
    };
    // A bare cursor or a list has no `after` member, so it would read the newest page
    // again and again.
    if !asked.is_null() && asked.as_object().is_none() {
        return Answer::refused(
            400,
            "bad_request",
            "a list takes {\"after\": next} or nothing",
        );
    }
    let after = match asked.get("after") {
        None | Some(&Value::Null) => None,
        Some(cursor) => match cursor.as_str().and_then(place) {
            Some(after) => Some(after),
            None => {
                return Answer::refused(400, "bad_request", "after is not a next of this list");
            }
        },
    };
    // One past the page tells whether another page is owed.
    let kept = store(env, shelves)
        .and_then(|(ledger, owner)| ledger.kept_reports(&owner, after, PAGE.saturating_add(1)));
    match kept {
        Ok(kept) => Answer::json(200, &page_of(&kept)),
        Err(cause) => host_fault("list", tenant, &cause),
    }
}

/// The answer to `tenant`'s read of `body`, over the store `env` names, leased from
/// `shelves`.
pub(super) fn read(env: Env<'_>, shelves: &Shelves, tenant: &str, body: &[u8]) -> Answer {
    let asked = match document(body) {
        Ok(asked) => asked,
        Err(refused) => return refused,
    };
    let Some(task_id) = asked.get("task_id").and_then(Value::as_str) else {
        return Answer::refused(400, "bad_request", "task_id is missing or not text");
    };
    let kept = store(env, shelves).and_then(|(ledger, owner)| ledger.kept_report(&owner, task_id));
    match kept {
        Ok(Some((task_digest, bytes))) => reported(&bytes, Some(task_id), Some(&task_digest)),
        Ok(None) => Answer::refused(404, "no_receipt", "no receipt of that task_id is kept"),
        Err(cause) => host_fault("read", tenant, &cause),
    }
}
