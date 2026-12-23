//! A response whose body is taken piece by piece, for files that are saved: they can be
//! larger than any page, so they are never held in memory whole.

use std::io::Write;
use std::time::Duration;

use bytes::Bytes;
use http::header;
use http_body_util::BodyExt;
use hyper::body::Incoming;

use crate::NetError;
use crate::client::Response;

/// How long a server may send nothing.
const STALL: Duration = Duration::from_secs(60);

/// What a document request came to.
pub enum Fetched {
    Page(Response),
    File(Download),
}

pub struct Download {
    /// All but the body.
    pub head: Response,
    source: Source,
    codings: Vec<Coding>,
    /// Bytes the server says it sends, and those that came.
    announced: Option<u64>,
    got: u64,
}

enum Source {
    Net(Box<Incoming>),
    /// From the cache.
    Whole(Bytes),
    End,
}

/// Undoes one `Content-Encoding`, as the bytes come.
enum Coding {
    Gzip(Box<flate2::write::MultiGzDecoder<Vec<u8>>>),
    Zlib(Box<flate2::write::ZlibDecoder<Vec<u8>>>),
    Raw(Box<flate2::write::DeflateDecoder<Vec<u8>>>),
    /// `deflate`, until its first bytes tell which of the two it is.
    Deflate(Vec<u8>),
    Brotli(Box<brotli_decompressor::DecompressorWriter<Vec<u8>>>),
}

impl Coding {
    fn of(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "gzip" | "x-gzip" => Coding::Gzip(Box::new(flate2::write::MultiGzDecoder::new(Vec::new()))),
            "deflate" => Coding::Deflate(Vec::new()),
            "br" => Coding::Brotli(Box::new(brotli_decompressor::DecompressorWriter::new(Vec::new(), 64 << 10))),
            _ => return None,
        })
    }

    fn push(&mut self, b: &[u8]) -> std::io::Result<Vec<u8>> {
        if let Coding::Deflate(first) = self {
            first.extend_from_slice(b);
            let [a, c, ..] = first[..] else { return Ok(Vec::new()) };
            let zlib = a & 0x0f == 8 && (u16::from(a) << 8 | u16::from(c)).is_multiple_of(31);
            let first = std::mem::take(first);
            *self = if zlib {
                Coding::Zlib(Box::new(flate2::write::ZlibDecoder::new(Vec::new())))
            } else {
                Coding::Raw(Box::new(flate2::write::DeflateDecoder::new(Vec::new())))
            };
            return self.push(&first);
        }
        Ok(match self {
            Coding::Gzip(d) => {
                d.write_all(b)?;
                std::mem::take(d.get_mut())
            }
            Coding::Zlib(d) => {
                d.write_all(b)?;
                std::mem::take(d.get_mut())
            }
            Coding::Raw(d) => {
                d.write_all(b)?;
                std::mem::take(d.get_mut())
            }
            Coding::Brotli(d) => {
                d.write_all(b)?;
                std::mem::take(d.get_mut())
            }
            Coding::Deflate(_) => Vec::new(),
        })
    }

    /// What is left at the end. An error if the end came too soon.
    fn finish(self) -> std::io::Result<Vec<u8>> {
        match self {
            Coding::Gzip(mut d) => {
                d.try_finish()?;
                Ok(std::mem::take(d.get_mut()))
            }
            Coding::Zlib(d) => d.finish(),
            Coding::Raw(d) => d.finish(),
            Coding::Brotli(mut d) => {
                d.close()?;
                Ok(std::mem::take(d.get_mut()))
            }
            Coding::Deflate(first) => Ok(first),
        }
    }
}

