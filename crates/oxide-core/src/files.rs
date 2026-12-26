//! Files the user gave to pages: chosen for an `<input type=file>`, or dropped on a page.
//!
//! Where they are stays here, in the browser's process. A page's renderer hears a name, a
//! size and a random [`FileId`], and asks for the contents by that id, a piece at a time.
//! Each renderer has a table of its own: an id says nothing to any other page, and nothing
//! any more once the document it was given to is gone. A file that has changed since is
//! not read.
//!
//! Requests send files from the disk (see [`oxide_net::upload`]), so nothing here holds
//! more than the pieces being read: at most [`READERS`] of [`MAX_READ`] bytes a renderer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::UNIX_EPOCH;

use oxide_js::{BodyPart, ChosenFile, FileId, MAX_READ};
use oxide_net::upload::{Known, Part, Upload};

/// Files that can be given to a page at once.
pub const MAX_CHOSEN: usize = 1000;
/// Files one renderer's documents may hold.
const MAX_FILES: usize = 20_000;
/// Pieces a request may be made of, if files are among them.
const MAX_PARTS: usize = 20_000;
/// Pieces read at a time.
const READERS: usize = 4;
/// Reads that may wait for their turn.
const WAITING: usize = 256;

/// The files the documents of one renderer were given.
pub(crate) struct Files {
    known: Mutex<HashMap<FileId, (u64, Arc<Known>)>>,
    pub readers: Arc<tokio::sync::Semaphore>,
    pub waiting: Arc<tokio::sync::Semaphore>,
}

impl Default for Files {
    fn default() -> Self {
        let places = |n| Arc::new(tokio::sync::Semaphore::new(n));
        Self { known: Mutex::default(), readers: places(READERS), waiting: places(WAITING) }
    }
}

impl Files {
    fn known(&self) -> MutexGuard<'_, HashMap<FileId, (u64, Arc<Known>)>> {
        self.known.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Gives document `doc` the files at `paths`: those that are there, and are files.
    /// (Looks at the disk.)
    pub fn give(&self, doc: u64, paths: Vec<PathBuf>) -> Vec<ChosenFile> {
        let mut out = Vec::new();
        for path in paths.into_iter().take(MAX_CHOSEN) {
            let (Some(name), Some(file), Some(id)) = (path.file_name(), Known::look(path.clone()), new_id()) else { continue };
            let modified = file.modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
            let name = name.to_string_lossy().into_owned();
            let mut known = self.known();
            if known.len() >= MAX_FILES {
                break;
            }
            out.push(ChosenFile { id, name, mime: mime_of(&path).into(), size: file.size, modified });
            known.insert(id, (doc, Arc::new(file)));
        }
        out
    }

    /// Document `doc` is gone, and its files with it.
    pub fn forget(&self, doc: u64) {
        self.known().retain(|_, f| f.0 != doc);
    }

    fn get(&self, id: FileId) -> Option<Arc<Known>> {
        self.known().get(&id).map(|f| f.1.clone())
    }

    /// Reads a piece of a file. (Looks at the disk.)
    pub fn read(&self, id: FileId, start: u64, len: u64) -> Option<Vec<u8>> {
        if len > MAX_READ {
            return None;
        }
        self.get(id)?.read(start, len as usize).ok()
    }

    /// What a request sends. An error if a page names files it wasn't given.
    pub fn upload(&self, parts: Vec<BodyPart>) -> Result<Upload, String> {
        if parts.len() > MAX_PARTS {
            return Err("the request is made of too many pieces".into());
        }
        let part = |p| match p {
            BodyPart::Bytes(b) => Ok(Part::Bytes(b.into())),
            BodyPart::File { id, start, len } => {
                let file = self.get(id).ok_or("no such file")?;
                if start.checked_add(len).is_none_or(|end| end > file.size) {
                    return Err("the file isn't that long".to_string());
                }
                Ok(Part::File { file, start, len })
            }
        };
        parts.into_iter().map(part).collect::<Result<_, _>>().map(Upload::new)
    }
}

fn new_id() -> Option<FileId> {
    let mut b = [0; 16];
    getrandom::fill(&mut b).ok()?;
    Some(FileId(u128::from_le_bytes(b)))
}

/// The type a file's name says it is (empty: unknown).
fn mime_of(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match &*ext {
        "txt" | "log" => "text/plain",
        "htm" | "html" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "xml" => "text/xml",
        "md" => "text/markdown",
        "pdf" => "application/pdf",
        "zip" => "application/x-zip-compressed",
        "gz" => "application/gzip",
        "7z" => "application/x-7z-compressed",
        "rtf" => "application/rtf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "png" => "image/png",
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        "heic" => "image/heic",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/ogg",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "mkv" => "video/x-matroska",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "",
    }
}

