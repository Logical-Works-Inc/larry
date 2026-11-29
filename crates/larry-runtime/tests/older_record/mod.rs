//! A record body in the shape written before its payload was framed (larry#493):
//! one JSON object with the payload among its parts as a number array. A sim that
//! reads or forges records works on this shape, and what it writes back is also
//! what an older journal holds.

use lgwks_std::json::Value;

/// `body` as that JSON object; a body that already is one is parsed as it is.
pub(crate) fn older(body: &[u8]) -> Result<Value, Box<dyn std::error::Error>> {
    let Some((&2, rest)) = body.split_first() else {
        return Ok(lgwks_std::json::from_slice(body)?);
    };
    let (length, rest) = rest.split_first_chunk::<4>().ok_or("a length")?;
    let length = usize::try_from(u32::from_le_bytes(*length))?;
    let (parts, payload) = rest.split_at_checked(length).ok_or("the parts")?;
    let mut record: Value = lgwks_std::json::from_slice(parts)?;
    let outer = match record.get("Command") {
        Some(_) => "Command",
        None => "Event",
    };
    let held = record
        .get_mut(outer)
        .and_then(Value::as_object_mut)
        .ok_or("a framed record holds a command or an event")?;
    held.insert("payload".to_owned(), lgwks_std::json::to_value(payload)?);
    Ok(record)
}