impl Download {
    pub(crate) fn live(mut head: Response, body: Incoming) -> Self {
        let get = |h: &header::HeaderName| head.headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_ascii_lowercase);
        let announced = get(&header::CONTENT_LENGTH).and_then(|v| v.trim().parse().ok());
        let encoding = get(&header::CONTENT_ENCODING).unwrap_or_default();
        // Servers that call a `.gz` file a file *and* its coding: it is the file that's wanted.
        let gz = get(&header::CONTENT_TYPE).is_some_and(|t| t.contains("gzip") || t.contains("x-tgz") || t.contains("x-gunzip"));
        // The last one applied comes off first.
        let codings: Vec<Coding> = if gz { Vec::new() } else { encoding.split(',').rev().filter_map(Coding::of).collect() };
        if !codings.is_empty() {
            head.headers.remove(header::CONTENT_LENGTH);
        }
        Self { head, source: Source::Net(Box::new(body)), codings, announced, got: 0 }
    }

    pub(crate) fn whole(mut head: Response) -> Self {
        let body = std::mem::take(&mut head.body);
        Self { head, announced: Some(body.len() as u64), source: Source::Whole(body), codings: Vec::new(), got: 0 }
    }

    /// The file's length, if it is known before all of it is there.
    pub fn total(&self) -> Option<u64> {
        self.announced.filter(|_| self.codings.is_empty())
    }

    /// The next bytes of the file; `None` at its end, which is an error if it came early.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, NetError> {
        let bad = |e: std::io::Error| NetError::Http(format!("the file arrived damaged: {e}"));
        loop {
            let data = match &mut self.source {
                Source::End => return Ok(None),
                Source::Whole(b) => {
                    let b = std::mem::take(b);
                    self.source = Source::End;
                    self.got += b.len() as u64;
                    return Ok(Some(b));
                }
                Source::Net(body) => match tokio::time::timeout(STALL, body.frame()).await {
                    Err(_) => return Err(NetError::Timeout),
                    Ok(Some(Err(e))) => return Err(NetError::Http(e.to_string())),
                    Ok(Some(Ok(frame))) => match frame.into_data() {
                        Ok(d) => d,
                        Err(_) => continue,
                    },
                    Ok(None) => {
                        self.source = Source::End;
                        if self.announced.is_some_and(|n| self.got != n) {
                            return Err(NetError::Http("the connection ended before the file did".into()));
                        }
                        // What the first decoder still holds goes through the ones after it.
                        let mut rest = Vec::new();
                        for mut c in std::mem::take(&mut self.codings) {
                            let mut out = c.push(&rest).map_err(bad)?;
                            out.extend(c.finish().map_err(bad)?);
                            rest = out;
                        }
                        return Ok((!rest.is_empty()).then(|| rest.into()));
                    }
                },
            };
            self.got += data.len() as u64;
            if self.codings.is_empty() {
                return Ok(Some(data));
            }
            let mut data = data.to_vec();
            for c in &mut self.codings {
                data = c.push(&data).map_err(bad)?;
            }
            if !data.is_empty() {
                return Ok(Some(data.into()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codings_come_off_piece_by_piece() {
        let text = b"hello hello hello compressed world".repeat(2000);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&text).unwrap();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&text).unwrap();
        let mut raw = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        raw.write_all(&text).unwrap();
        for (name, data) in [("gzip", gz.finish().unwrap()), ("deflate", z.finish().unwrap()), ("deflate", raw.finish().unwrap())] {
            for step in [1, 7, 4096] {
                let mut c = Coding::of(name).unwrap();
                let mut out = Vec::new();
                for d in data.chunks(step) {
                    out.extend(c.push(d).unwrap());
                }
                out.extend(c.finish().unwrap());
                assert_eq!(out, text, "{name} in pieces of {step}");
            }
        }
        let mut c = Coding::of("br").unwrap();
        let mut out = c.push(&[0x0b, 0x02, 0x80, 0x68, 0x65, 0x6c, 0x6c, 0x6f, 0x03]).unwrap();
        out.extend(c.finish().unwrap());
        assert_eq!(out, b"hello");
        assert!(Coding::of("identity").is_none());
        assert!(Coding::of("gzip").unwrap().push(b"not gzip, whatever it says").is_err());
    }
}
