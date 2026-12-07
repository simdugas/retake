//! Compressed responses (ADR 0009 item 10): decoded while recording, so they are
//! classified (ADR 0003 item 4), redacted and stored like any other response, and served
//! uncompressed on replay.
//!
//! The proxy asks for `accept-encoding: identity`, but some servers compress anyway.
//! A [`Decoder`] takes the body chunk by chunk, so streamed responses are decoded before
//! SSE parsing without buffering the whole stream.

use std::io::Write;

/// A `content-encoding` Retake can decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Gzip,
    Brotli,
    Zstd,
}

impl Encoding {
    /// The encoding named by a `content-encoding` value. `Ok(None)` for none or
    /// `identity`; `Err` names an encoding Retake cannot decode (e.g. `deflate`, or
    /// several layered encodings).
    pub fn parse(value: Option<&str>) -> Result<Option<Encoding>, String> {
        let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        match value.to_ascii_lowercase().as_str() {
            "identity" => Ok(None),
            "gzip" | "x-gzip" => Ok(Some(Encoding::Gzip)),
            "br" => Ok(Some(Encoding::Brotli)),
            "zstd" => Ok(Some(Encoding::Zstd)),
            other => Err(format!("unsupported content-encoding {other:?}")),
        }
    }
}

enum Inner {
    Gzip(Box<flate2::write::MultiGzDecoder<Vec<u8>>>),
    Brotli(Box<brotli_decompressor::DecompressorWriter<Vec<u8>>>),
    Zstd(Box<zstd::stream::write::Decoder<'static, Vec<u8>>>),
}

/// Decodes one body, fed chunk by chunk.
pub struct Decoder {
    inner: Inner,
}

impl std::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Decoder")
    }
}

impl Decoder {
    pub fn new(encoding: Encoding) -> std::io::Result<Decoder> {
        let inner = match encoding {
            Encoding::Gzip => Inner::Gzip(Box::new(flate2::write::MultiGzDecoder::new(Vec::new()))),
            Encoding::Brotli => Inner::Brotli(Box::new(
                brotli_decompressor::DecompressorWriter::new(Vec::new(), 8192),
            )),
            Encoding::Zstd => Inner::Zstd(Box::new(zstd::stream::write::Decoder::new(Vec::new())?)),
        };
        Ok(Decoder { inner })
    }

    /// Decodes `chunk`; returns what it completed.
    pub fn feed(&mut self, chunk: &[u8]) -> std::io::Result<Vec<u8>> {
        match &mut self.inner {
            Inner::Gzip(d) => {
                d.write_all(chunk)?;
                d.flush()?;
                Ok(std::mem::take(d.get_mut()))
            }
            Inner::Brotli(d) => {
                d.write_all(chunk)?;
                d.flush()?;
                Ok(std::mem::take(d.get_mut()))
            }
            Inner::Zstd(d) => {
                d.write_all(chunk)?;
                d.flush()?;
                Ok(std::mem::take(d.get_mut()))
            }
        }
    }

    /// Ends the body; returns the rest. A body cut short is an error.
    pub fn finish(self) -> std::io::Result<Vec<u8>> {
        match self.inner {
            Inner::Gzip(d) => d.finish(),
            Inner::Brotli(d) => d.into_inner().map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "brotli body cut short")
            }),
            // `finish` (unlike a flush) fails unless the data ends on a complete frame.
            Inner::Zstd(d) => d.finish(),
        }
    }
}

/// Decodes a whole body.
pub fn decode(encoding: Encoding, body: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut d = Decoder::new(encoding)?;
    let mut out = d.feed(body)?;
    out.extend(d.finish()?);
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    pub fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    pub fn brotli(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            w.write_all(data).unwrap();
        }
        out
    }

    pub fn zstd(data: &[u8]) -> Vec<u8> {
        zstd::encode_all(data, 3).unwrap()
    }

    #[test]
    fn parses_encodings() {
        assert_eq!(Encoding::parse(None), Ok(None));
        assert_eq!(Encoding::parse(Some(" identity ")), Ok(None));
        assert_eq!(Encoding::parse(Some("GZIP")), Ok(Some(Encoding::Gzip)));
        assert_eq!(Encoding::parse(Some("br")), Ok(Some(Encoding::Brotli)));
        assert_eq!(Encoding::parse(Some("zstd")), Ok(Some(Encoding::Zstd)));
        assert!(Encoding::parse(Some("deflate")).is_err());
        assert!(Encoding::parse(Some("gzip, br")).is_err());
    }

    #[test]
    fn decodes_whole_and_chunked_bodies() {
        let text = "event: ping\ndata: {\"type\":\"ping\"}\n\n".repeat(200);
        for (enc, packed) in [
            (Encoding::Gzip, gzip(text.as_bytes())),
            (Encoding::Brotli, brotli(text.as_bytes())),
            (Encoding::Zstd, zstd(text.as_bytes())),
        ] {
            assert_eq!(decode(enc, &packed).unwrap(), text.as_bytes(), "{enc:?}");
            let mut d = Decoder::new(enc).unwrap();
            let mut out = Vec::new();
            for chunk in packed.chunks(7) {
                out.extend(d.feed(chunk).unwrap());
            }
            out.extend(d.finish().unwrap());
            assert_eq!(out, text.as_bytes(), "{enc:?} chunked");
        }
    }

    #[test]
    fn garbage_and_truncation_are_errors() {
        assert!(decode(Encoding::Gzip, b"not gzip").is_err());
        let text = b"hello world, hello world".repeat(50);
        for (enc, packed) in [
            (Encoding::Gzip, gzip(&text)),
            (Encoding::Brotli, brotli(&text)),
            (Encoding::Zstd, zstd(&text)),
        ] {
            for cut in [packed.len() / 2, packed.len() - 1] {
                assert!(decode(enc, &packed[..cut]).is_err(), "{enc:?} cut at {cut}");
            }
        }
    }
}