/// The endings an `accept` attribute asks for, for the file window. Empty: any file.
pub fn endings(accept: &str) -> Vec<String> {
    const IMAGES: &[&str] = &["png", "jpg", "jpeg", "jfif", "gif", "webp", "avif", "bmp", "ico", "svg", "tif", "tiff", "heic"];
    const AUDIO: &[&str] = &["mp3", "wav", "flac", "m4a", "ogg", "oga", "opus"];
    const VIDEO: &[&str] = &["mp4", "m4v", "webm", "mov", "avi", "mkv"];
    const OTHER: &[&str] = &[
        "txt", "log", "htm", "html", "css", "csv", "js", "mjs", "json", "xml", "md", "pdf", "zip", "gz", "7z", "rtf", "doc", "docx", "xls",
        "xlsx", "ppt", "pptx", "odt", "woff", "woff2", "ttf", "otf",
    ];
    let mut out: Vec<String> = Vec::new();
    for want in accept.split(',').map(|w| w.trim().to_ascii_lowercase()).filter(|w| !w.is_empty()).take(100) {
        let before = out.len();
        if let Some(ext) = want.strip_prefix('.') {
            if (1..=20).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_+".contains(&b)) {
                out.push(ext.into());
            }
        } else {
            let fits = |mime: &str| match want.strip_suffix("/*") {
                Some(kind) => mime.split('/').next() == Some(kind) && !mime.is_empty(),
                None => mime == want || (want == "application/zip" && mime.ends_with("zip-compressed")),
            };
            let all = IMAGES.iter().chain(AUDIO).chain(VIDEO).chain(OTHER);
            out.extend(all.filter(|e| fits(mime_of(Path::new(&format!("x.{e}"))))).map(|e| e.to_string()));
        }
        // Something this doesn't know: better all files than not the right one.
        if out.len() == before {
            return Vec::new();
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|e| seen.insert(e.clone()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_only_reach_the_files_they_were_given() {
        let dir = std::env::temp_dir().join(format!("oxide-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.TXT");
        std::fs::write(&path, b"hello").unwrap();
        let (files, other) = (Files::default(), Files::default());
        let given = files.give(3, vec![dir.clone(), dir.join("none"), path.clone()]);
        let [f] = &given[..] else { panic!("{given:?}") };
        assert_eq!((&*f.name, &*f.mime, f.size), ("notes.TXT", "text/plain", 5));
        assert!(f.modified > 1_600_000_000_000);
        assert_eq!(files.read(f.id, 1, 3).unwrap(), b"ell");
        assert!(files.read(f.id, 3, 3).is_none() && files.read(f.id, u64::MAX, 1).is_none());
        assert!(files.read(f.id, 0, u64::MAX).is_none() && files.read(FileId(f.id.0 ^ 1), 0, 1).is_none());
        // To another page the same id is nothing.
        assert!(other.read(f.id, 0, 1).is_none());
        let part = |id, start, len| vec![BodyPart::Bytes(b"<".to_vec()), BodyPart::File { id, start, len }];
        assert_eq!(files.upload(part(f.id, 0, 5)).unwrap().len(), 6);
        assert!(files.upload(part(f.id, 0, 6)).is_err() && files.upload(part(f.id, u64::MAX, 2)).is_err());
        assert!(other.upload(part(f.id, 0, 5)).is_err() && files.upload(part(FileId(0), 0, 0)).is_err());
        assert!(files.upload(vec![BodyPart::Bytes(Vec::new()); MAX_PARTS + 1]).is_err());
        // The same file twice is known by two numbers.
        assert_ne!(files.give(4, vec![path.clone()])[0].id, f.id);
        files.forget(3);
        assert!(files.read(f.id, 0, 1).is_none());
        assert!(files.give(4, vec![path; MAX_CHOSEN + 5]).len() == MAX_CHOSEN);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn accept_lists() {
        assert_eq!(endings(".PDF, .tar.gz,.docx"), Vec::<String>::new(), "an ending the file window can't ask for");
        assert_eq!(endings(".PDF,.docx, .pdf"), ["pdf", "docx"]);
        assert!(endings("image/*").contains(&"png".to_string()) && !endings("image/*").contains(&"pdf".to_string()));
        assert_eq!(endings("image/png"), ["png"]);
        assert!(endings("image/png,application/x-of-its-own").is_empty() && endings("").is_empty() && endings("*/*").is_empty());
        assert!(endings(".a;*.b").is_empty() && endings(".a\0b").is_empty());
        assert!(endings(&".x,".repeat(100_000)).len() == 1);
    }
}
