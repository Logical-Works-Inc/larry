//! The shipped `larry verify` against a signer that is not Larry (larry#503): a third party
//! canonicalizes a report with an RFC 8785 library, signs those bytes, and hands over the
//! report in whatever form it likes.
//!
//! Source: RFC 8785 (JSON Canonicalization Scheme): section 3.2.2 (literals, strings and
//! numbers), section 3.2.3 (property order by UTF-16 code units) and appendix B (number
//! serialization samples). Requirement proved: a receipt is verified over the bytes the RFC
//! names, however the report holding it was formatted on the way.

use std::ffi::OsStr;

use lgwks_std::sign::{self, SecretKey};

use super::{TestResult, run_verify};

/// The input of RFC 8785 section 3.2.2, as the RFC prints it.
const SAMPLE: &str = r#"{
    "numbers": [333333333.33333329, 1E30, 4.50, 2e-3, 0.000000000000000000000000001],
    "string": "\u20ac$\u000F\u000aA'\u0042\u0022\u005c\\\"\/",
    "literals": [null, true, false]
  }"#;

/// The canonical form the RFC gives for [`SAMPLE`].
const SAMPLE_CANONICAL: &str = r#"{"literals":[null,true,false],"numbers":[333333333.3333333,1e+30,4.5,0.002,1e-27],"string":"€$\u000f\nA'B\"\\\\\"/"}"#;

/// The input of RFC 8785 section 3.2.3: names whose order by UTF-16 code units is not their
/// order by code point.
const SORTING: &str = r#"{
    "\u20ac": "Euro Sign",
    "\r": "Carriage Return",
    "\ufb33": "Hebrew Letter Dalet With Dagesh",
    "1": "One",
    "\ud83d\ude00": "Emoji: Grinning Face",
    "\u0080": "Control",
    "\u00f6": "Latin Small Letter O With Diaeresis"
  }"#;

/// The canonical form of [`SORTING`], in the order the RFC lists.
const SORTING_CANONICAL: &str = "{\"\\r\":\"Carriage Return\",\"1\":\"One\",\"\u{80}\":\"Control\",\
     \"\u{f6}\":\"Latin Small Letter O With Diaeresis\",\"\u{20ac}\":\"Euro Sign\",\
     \"\u{1f600}\":\"Emoji: Grinning Face\",\"\u{fb33}\":\"Hebrew Letter Dalet With Dagesh\"}";

/// RFC 8785 appendix B: an IEEE 754 double by its bits, and the text it serializes to.
const NUMBERS: [(u64, &str); 24] = [
    (0x0000_0000_0000_0000, "0"),
    (0x8000_0000_0000_0000, "0"),
    (0x0000_0000_0000_0001, "5e-324"),
    (0x8000_0000_0000_0001, "-5e-324"),
    (0x7fef_ffff_ffff_ffff, "1.7976931348623157e+308"),
    (0xffef_ffff_ffff_ffff, "-1.7976931348623157e+308"),
    (0x4340_0000_0000_0000, "9007199254740992"),
    (0xc340_0000_0000_0000, "-9007199254740992"),
    (0x4430_0000_0000_0000, "295147905179352830000"),
    (0x44b5_2d02_c7e1_4af5, "9.999999999999997e+22"),
    (0x44b5_2d02_c7e1_4af6, "1e+23"),
    (0x44b5_2d02_c7e1_4af7, "1.0000000000000001e+23"),
    (0x444b_1ae4_d6e2_ef4e, "999999999999999700000"),
    (0x444b_1ae4_d6e2_ef4f, "999999999999999900000"),
    (0x444b_1ae4_d6e2_ef50, "1e+21"),
    (0x3eb0_c6f7_a0b5_ed8c, "9.999999999999997e-7"),
    (0x3eb0_c6f7_a0b5_ed8d, "0.000001"),
    (0x41b3_de43_5555_5553, "333333333.3333332"),
    (0x41b3_de43_5555_5554, "333333333.33333325"),
    (0x41b3_de43_5555_5555, "333333333.3333333"),
    (0x41b3_de43_5555_5556, "333333333.3333334"),
    (0x41b3_de43_5555_5557, "333333333.33333343"),
    (0xbecb_f647_612f_3696, "-0.0000033333333333333333"),
    (0x4314_3ff3_c1cb_0959, "1424953923781206.2"),
];

/// Runs `larry verify` on a report whose `vector` member is written as `presented`, under a
/// seal made over the canonical body that holds `canonical`: the bytes a third party's
/// RFC 8785 library would sign. The report is unaccepted, so a good seal exits 2.
fn verify_vector(presented: &str, canonical: &str) -> TestResult {
    let signer = SecretKey::from_seed([53; 32]);
    let sealed = format!(
        "{{\"accepted\":false,\"denied\":[],\"diff\":null,\"results\":[],\
         \"task_id\":\"jcs\",\"vector\":{canonical}}}"
    );
    let signature = sign::sign(&signer, b"larry.receipt.v1", sealed.as_bytes());
    let key = lgwks_std::hex::encode(signer.public_key().to_bytes());
    let report = format!(
        "{{ \"vector\": {presented}, \"task_id\": \"jcs\", \"results\": [], \"diff\": null,\n\
         \"receipt\": {{\"alg\":\"ed25519\",\"key\":\"{key}\",\"signature\":\"{}\"}},\n\
         \"denied\": [], \"accepted\": false }}\n",
        lgwks_std::hex::encode(signature.to_bytes()),
    );
    let output = run_verify(
        &[("LARRY_RECEIPT_KEY", OsStr::new(&key))],
        report.as_bytes(),
    )?;
    assert_eq!(
        output.status.code(),
        Some(2),
        "the seal over the canonical bytes holds for {presented}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn jcs_vectors_are_byte_equal() -> TestResult {
    verify_vector(SAMPLE, SAMPLE_CANONICAL)?;
    verify_vector(SORTING, SORTING_CANONICAL)?;
    for (bits, text) in NUMBERS {
        verify_vector(&format!("{:e}", f64::from_bits(bits)), text)?;
    }
    // Section 3.1 takes I-JSON alone: a name given twice has no one canonical form, so the
    // report is refused before any receipt in it is judged.
    let key = lgwks_std::hex::encode(SecretKey::from_seed([53; 32]).public_key().to_bytes());
    let twice = run_verify(
        &[("LARRY_RECEIPT_KEY", OsStr::new(&key))],
        br#"{"accepted":false,"accepted":true,"receipt":{}}"#,
    )?;
    let said = String::from_utf8_lossy(&twice.stderr);
    assert_eq!(twice.status.code(), Some(1), "a name given twice: {said}");
    assert!(said.contains("given twice"), "the refusal names it: {said}");
    // The `receipt` member is read before anything is trusted, so it is held to 4,096
    // canonical bytes and refused by its length.
    let padded = format!("{{\"receipt\":{{\"pad\":\"{}\"}}}}", "x".repeat(4_096));
    let oversize = run_verify(
        &[("LARRY_RECEIPT_KEY", OsStr::new(&key))],
        padded.as_bytes(),
    )?;
    let said = String::from_utf8_lossy(&oversize.stderr);
    assert_eq!(
        oversize.status.code(),
        Some(1),
        "a receipt past its bound: {said}"
    );
    assert!(said.contains("too large"), "the refusal names it: {said}");
    Ok(())
}
