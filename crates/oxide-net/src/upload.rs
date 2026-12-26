//! What a request sends. Files are read from the disk a piece at a time as they are sent:
//! an upload of any size never lies in memory as a whole.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use tokio::task::JoinHandle;

/// How much of a file is read at a time.
const PIECE: usize = 256 * 1024;
/// How slow a connection may be before an upload counts as stuck, in bytes a second.
const SLOWEST: u64 = 16 * 1024;

/// A file on this computer, as it was when the user chose it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl Known {
    /// Looks at the file at `path`; `None` if there is none (a folder isn't one).
    pub fn look(path: PathBuf) -> Option<Known> {
        let m = std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file)?;
        Some(Known { path, size: m.len(), modified: m.modified().ok() })
    }

    /// Opens it, if it is still the one that was chosen.
    pub fn open(&self) -> io::Result<File> {
        let f = File::open(&self.path)?;
        let m = f.metadata()?;
        if !m.is_file() || m.len() != self.size || m.modified().ok() != self.modified {
            return Err(io::Error::other("the file has changed"));
        }
        Ok(f)
    }

    /// Reads `len` bytes from `start` on.
    pub fn read(&self, start: u64, len: usize) -> io::Result<Vec<u8>> {
        if start.checked_add(len as u64).is_none_or(|end| end > self.size) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut f = self.open()?;
        f.seek(SeekFrom::Start(start))?;
        let mut out = vec![0; len];
        f.read_exact(&mut out)?;
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub enum Part {
    Bytes(Bytes),
    /// `len` bytes of a file, from `start` on.
    File {
        file: Arc<Known>,
        start: u64,
        len: u64,
    },
}

impl Part {
    fn len(&self) -> u64 {
        match self {
            Part::Bytes(b) => b.len() as u64,
            Part::File { len, .. } => *len,
        }
    }
}

/// A request's body. Cheap to copy.
#[derive(Debug, Clone, Default)]
pub struct Upload(Arc<[Part]>);

impl Upload {
    pub fn new(parts: Vec<Part>) -> Self {
        Self(parts.into())
    }

    pub fn len(&self) -> u64 {
        self.0.iter().fold(0, |n, p| n.saturating_add(p.len()))
    }

    /// The bytes of it that lie in memory: what is in files doesn't.
    pub fn held(&self) -> usize {
        self.0.iter().map(|p| std::mem::size_of::<Part>() + if let Part::Bytes(b) = p { b.len() } else { 0 }).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The time it may take on a slow connection.
    pub fn time(&self) -> Duration {
        Duration::from_secs(self.len() / SLOWEST)
    }

    pub(crate) fn send(self) -> Sending {
        Sending { left: self.len(), upload: self, at: 0, open: None, to_come: 0, reading: None }
    }
}

impl From<Bytes> for Upload {
    fn from(b: Bytes) -> Self {
        Self::new(vec![Part::Bytes(b)])
    }
}

impl From<Vec<u8>> for Upload {
    fn from(b: Vec<u8>) -> Self {
        Bytes::from(b).into()
    }
}

type Piece = JoinHandle<io::Result<(File, Bytes)>>;

/// An [`Upload`] on its way.
pub(crate) struct Sending {
    upload: Upload,
    at: usize,
    left: u64,
    /// The file that is being read.
    open: Option<File>,
    /// How much of it is still to be read after `reading`.
    to_come: u64,
    reading: Option<Piece>,
}

impl Clone for Sending {
    /// The same again, from the start.
    fn clone(&self) -> Self {
        self.upload.clone().send()
    }
}

/// Reads the next piece of a file (which is opened at first).
fn next_piece(open: Option<File>, file: &Known, start: u64, len: usize) -> io::Result<(File, Bytes)> {
    let mut f = match open {
        Some(f) => f,
        None => {
            let mut f = file.open()?;
            f.seek(SeekFrom::Start(start))?;
            f
        }
    };
    let mut buf = vec![0; len];
    f.read_exact(&mut buf)?;
    Ok((f, buf.into()))
}

impl Body for Sending {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        loop {
            if let Some(piece) = &mut self.reading {
                let Poll::Ready(done) = Pin::new(piece).poll(cx) else { return Poll::Pending };
                self.reading = None;
                let (file, bytes) = match done.map_err(io::Error::other).and_then(|r| r) {
                    Ok(r) => r,
                    Err(e) => {
                        self.at = self.upload.0.len();
                        return Poll::Ready(Some(Err(e)));
                    }
                };
                self.left = self.left.saturating_sub(bytes.len() as u64);
                if self.to_come > 0 {
                    self.open = Some(file);
                } else {
                    self.at += 1;
                }
                return Poll::Ready(Some(Ok(Frame::data(bytes))));
            }
            let Some(part) = self.upload.0.get(self.at).cloned() else { return Poll::Ready(None) };
            match part {
                Part::Bytes(b) => {
                    self.at += 1;
                    if !b.is_empty() {
                        self.left = self.left.saturating_sub(b.len() as u64);
                        return Poll::Ready(Some(Ok(Frame::data(b))));
                    }
                }
                Part::File { len: 0, .. } => self.at += 1,
                Part::File { file, start, len } => {
                    let open = self.open.take();
                    let left = if open.is_some() { self.to_come } else { len };
                    let n = left.min(PIECE as u64);
                    self.reading = Some(tokio::task::spawn_blocking(move || next_piece(open, &file, start, n as usize)));
                    self.to_come = left - n;
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0 && self.reading.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn files_are_sent_a_piece_at_a_time() {
        let path = std::env::temp_dir().join(format!("oxide-upload-{}", std::process::id()));
        let data: Vec<u8> = (0..PIECE * 2 + 77).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let file = Arc::new(Known::look(path.clone()).unwrap());
        let part = |start: u64, len: u64| Part::File { file: file.clone(), start, len };
        let up = Upload::new(vec![
            Part::Bytes(Bytes::from_static(b"<")),
            part(0, file.size),
            Part::Bytes(Bytes::new()),
            part(5, 0),
            part(10, 3),
            Part::Bytes(Bytes::from_static(b">")),
        ]);
        let want = [b"<", &data[..], &data[10..13], b">"].concat();
        assert_eq!(up.len(), want.len() as u64);
        let mut sending = up.clone().send();
        let (mut got, mut largest) = (Vec::new(), 0);
        while let Some(f) = sending.frame().await {
            let f = f.unwrap().into_data().unwrap();
            largest = largest.max(f.len());
            got.extend_from_slice(&f);
            assert_eq!(sending.size_hint().exact(), Some((want.len() - got.len()) as u64));
        }
        assert!(got == want && largest == PIECE && sending.is_end_stream());
        // From the start again.
        assert!(sending.clone().collect().await.unwrap().to_bytes() == want);

        assert_eq!(file.read(10, 3).unwrap(), data[10..13]);
        assert!(file.read(file.size - 1, 2).is_err() && file.read(u64::MAX, 2).is_err());
        // Another file at the same place isn't the one that was chosen.
        std::fs::write(&path, b"other").unwrap();
        assert!(file.read(0, 1).is_err() && up.send().collect().await.is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(Known::look(path).is_none() && Known::look(std::env::temp_dir()).is_none());
    }
}
