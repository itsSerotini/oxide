//! A response whose body is taken piece by piece, for files that are saved: they can be
//! larger than any page, so they are never held in memory whole.

use std::io::Write;
use std::time::Duration;

use bytes::Bytes;
use http::header;
use http_body_util::BodyExt;

use crate::NetError;
use crate::client::{NetObserver, NetRecord, Response};
use crate::http3::Answer;
use crate::zstd::Zstd;

/// How long a server may send nothing.
const STALL: Duration = Duration::from_secs(60);
/// The same for what pages fetch: some servers speak only when something happens.
const PATIENCE: Duration = Duration::from_secs(300);
/// The largest body that is kept to be cached.
const MAX_KEPT: usize = 32 << 20;
/// Compressed bytes are taken in steps of this size, and one step may give at most so
/// much: a few bytes can stand for gigabytes, which must not come at once.
const STEP: usize = 4 << 10;
const MAX_STEP: usize = 64 << 20;
/// What all of a file may become: so much, and beyond that so many times what came. Files
/// worth compressing shrink to a tenth or a fiftieth; one that stands for a thousand times
/// itself is there to fill the disk.
const FREE: u64 = 1 << 30;
const MOST_TIMES: u64 = 200;
/// A file compressed more often than this is saved as it comes.
const MAX_CODINGS: usize = 2;

/// What a decoder writes to.
#[derive(Default)]
struct Sink(Vec<u8>);

impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + b.len() > MAX_STEP {
            return Err(std::io::Error::other("it is compressed beyond reason"));
        }
        self.0.extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What a document request came to.
#[allow(clippy::large_enum_variant)] // (There is one for each request, and it is taken apart at once.)
pub enum Fetched {
    Page(Response),
    File(Download),
}

/// Puts a body that has all come into the cache, with its headers.
pub(crate) type Keep = Box<dyn FnOnce(&http::HeaderMap, &Bytes) + Send>;

pub struct Download {
    /// All but the body.
    pub head: Response,
    source: Source,
    /// Came, but wasn't decoded yet.
    waiting: Bytes,
    codings: Vec<Coding>,
    /// Bytes the server says it sends, and those that came.
    announced: Option<u64>,
    got: u64,
    /// Bytes that came of them.
    made: u64,
    /// How long the server may send nothing.
    stall: Duration,
    /// What has come, to be cached.
    kept: Option<(Keep, Vec<u8>)>,
    /// Hears how it ended.
    report: Option<Report>,
}

/// Goes to the observer when it is dropped.
struct Report {
    observer: NetObserver,
    record: NetRecord,
}

impl Drop for Report {
    fn drop(&mut self) {
        self.record.elapsed = self.record.started.elapsed();
        (self.observer)(self.record.clone());
    }
}

enum Source {
    Net(Answer),
    /// From the cache.
    Whole(Bytes),
    End,
}

/// Undoes one `Content-Encoding`, as the bytes come.
enum Coding {
    Gzip(Box<flate2::write::MultiGzDecoder<Sink>>),
    Zlib(Box<flate2::write::ZlibDecoder<Sink>>),
    Raw(Box<flate2::write::DeflateDecoder<Sink>>),
    /// `deflate`, until its first bytes tell which of the two it is.
    Deflate(Vec<u8>),
    Brotli(Box<brotli_decompressor::DecompressorWriter<Sink>>),
    Zstd(Box<Zstd<Sink>>),
}

