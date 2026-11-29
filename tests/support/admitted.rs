//! Fixture identifiers (larry#480). An identifier constructor refuses the nil and max UUID, so
//! it is fallible; a fixture builds from fixed bytes, which every test here chooses to be
//! neither, and this keeps those fixtures plain values. Shared by `#[path]` across the three
//! packages' tests.

/// The identifier `make` builds from `raw`, whose bytes are kept as given. Only a reserved
/// value is refused, and one bit of it is flipped before it is asked again, so a fixture can
/// never hold a reserved identifier.
pub(crate) fn admitted<T, E>(make: fn([u8; 16]) -> Result<T, E>, mut raw: [u8; 16]) -> T {
    loop {
        if let Ok(identifier) = make(raw) {
            return identifier;
        }
        if let Some(first) = raw.first_mut() {
            *first ^= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::admitted;

    #[test]
    fn a_fixture_keeps_its_bytes_and_flips_one_bit_of_a_refused_value() {
        let make = |raw: [u8; 16]| if raw == [0; 16] { Err(()) } else { Ok(raw) };
        assert_eq!(admitted(make, [7; 16]), [7; 16]);
        let mut flipped = [0; 16];
        flipped[0] = 1;
        assert_eq!(admitted(make, [0; 16]), flipped);
    }
}
