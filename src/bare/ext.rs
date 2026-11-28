use std::fmt::Display;
use std::io::Read;
use std::io::Write;

use scoped_error::expect_error;

use crate::bare::BareEncoder;

use super::BareDecoder;
use super::BareError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExtTag(pub(crate) [u8; 4]);

impl ExtTag {
    pub(crate) fn is_critical(&self) -> bool {
        self.0[0] & 0b100000 == 0
    }
}

impl Display for ExtTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Ok(s) = str::from_utf8(&self.0) {
            f.write_str(s)
        } else {
            write!(f, "{:?}", self.0)
        }
    }
}

impl<R: Read> BareDecoder<R> {
    pub(crate) fn read_tag(&mut self) -> Result<ExtTag, BareError> {
        expect_error("Failed to decode extension tag from buffer", || {
            let data = self.read_u32()?.to_le_bytes();
            let tag = ExtTag(data);
            Ok(tag)
        })
    }
}

impl<W: Write> BareEncoder<W> {
    pub(crate) fn write_tag(&mut self, tag: ExtTag) -> Result<(), BareError> {
        expect_error("Failed to write extension tag to buffer", || {
            self.write_data_exact(&tag.0)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod test {
    use super::BareDecoder;
    use super::BareError;
    use super::ExtTag;

    #[test]
    fn decode_tag() -> Result<(), BareError> {
        let buf = b"inFOIHDR";
        let mut d = BareDecoder::new(&buf[..]);
        let info = d.read_tag()?;
        let ihdr = d.read_tag()?;
        assert_eq!(ExtTag(*b"inFO"), info);
        assert!(!info.is_critical());
        assert_eq!(ExtTag(*b"IHDR"), ihdr);
        assert!(ihdr.is_critical());
        Ok(())
    }
}