impl Coding {
    fn of(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "gzip" | "x-gzip" => Coding::Gzip(Box::new(flate2::write::MultiGzDecoder::new(Sink::default()))),
            "deflate" => Coding::Deflate(Vec::new()),
            "br" => Coding::Brotli(Box::new(brotli_decompressor::DecompressorWriter::new(Sink::default(), 64 << 10))),
            "zstd" => Coding::Zstd(Box::new(Zstd::new(Sink::default()))),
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
                Coding::Zlib(Box::new(flate2::write::ZlibDecoder::new(Sink::default())))
            } else {
                Coding::Raw(Box::new(flate2::write::DeflateDecoder::new(Sink::default())))
            };
            return self.push(&first);
        }
        Ok(match self {
            Coding::Gzip(d) => {
                d.write_all(b)?;
                std::mem::take(&mut d.get_mut().0)
            }
            Coding::Zlib(d) => {
                d.write_all(b)?;
                std::mem::take(&mut d.get_mut().0)
            }
            Coding::Raw(d) => {
                d.write_all(b)?;
                std::mem::take(&mut d.get_mut().0)
            }
            Coding::Brotli(d) => {
                d.write_all(b)?;
                std::mem::take(&mut d.get_mut().0)
            }
            Coding::Zstd(d) => {
                d.push(b)?;
                std::mem::take(&mut d.to.0)
            }
            Coding::Deflate(_) => Vec::new(),
        })
    }

    /// What is left at the end. An error if the end came too soon.
    fn finish(self) -> std::io::Result<Vec<u8>> {
        match self {
            Coding::Gzip(mut d) => {
                d.try_finish()?;
                Ok(std::mem::take(&mut d.get_mut().0))
            }
            Coding::Zlib(d) => Ok(d.finish()?.0),
            Coding::Raw(d) => Ok(d.finish()?.0),
            Coding::Brotli(mut d) => {
                d.close()?;
                Ok(std::mem::take(&mut d.get_mut().0))
            }
            Coding::Zstd(d) => d.finish().map(|()| d.to.0),
            Coding::Deflate(first) if first.is_empty() => Ok(first),
            Coding::Deflate(_) => Err(std::io::ErrorKind::UnexpectedEof.into()),
        }
    }
}

fn is_bomb(got: u64, made: u64) -> bool {
    made > FREE.saturating_add(got.saturating_mul(MOST_TIMES))
}

