//! A minimal DER reader: just enough to take apart NSS's encrypted blobs.

use crate::{Error, Result};

pub const SEQUENCE: u8 = 0x30;
pub const OCTET_STRING: u8 = 0x04;
pub const OID: u8 = 0x06;
pub const INTEGER: u8 = 0x02;

/// One DER element: its tag and the bytes of its value.
#[derive(Clone, Copy)]
pub struct Der<'a> {
    pub tag: u8,
    pub value: &'a [u8],
}

fn bad() -> Error {
    Error::Invalid("Thunderbird's saved passwords are in a format OtherLook can't read.".into())
}

/// Read one element from the front of `input`; returns it and what follows.
pub fn read(input: &[u8]) -> Result<(Der<'_>, &[u8])> {
    let (&tag, rest) = input.split_first().ok_or_else(bad)?;
    let (&first, mut rest) = rest.split_first().ok_or_else(bad)?;
    let len = if first < 0x80 {
        usize::from(first)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return Err(bad());
        }
        let len = rest[..n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        rest = &rest[n..];
        len
    };
    if rest.len() < len {
        return Err(bad());
    }
    let (value, rest) = rest.split_at(len);
    Ok((Der { tag, value }, rest))
}

/// Read exactly one element; anything after it is an error.
pub fn parse(input: &[u8]) -> Result<Der<'_>> {
    let (der, rest) = read(input)?;
    if !rest.is_empty() {
        return Err(bad());
    }
    Ok(der)
}

impl<'a> Der<'a> {
    fn expect(&self, tag: u8) -> Result<&'a [u8]> {
        if self.tag == tag {
            Ok(self.value)
        } else {
            Err(bad())
        }
    }

    /// The elements of a SEQUENCE.
    pub fn children(&self) -> Result<Vec<Der<'a>>> {
        let mut rest = self.expect(SEQUENCE)?;
        let mut out = Vec::new();
        while !rest.is_empty() {
            let (der, next) = read(rest)?;
            out.push(der);
            rest = next;
        }
        Ok(out)
    }

    /// The bytes of an OCTET STRING.
    pub fn octets(&self) -> Result<&'a [u8]> {
        self.expect(OCTET_STRING)
    }

    /// An OBJECT IDENTIFIER in dotted form, e.g. `1.2.840.113549.1.5.13`.
    pub fn oid(&self) -> Result<String> {
        let bytes = self.expect(OID)?;
        let (&first, rest) = bytes.split_first().ok_or_else(bad)?;
        let mut parts = vec![u64::from(first / 40), u64::from(first % 40)];
        let mut acc: u64 = 0;
        for &b in rest {
            if acc > u64::MAX >> 7 {
                return Err(bad());
            }
            acc = (acc << 7) | u64::from(b & 0x7f);
            if b & 0x80 == 0 {
                parts.push(acc);
                acc = 0;
            }
        }
        if rest.last().is_some_and(|b| b & 0x80 != 0) {
            return Err(bad());
        }
        Ok(parts
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("."))
    }

    /// A non-negative INTEGER that fits in a u64.
    pub fn integer(&self) -> Result<u64> {
        let bytes = self.expect(INTEGER)?;
        if bytes.is_empty() || bytes[0] & 0x80 != 0 {
            return Err(bad());
        }
        let bytes = if bytes[0] == 0 { &bytes[1..] } else { bytes };
        if bytes.len() > 8 {
            return Err(bad());
        }
        Ok(bytes.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_values() {
        // SEQUENCE { OID 1.2.840.113549.1.5.13, INTEGER 10000, OCTET STRING 01 02 }
        let bytes = [
            0x30, 0x13, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0d, 0x02,
            0x02, 0x27, 0x10, 0x04, 0x02, 0x01, 0x02,
        ];
        let seq = parse(&bytes).unwrap();
        let items = seq.children().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].oid().unwrap(), "1.2.840.113549.1.5.13");
        assert_eq!(items[1].integer().unwrap(), 10000);
        assert_eq!(items[2].octets().unwrap(), &[1, 2]);
        assert!(items[2].integer().is_err());
    }

    #[test]
    fn long_form_length() {
        let mut bytes = vec![0x04, 0x81, 0x80];
        bytes.extend([7u8; 0x80]);
        assert_eq!(parse(&bytes).unwrap().octets().unwrap().len(), 0x80);
    }

    #[test]
    fn truncated_input_is_an_error() {
        assert!(parse(&[0x30, 0x05, 0x04, 0x01]).is_err());
        assert!(parse(&[0x04]).is_err());
        assert!(parse(&[0x04, 0x01, 0x00, 0x00]).is_err());
    }
}