impl Download {
    pub(crate) fn live(mut head: Response, body: Answer) -> Self {
        let get = |h: &header::HeaderName| head.headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_ascii_lowercase);
        let announced = get(&header::CONTENT_LENGTH).and_then(|v| v.trim().parse().ok());
        let encoding = get(&header::CONTENT_ENCODING).unwrap_or_default();
        // Servers that call a `.gz` file a file *and* its coding: it is the file that's wanted.
        let gz = get(&header::CONTENT_TYPE).is_some_and(|t| t.contains("gzip") || t.contains("x-tgz") || t.contains("x-gunzip"));
        // The last one applied comes off first.
        let codings: Vec<Coding> = if gz || encoding.split(',').count() > MAX_CODINGS {
            Vec::new()
        } else {
            encoding.split(',').rev().filter_map(Coding::of).collect()
        };
        if !codings.is_empty() {
            head.headers.remove(header::CONTENT_LENGTH);
        }
        Self { announced, codings, ..Self::whole(head) }.over(body)
    }

    fn over(mut self, body: Answer) -> Self {
        self.source = Source::Net(body);
        self
    }

    /// What a page fetches, which gets it without its codings.
    pub(crate) fn in_parts(mut head: Response, body: Answer, keep: Option<Keep>) -> Self {
        let all = head.headers.get_all(header::CONTENT_ENCODING).iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(",");
        let names: Vec<&str> = all.split(',').map(str::trim).filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("identity")).collect();
        let codings: Vec<Coding> =
            if names.len() > MAX_CODINGS { Vec::new() } else { names.iter().rev().filter_map(|n| Coding::of(n)).collect() };
        // (What isn't understood stays as it is, and isn't kept.)
        let understood = codings.len() == names.len();
        let codings = if understood { codings } else { Vec::new() };
        let keep = keep.filter(|_| understood);
        if !codings.is_empty() {
            head.headers.remove(header::CONTENT_ENCODING);
            head.headers.remove(header::CONTENT_LENGTH);
        }
        // (A body that ends early is an error as it is, and `HEAD` announces one that never comes.)
        let kept = keep.map(|k| (k, Vec::new()));
        Self { announced: None, codings, stall: PATIENCE, kept, ..Self::whole(head) }.over(body)
    }

    /// It isn't kept for the cache any more, which can be a lot to hold for a long time.
    pub fn forget(&mut self) {
        self.kept = None;
    }

    pub(crate) fn report_to(&mut self, observer: NetObserver, record: NetRecord) {
        self.report = Some(Report { observer, record });
    }

    pub(crate) fn whole(mut head: Response) -> Self {
        let body = std::mem::take(&mut head.body);
        Self {
            head,
            announced: Some(body.len() as u64),
            source: Source::Whole(body),
            waiting: Bytes::new(),
            codings: Vec::new(),
            got: 0,
            made: 0,
            stall: STALL,
            kept: None,
            report: None,
        }
    }

    /// The file's length, if it is known before all of it is there.
    pub fn total(&self) -> Option<u64> {
        self.announced.filter(|_| self.codings.is_empty())
    }

    /// Whether it comes compressed: then a place in it is no place in the file.
    pub fn is_encoded(&self) -> bool {
        !self.codings.is_empty()
    }

    /// Counts what came out of the decoders.
    fn count(&mut self, made: usize) -> Result<(), NetError> {
        self.made += made as u64;
        if is_bomb(self.got, self.made) {
            return Err(NetError::Http("the file is compressed beyond reason".into()));
        }
        Ok(())
    }

    /// The next bytes of the file; `None` at its end, which is an error if it came early.
    /// (One that is dropped while it waits loses nothing.)
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, NetError> {
        let r = self.next().await;
        match &r {
            Ok(Some(b)) => {
                self.kept.take_if(|(_, all)| all.len() + b.len() > MAX_KEPT);
                if let Some((_, all)) = &mut self.kept {
                    all.extend_from_slice(b);
                }
                if let Some(r) = &mut self.report {
                    r.record.bytes += b.len();
                }
            }
            Ok(None) => {
                if let Some((keep, all)) = self.kept.take() {
                    keep(&self.head.headers, &all.into());
                }
                self.report = None;
            }
            Err(e) => {
                self.kept = None;
                if let Some(mut r) = self.report.take() {
                    r.record.error = Some(e.to_string());
                }
            }
        }
        r
    }

    async fn next(&mut self) -> Result<Option<Bytes>, NetError> {
        let bad = |e: std::io::Error| NetError::Http(format!("the file arrived damaged: {e}"));
        loop {
            if !self.waiting.is_empty() {
                let mut data = self.waiting.split_to(STEP.min(self.waiting.len())).to_vec();
                for c in &mut self.codings {
                    data = c.push(&data).map_err(bad)?;
                }
                if !data.is_empty() {
                    self.count(data.len())?;
                    return Ok(Some(data.into()));
                }
                continue;
            }
            let data = match &mut self.source {
                Source::End => return Ok(None),
                Source::Whole(b) => {
                    let b = std::mem::take(b);
                    self.source = Source::End;
                    self.got += b.len() as u64;
                    return Ok(Some(b));
                }
                Source::Net(body) => match tokio::time::timeout(self.stall, body.frame()).await {
                    Err(_) => return Err(NetError::Timeout),
                    Ok(Some(Err(e))) => return Err(e),
                    Ok(Some(Ok(frame))) => match frame.into_data() {
                        Ok(d) => d,
                        Err(_) => continue,
                    },
                    Ok(None) => {
                        self.source = Source::End;
                        if self.announced.is_some_and(|n| self.got != n) {
                            return Err(NetError::Http("the connection ended before the file did".into()));
                        }
                        if self.got == 0 {
                            self.codings.clear();
                        }
                        // What the first decoder still holds goes through the ones after it.
                        let mut rest = Vec::new();
                        for mut c in std::mem::take(&mut self.codings) {
                            let mut out = c.push(&rest).map_err(bad)?;
                            out.extend(c.finish().map_err(bad)?);
                            rest = out;
                        }
                        self.count(rest.len())?;
                        return Ok((!rest.is_empty()).then(|| rest.into()));
                    }
                },
            };
            self.got += data.len() as u64;
            if self.codings.is_empty() {
                return Ok(Some(data));
            }
            self.waiting = data;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bombs_dont_go_off() {
        // 200 MB of zeros, compressed twice: some hundred bytes.
        let mut once = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        (0..200).for_each(|_| once.write_all(&[0; 1 << 20]).unwrap());
        let mut twice = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        twice.write_all(&once.finish().unwrap()).unwrap();
        let twice = twice.finish().unwrap();
        let (mut a, mut b) = (Coding::of("gzip").unwrap(), Coding::of("gzip").unwrap());
        let r = twice.chunks(STEP).try_for_each(|c| b.push(&a.push(c)?).map(|out| assert!(out.len() <= MAX_STEP)));
        assert!(r.is_err());
        // Compressed once, each step passes: 10 MB for 10 GB. All of it together doesn't.
        // The same for blocks of 128 KB that take four bytes.
        let mut many = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 13 << 3];
        (0..1000).for_each(|_| many.extend([2, 0, 16, 0]));
        assert!(Coding::of("zstd").unwrap().push(&many).is_err());
        assert_eq!(Coding::of("zstd").unwrap().push(&many[..6 + 4 * 100]).unwrap().len(), (100 << 17) - (8 << 20));
        assert!(is_bomb(10 << 20, 10 << 30));
        assert!(!is_bomb(1 << 20, 1 << 30) && !is_bomb(100 << 20, 5 << 30) && !is_bomb(u64::MAX, u64::MAX));
    }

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
