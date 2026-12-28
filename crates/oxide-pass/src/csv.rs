//! Reading password export CSV files from other browsers and managers, and writing ours.
//!
//! All input is untrusted: sizes, row counts, and field lengths are bounded, passwords and notes
//! live in [`Secret`] (wiped on drop and hidden in `Debug`), and nothing from the file is ever
//! placed into an error message or panic.

use zeroize::Zeroizing;

use crate::secret::Secret;

/// Maximum input file size accepted by [`read`] (10 MiB).
pub const MAX_BYTES: usize = 10 << 20;
/// Maximum number of kept rows returned by [`read`].
pub const MAX_ROWS: usize = 20_000;
const MAX_COLUMNS: usize = 500;
/// Maximum characters in one kept field; a longer url, username, or password skips the row, and a longer note is cut.
pub const MAX_FIELD: usize = 10_000;

/// One password entry read from or written to a CSV file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub urls: Vec<String>,
    pub username: String,
    pub password: Secret,
    pub note: Secret,
}

/// Why a CSV file could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CsvError {
    #[error("The file is too large.")]
    TooLarge,
    #[error("This isn't a text file.")]
    NotText,
    #[error("This file has no columns for an address and a password in its first line.")]
    NoColumns,
    #[error("The file ends in the middle of a field.")]
    Broken,
}

/// The result of reading a CSV file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Read {
    pub rows: Vec<Row>,
    /// Rows without a password, notes, cards.
    pub empty: usize,
    /// Too long or malformed.
    pub skipped: usize,
    /// Entries with what makes one-time codes, which aren't read.
    pub codes: usize,
    /// Entries whose note was too long, and is cut.
    pub cut: usize,
    /// There were more than `MAX_ROWS`.
    pub more: bool,
}

const HEADER_LINE: &str = "name,url,username,password,note\r\n";

const URL_HEADERS: &[&str] = &["url", "urls", "login_uri", "website", "origin", "hostname", "web site"];
const USERNAME_HEADERS: &[&str] = &["username", "login_username", "user", "login", "account", "user name"];
const PASSWORD_HEADERS: &[&str] = &["password", "login_password"];
const NOTE_HEADERS: &[&str] = &["note", "notes", "comment", "comments", "extra"];
const NAME_HEADERS: &[&str] = &["name", "title"];
const CODE_HEADERS: &[&str] = &["login_totp", "otpauth", "totp", "otpsecret", "otpurl"];

/// Reads a password export CSV from UTF-8 or BOM-prefixed UTF-16 bytes.
pub fn read(bytes: &[u8]) -> Result<Read, CsvError> {
    if bytes.len() > MAX_BYTES {
        return Err(CsvError::TooLarge);
    }

    let text = decode_text(bytes)?;
    let s = text.as_str();

    // Skip leading empty or space-only lines without consuming tabs (tabs may be the separator).
    let mut pos = skip_blank_lines(s, 0, b'\t');
    if pos >= s.len() {
        return Err(CsvError::NoColumns);
    }

    let sep = detect_separator(s, pos);
    let header_raw = parse_header_row(s, &mut pos, sep)?;
    let cols = resolve_columns(&header_raw)?;

    let mut out = Read::default();
    loop {
        pos = skip_blank_lines(s, pos, sep);
        if pos >= s.len() {
            break;
        }

        let parsed = parse_data_row(s, &mut pos, sep, &cols)?;
        if parsed.has_nul {
            out.skipped += 1;
            continue;
        }

        if let Some(row_type) = parsed.row_type.as_deref() {
            let t = row_type.trim();
            if !t.is_empty() && !t.eq_ignore_ascii_case("login") {
                out.empty += 1;
                continue;
            }
        }

        let Some(mut password) = parsed.password else {
            out.empty += 1;
            continue;
        };
        if password.is_empty() {
            out.empty += 1;
            continue;
        }

        let url_raw = parsed.url.unwrap_or_default();
        let mut username = match parsed.username {
            Some(u) if !u.is_empty() => u,
            _ => parsed.email.unwrap_or_default(),
        };

        if exceeds_chars(&url_raw, MAX_FIELD) || exceeds_chars(&username, MAX_FIELD) || exceeds_chars(&password, MAX_FIELD) {
            out.skipped += 1;
            continue;
        }

        if out.rows.len() >= MAX_ROWS {
            out.more = true;
            break;
        }

        let urls = split_urls(&url_raw, cols.multi_url);
        let name = parsed.name.map_or_else(String::new, |z| take_capped_string(z, MAX_FIELD));
        out.codes += usize::from(parsed.code);
        out.cut += usize::from(parsed.note.as_ref().is_some_and(|n| exceeds_chars(n, MAX_FIELD)));
        let note = parsed.note.map_or_else(|| Secret::new(String::new()), |z| take_capped_secret(z, MAX_FIELD));
        let row = Row { name, urls, username: std::mem::take(&mut *username), password: Secret::new(std::mem::take(&mut *password)), note };
        out.rows.push(row);
    }

    Ok(out)
}

/// url, user, password, note, name -> the form Google and Chrome take
pub fn write<'a>(rows: impl IntoIterator<Item = &'a Row>) -> Zeroizing<String> {
    let rows: Vec<&'a Row> = rows.into_iter().collect();

    let mut total = HEADER_LINE.len();
    for row in &rows {
        let base = encoded_len(&row.name)
            .saturating_add(1)
            .saturating_add(1)
            .saturating_add(encoded_len(&row.username))
            .saturating_add(1)
            .saturating_add(encoded_len(row.password.show()))
            .saturating_add(1)
            .saturating_add(encoded_len(row.note.show()))
            .saturating_add(2);
        if row.urls.is_empty() {
            total = total.saturating_add(base);
        } else {
            for url in &row.urls {
                total = total.saturating_add(base).saturating_add(encoded_len(url));
            }
        }
    }

    let mut out = Zeroizing::new(String::with_capacity(total));
    out.push_str(HEADER_LINE);

    for row in rows {
        if row.urls.is_empty() {
            write_row(&mut out, row, "");
        } else {
            for url in &row.urls {
                write_row(&mut out, row, url);
            }
        }
    }

    out
}

fn write_row(out: &mut String, row: &Row, url: &str) {
    write_field(out, &row.name);
    out.push(',');
    write_field(out, url);
    out.push(',');
    write_field(out, &row.username);
    out.push(',');
    write_field(out, row.password.show());
    out.push(',');
    write_field(out, row.note.show());
    out.push_str("\r\n");
}

fn needs_quotes(s: &str) -> bool {
    let b = s.as_bytes();
    matches!(b.first(), Some(b' ')) || matches!(b.last(), Some(b' ')) || b.iter().any(|&c| matches!(c, b',' | b'"' | b'\r' | b'\n'))
}

fn encoded_len(s: &str) -> usize {
    if needs_quotes(s) { 2 + s.len() + s.bytes().filter(|&b| b == b'"').count() } else { s.len() }
}

fn write_field(out: &mut String, s: &str) {
    if !needs_quotes(s) {
        out.push_str(s);
        return;
    }
    out.push('"');
    let mut rest = s;
    while let Some(i) = rest.find('"') {
        out.push_str(&rest[..i]);
        out.push_str("\"\"");
        rest = &rest[i + 1..];
    }
    out.push_str(rest);
    out.push('"');
}

enum DecodedText<'a> {
    Borrowed(&'a str),
    Owned(Zeroizing<String>),
}

impl DecodedText<'_> {
    fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(s) => s.as_str(),
        }
    }
}

fn decode_text(bytes: &[u8]) -> Result<DecodedText<'_>, CsvError> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(rest).map(DecodedText::Borrowed).map_err(|_| CsvError::NotText);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, u16::from_le_bytes).map(DecodedText::Owned);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, u16::from_be_bytes).map(DecodedText::Owned);
    }
    std::str::from_utf8(bytes).map(DecodedText::Borrowed).map_err(|_| CsvError::NotText)
}

fn decode_utf16(bytes: &[u8], from_bytes: fn([u8; 2]) -> u16) -> Result<Zeroizing<String>, CsvError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(CsvError::NotText);
    }

    // First pass validates UTF-16 and computes exact UTF-8 byte length so the buffer never reallocates.
    let mut utf8_len = 0usize;
    for ch in char::decode_utf16(bytes.as_chunks::<2>().0.iter().map(|c| from_bytes(*c))) {
        let ch = ch.map_err(|_| CsvError::NotText)?;
        utf8_len = utf8_len.saturating_add(ch.len_utf8());
    }

    let mut out = Zeroizing::new(String::with_capacity(utf8_len));
    for ch in char::decode_utf16(bytes.as_chunks::<2>().0.iter().map(|c| from_bytes(*c))) {
        let ch = ch.map_err(|_| CsvError::NotText)?;
        out.push(ch);
    }
    Ok(out)
}

fn skip_blank_lines(s: &str, mut pos: usize, sep: u8) -> usize {
    let b = s.as_bytes();
    loop {
        let mut i = pos;
        while i < b.len() && (b[i] == b' ' || (sep != b'\t' && b[i] == b'\t')) {
            i += 1;
        }
        if i >= b.len() {
            return b.len();
        }
        if b[i] == b'\r' {
            pos = if i + 1 < b.len() && b[i + 1] == b'\n' { i + 2 } else { i + 1 };
        } else if b[i] == b'\n' {
            pos = i + 1;
        } else {
            return pos;
        }
    }
}

fn detect_separator(s: &str, mut pos: usize) -> u8 {
    let b = s.as_bytes();
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut has_semi = false;
    let mut has_tab = false;

    while pos < b.len() {
        let c = b[pos];
        if in_quotes {
            if c == b'"' {
                if pos + 1 < b.len() && b[pos + 1] == b'"' {
                    pos += 2;
                    continue;
                }
                in_quotes = false;
            }
            pos += 1;
        } else {
            match c {
                b'\r' | b'\n' => break,
                b'"' if at_field_start => {
                    in_quotes = true;
                    at_field_start = false;
                }
                b',' => return b',',
                b';' => {
                    has_semi = true;
                    at_field_start = true;
                }
                b'\t' => {
                    has_tab = true;
                    at_field_start = true;
                }
                _ => {
                    at_field_start = false;
                }
            }
            pos += 1;
        }
    }

    if has_semi {
        b';'
    } else if has_tab {
        b'\t'
    } else {
        b','
    }
}

struct Columns {
    url: usize,
    multi_url: bool,
    username: Option<usize>,
    email: Option<usize>,
    password: usize,
    note: Option<usize>,
    name: Option<usize>,
    row_type: Option<usize>,
    code: Option<usize>,
}

fn resolve_columns(headers: &[String]) -> Result<Columns, CsvError> {
    if headers.len() > MAX_COLUMNS {
        return Err(CsvError::NoColumns);
    }
    let norm: Vec<String> = headers.iter().map(|h| h.trim().to_ascii_lowercase()).collect();

    let url = find_col(&norm, URL_HEADERS).ok_or(CsvError::NoColumns)?;
    let password = find_col(&norm, PASSWORD_HEADERS).ok_or(CsvError::NoColumns)?;
    let multi_url = norm.get(url).is_some_and(|h| h == "login_uri" || h == "urls");

    Ok(Columns {
        url,
        multi_url,
        username: find_col(&norm, USERNAME_HEADERS),
        email: find_col(&norm, &["email"]),
        password,
        note: find_col(&norm, NOTE_HEADERS),
        name: find_col(&norm, NAME_HEADERS),
        row_type: find_col(&norm, &["type"]),
        code: find_col(&norm, CODE_HEADERS),
    })
}

fn find_col(headers: &[String], names: &[&str]) -> Option<usize> {
    for &want in names {
        if let Some(idx) = headers.iter().position(|h| h == want) {
            return Some(idx);
        }
    }
    None
}

enum FieldKind {
    Unquoted { start: usize, end: usize },
    Quoted { inner_start: usize, close_quote: usize, tail_end: usize, decoded_len: usize, has_escaped: bool },
}

struct ScannedField {
    kind: FieldKind,
    has_nul: bool,
    row_ended: bool,
}

fn scan_field(s: &str, pos: &mut usize, sep: u8) -> Result<ScannedField, CsvError> {
    let b = s.as_bytes();
    let mut i = *pos;
    let mut has_nul = false;

    let kind = if i < b.len() && b[i] == b'"' {
        let inner_start = i + 1;
        i = inner_start;
        let mut has_escaped = false;
        let mut escaped_count = 0usize;

        loop {
            while i < b.len() && b[i] != b'"' {
                if b[i] == 0 {
                    has_nul = true;
                }
                i += 1;
            }
            if i >= b.len() {
                return Err(CsvError::Broken);
            }
            if i + 1 < b.len() && b[i + 1] == b'"' {
                has_escaped = true;
                escaped_count += 1;
                i += 2;
                continue;
            }
            break;
        }

        let close_quote = i;
        i += 1;
        let tail_start = i;
        while i < b.len() && b[i] != sep && b[i] != b'\r' && b[i] != b'\n' {
            if b[i] == 0 {
                has_nul = true;
            }
            i += 1;
        }
        let tail_end = i;
        let decoded_len = (close_quote - inner_start - escaped_count) + (tail_end - tail_start);
        FieldKind::Quoted { inner_start, close_quote, tail_end, decoded_len, has_escaped }
    } else {
        let start = i;
        while i < b.len() && b[i] != sep && b[i] != b'\r' && b[i] != b'\n' {
            if b[i] == 0 {
                has_nul = true;
            }
            i += 1;
        }
        FieldKind::Unquoted { start, end: i }
    };

    let row_ended = if i < b.len() && b[i] == sep {
        i += 1;
        false
    } else if i < b.len() && b[i] == b'\r' {
        i += if i + 1 < b.len() && b[i + 1] == b'\n' { 2 } else { 1 };
        true
    } else if i < b.len() && b[i] == b'\n' {
        i += 1;
        true
    } else {
        true
    };

    *pos = i;
    Ok(ScannedField { kind, has_nul, row_ended })
}

fn extract_field(s: &str, kind: FieldKind) -> Zeroizing<String> {
    match kind {
        FieldKind::Unquoted { start, end } => Zeroizing::new(s.get(start..end).unwrap_or_default().to_owned()),
        FieldKind::Quoted { inner_start, close_quote, tail_end, decoded_len, has_escaped } => {
            if !has_escaped && tail_end <= close_quote + 1 {
                return Zeroizing::new(s.get(inner_start..close_quote).unwrap_or_default().to_owned());
            }
            let mut out = Zeroizing::new(String::with_capacity(decoded_len));
            let inner = s.get(inner_start..close_quote).unwrap_or_default();
            if !has_escaped {
                out.push_str(inner);
            } else {
                let mut rest = inner;
                while let Some(idx) = rest.find("\"\"") {
                    if let Some(chunk) = rest.get(..idx + 1) {
                        out.push_str(chunk);
                    }
                    rest = rest.get(idx + 2..).unwrap_or_default();
                }
                out.push_str(rest);
            }
            if let Some(tail) = s.get(close_quote + 1..tail_end) {
                out.push_str(tail);
            }
            out
        }
    }
}

fn parse_header_row(s: &str, pos: &mut usize, sep: u8) -> Result<Vec<String>, CsvError> {
    let mut headers = Vec::new();
    loop {
        let field = scan_field(s, pos, sep)?;
        let mut text = extract_field(s, field.kind);
        headers.push(std::mem::take(&mut *text));
        if field.row_ended {
            break;
        }
    }
    Ok(headers)
}

#[derive(Default)]
struct ParsedRow {
    url: Option<Zeroizing<String>>,
    username: Option<Zeroizing<String>>,
    email: Option<Zeroizing<String>>,
    password: Option<Zeroizing<String>>,
    note: Option<Zeroizing<String>>,
    name: Option<Zeroizing<String>>,
    row_type: Option<Zeroizing<String>>,
    code: bool,
    has_nul: bool,
}

fn parse_data_row(s: &str, pos: &mut usize, sep: u8, cols: &Columns) -> Result<ParsedRow, CsvError> {
    let mut row = ParsedRow::default();
    let mut idx = 0usize;

    loop {
        let field = scan_field(s, pos, sep)?;
        if field.has_nul {
            row.has_nul = true;
        }

        if idx == cols.url {
            row.url = Some(extract_field(s, field.kind));
        } else if idx == cols.password {
            row.password = Some(extract_field(s, field.kind));
        } else if cols.username == Some(idx) {
            row.username = Some(extract_field(s, field.kind));
        } else if cols.email == Some(idx) {
            row.email = Some(extract_field(s, field.kind));
        } else if cols.note == Some(idx) {
            row.note = Some(extract_field(s, field.kind));
        } else if cols.name == Some(idx) {
            row.name = Some(extract_field(s, field.kind));
        } else if cols.row_type == Some(idx) {
            row.row_type = Some(extract_field(s, field.kind));
        } else if cols.code == Some(idx) {
            row.code = !extract_field(s, field.kind).trim().is_empty();
        }

        if field.row_ended {
            break;
        }
        idx += 1;
    }

    Ok(row)
}

fn exceeds_chars(s: &str, max: usize) -> bool {
    // Fast byte check: if len <= max, character count cannot exceed max.
    s.len() > max && s.chars().nth(max).is_some()
}

fn take_capped_secret(mut z: Zeroizing<String>, max_chars: usize) -> Secret {
    if z.len() > max_chars
        && let Some((byte_idx, _)) = z.char_indices().nth(max_chars)
    {
        // Copy prefix into a fresh String so dropping `z` wipes the full original buffer.
        return Secret::new(z.get(..byte_idx).unwrap_or_default().to_owned());
    }
    Secret::new(std::mem::take(&mut *z))
}

fn take_capped_string(mut z: Zeroizing<String>, max_chars: usize) -> String {
    if z.len() > max_chars
        && let Some((byte_idx, _)) = z.char_indices().nth(max_chars)
    {
        return z.get(..byte_idx).unwrap_or_default().to_owned();
    }
    std::mem::take(&mut *z)
}

fn split_urls(raw: &str, allow_multi: bool) -> Vec<String> {
    if !allow_multi {
        let trimmed = raw.trim();
        return if trimmed.is_empty() { Vec::new() } else { vec![trimmed.to_owned()] };
    }

    let mut urls = Vec::new();
    let mut start = 0usize;
    for (i, _) in raw.match_indices(',') {
        let after = raw.get(i + 1..).unwrap_or_default();
        if starts_with_scheme(after) {
            let part = raw.get(start..i).unwrap_or_default().trim();
            if !part.is_empty() {
                urls.push(part.to_owned());
            }
            start = i + 1;
        }
    }
    let last = raw.get(start..).unwrap_or_default().trim();
    if !last.is_empty() {
        urls.push(last.to_owned());
    }
    urls
}

fn starts_with_scheme(s: &str) -> bool {
    let bytes = s.trim_start().as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let mut i = 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'+' | b'-' | b'.')) {
        i += 1;
    }
    bytes.get(i..i + 3) == Some(b"://")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, urls: &[&str], username: &str, password: &str, note: &str) -> Row {
        Row {
            name: name.to_owned(),
            urls: urls.iter().map(|u| (*u).to_owned()).collect(),
            username: username.to_owned(),
            password: Secret::new(password),
            note: Secret::new(note),
        }
    }

    #[test]
    fn reads_chrome_export() {
        let data = b"name,url,username,password,note\nExample,https://example.com/login,alice@example.com,s3cr3t,work account\n";
        let got = read(data).unwrap();
        assert_eq!(got.empty, 0);
        assert_eq!(got.skipped, 0);
        assert!(!got.more);
        assert_eq!(got.rows, vec![row("Example", &["https://example.com/login"], "alice@example.com", "s3cr3t", "work account")]);
    }

    #[test]
    fn reads_firefox_export() {
        let data = concat!(
            "\"url\",\"username\",\"password\",\"httpRealm\",\"formActionOrigin\",\"guid\",\"timeCreated\",\"timeLastUsed\",\"timePasswordChanged\"\r\n",
            "\"https://mozilla.org\",\"fox\",\"hunter2\",\"\",\"https://mozilla.org\",\"{abc}\",\"1\",\"2\",\"3\"\r\n",
        );
        let got = read(data.as_bytes()).unwrap();
        assert_eq!(got.rows, vec![row("", &["https://mozilla.org"], "fox", "hunter2", "")]);
    }

    #[test]
    fn reads_bitwarden_export_with_note_and_multiple_uris() {
        let data = concat!(
            "folder,favorite,type,name,notes,fields,reprompt,login_uri,login_username,login_password,login_totp\n",
            ",0,note,Recovery Codes,1234-5678,,,,,,\n",
            ",0,card,Bank Card,pin 0000,,,,,,\n",
            "Work,1,login,Portal,main note,,0,\"https://portal.example.com/a,b,https://m.portal.example.com, androidapp://com.example.portal\",bob,p@ss!,\n",
        );
        let got = read(data.as_bytes()).unwrap();
        assert_eq!(got.empty, 2);
        assert_eq!(got.skipped, 0);
        assert_eq!(
            got.rows,
            vec![row(
                "Portal",
                &["https://portal.example.com/a,b", "https://m.portal.example.com", "androidapp://com.example.portal"],
                "bob",
                "p@ss!",
                "main note",
            )]
        );
    }

    #[test]
    fn reads_onepassword_export() {
        let data = concat!(
            "Title,Url,Username,Password,OTPAuth,Favorite,Archived,Tags,Notes\n",
            "GitHub,https://github.com,octocat,gh_pass,otpauth://totp/x,false,false,dev,ssh key backup\n",
        );
        let got = read(data.as_bytes()).unwrap();
        assert_eq!(got.rows, vec![row("GitHub", &["https://github.com"], "octocat", "gh_pass", "ssh key backup")]);
        assert_eq!((got.codes, got.cut), (1, 0));
    }

    #[test]
    fn reads_apple_export() {
        let data = concat!("Title,URL,Username,Password,Notes,OTPAuth\n", "iCloud,https://icloud.com,jane@icloud.com,apple-pw,family,\n",);
        let got = read(data.as_bytes()).unwrap();
        assert_eq!(got.rows, vec![row("iCloud", &["https://icloud.com"], "jane@icloud.com", "apple-pw", "family")]);
    }

    #[test]
    fn reads_keepassxc_export() {
        let data = concat!(
            "\"Group\",\"Title\",\"Username\",\"Password\",\"URL\",\"Notes\",\"TOTP\",\"Icon\",\"Last Modified\",\"Created\"\n",
            "\"Root/Web\",\"Forum\",\"nick\",\"kp-secret\",\"https://forum.example\",\"old board\",\"\",\"0\",\"2025\",\"2024\"\n",
        );
        let got = read(data.as_bytes()).unwrap();
        assert_eq!(got.rows, vec![row("Forum", &["https://forum.example"], "nick", "kp-secret", "old board")]);
        assert_eq!(got.codes, 0, "the column is there, and empty");
    }

    #[test]
    fn handles_quotes_commas_line_breaks_and_lenient_fields() {
        let data = concat!(
            "name,url,username,password,note\r\n",
            "\"A, \"\"B\"\"\",https://ex.com,\"u\"tail,\"p\"\"w\",\"line1\r\nline2\rline3\nend\"\r",
            "\r\n",
            "   \n",
            "mid\"quote, https://two.example , user , pw ,note\n",
        );
        let got = read(data.as_bytes()).unwrap();
        assert_eq!(
            got.rows,
            vec![
                row("A, \"B\"", &["https://ex.com"], "utail", "p\"w", "line1\r\nline2\rline3\nend"),
                row("mid\"quote", &["https://two.example"], " user ", " pw ", "note"),
            ]
        );
        assert_eq!(got.empty, 0);
        assert_eq!(got.skipped, 0);
    }

    #[test]
    fn handles_shuffled_columns_priority_email_fallback_and_separators() {
        // Priority: url beats origin; username beats account; email used when username cell is empty.
        let data = concat!(
            "login_password;origin;URL;account;username;email;extra;title\n",
            "pw1;https://ignored;https://chosen;acc1;user1;e1@x;note1;T1\n",
            "pw2;https://ignored;https://chosen2;acc2;;e2@x;note2;T2\n",
        );
        let got = read(data.as_bytes()).unwrap();
        assert_eq!(
            got.rows,
            vec![row("T1", &["https://chosen"], "user1", "pw1", "note1"), row("T2", &["https://chosen2"], "e2@x", "pw2", "note2"),]
        );

        // Tab separator with email-only username and proton multi-url "urls" column.
        let tsv = "password\temail\turls\nsecret\tme@ex.com\thttps://a.ex,https://b.ex\n";
        let got_tsv = read(tsv.as_bytes()).unwrap();
        assert_eq!(got_tsv.rows, vec![row("", &["https://a.ex", "https://b.ex"], "me@ex.com", "secret", "")]);
    }

    #[test]
    fn strips_utf8_bom() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"url,username,password\nhttps://bom.example,u,p\n");
        let got = read(&bytes).unwrap();
        assert_eq!(got.rows, vec![row("", &["https://bom.example"], "u", "p", "")]);
    }

    #[test]
    fn reads_utf16_le_and_be_with_bom() {
        let text = "name,url,username,password,note\r\nCafé,https://ex.com,alice,päss🔑,hi\r\n";

        let mut le = vec![0xFF, 0xFE];
        let mut be = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            le.extend_from_slice(&unit.to_le_bytes());
            be.extend_from_slice(&unit.to_be_bytes());
        }

        let expected = vec![row("Café", &["https://ex.com"], "alice", "päss🔑", "hi")];
        assert_eq!(read(&le).unwrap().rows, expected);
        assert_eq!(read(&be).unwrap().rows, expected);

        // Odd length and unpaired surrogate are rejected as NotText.
        assert_eq!(read(&[0xFF, 0xFE, b'a']), Err(CsvError::NotText));
        assert_eq!(read(&[0xFF, 0xFE, 0x00, 0xD8]), Err(CsvError::NotText));
        assert_eq!(read(&[0xFE, 0xFF, 0xD8, 0x00]), Err(CsvError::NotText));
    }

    #[test]
    fn rejects_unterminated_quote_as_broken() {
        assert_eq!(read(b"url,password\n\"https://ex.com,secret"), Err(CsvError::Broken));
        assert_eq!(read(b"\"url,password\nhttps://ex.com,secret"), Err(CsvError::Broken));
        assert_eq!(read(b"url,password\nhttps://ex.com,\"abc\"\""), Err(CsvError::Broken));
    }

    #[test]
    fn rejects_missing_required_columns_and_invalid_files() {
        assert_eq!(read(b""), Err(CsvError::NoColumns));
        assert_eq!(read(b"\r\n\n"), Err(CsvError::NoColumns));
        assert_eq!(read(b"name,username,note\na,b,c\n"), Err(CsvError::NoColumns));
        assert_eq!(read(b"url,username\nhttps://a,b\n"), Err(CsvError::NoColumns));
        assert_eq!(read(b"password,username\nsec,b\n"), Err(CsvError::NoColumns));
        assert_eq!(read(&[0xFF, 0x80, 0x80]), Err(CsvError::NotText));

        let big = vec![b'a'; MAX_BYTES + 1];
        assert_eq!(read(&big), Err(CsvError::TooLarge));
    }

    #[test]
    fn caps_at_max_rows_and_sets_more_flag() {
        let mut csv = String::from("url,password\n");
        for i in 0..MAX_ROWS {
            csv.push_str(&format!("https://ex.com/{i},p\n"));
        }
        let exact = read(csv.as_bytes()).unwrap();
        assert_eq!(exact.rows.len(), MAX_ROWS);
        assert!(!exact.more);

        csv.push_str("https://ex.com/extra,p\n");
        let over = read(csv.as_bytes()).unwrap();
        assert_eq!(over.rows.len(), MAX_ROWS);
        assert!(over.more);
    }

    #[test]
    fn enforces_max_field_nul_and_row_width_rules() {
        let long_field = "a".repeat(MAX_FIELD + 1);
        let long_note = "é".repeat(MAX_FIELD + 5);
        let data = format!(
            "name,url,username,password,note\n\
             ok,https://a,u,p,{long_note}\n\
             badurl,{long_field},u,p,\n\
             baduser,https://b,{long_field},p,\n\
             badpw,https://c,u,{long_field},\n\
             nul,https://d,u,p\0x,\n\
             short,https://e\n\
             extra,https://f,u,p,n,ignored1,ignored2\n\
             nourl,,u,p,\n"
        );
        let got = read(data.as_bytes()).unwrap();
        assert_eq!(got.empty, 1); // short row has empty password
        assert_eq!(got.skipped, 4); // badurl, baduser, badpw, nul
        assert_eq!(got.rows.len(), 3);
        assert_eq!(got.rows[0].note.show().chars().count(), MAX_FIELD);
        assert_eq!(got.rows[1], row("extra", &["https://f"], "u", "p", "n"));
        assert_eq!(got.rows[2], row("nourl", &[], "u", "p", ""));
    }

    #[test]
    fn does_not_split_commas_in_regular_url_column() {
        let data = b"url,password\n\"https://a.ex,https://b.ex\",secret\n";
        let got = read(data).unwrap();
        assert_eq!(got.rows[0].urls, vec!["https://a.ex,https://b.ex"]);
    }

    #[test]
    fn round_trips_write_and_read() {
        let input = vec![
            row("Simple", &["https://example.com"], "alice", "secret", "plain note"),
            row(" Leading ", &[], " user ", " p\"w,with\r\nlines ", " trailing "),
            row("Multi", &["https://one.example", "https://two.example"], "bob", "pw2", "a,b"),
        ];

        let written = write(&input);
        assert!(written.starts_with("name,url,username,password,note\r\n"));
        assert!(!written.starts_with('\u{FEFF}'));
        assert_eq!(written.capacity(), written.len());

        let parsed = read(written.as_bytes()).unwrap();
        assert_eq!(parsed.empty, 0);
        assert_eq!(parsed.skipped, 0);
        assert!(!parsed.more);
        assert_eq!(
            parsed.rows,
            vec![
                row("Simple", &["https://example.com"], "alice", "secret", "plain note"),
                row(" Leading ", &[], " user ", " p\"w,with\r\nlines ", " trailing "),
                row("Multi", &["https://one.example"], "bob", "pw2", "a,b"),
                row("Multi", &["https://two.example"], "bob", "pw2", "a,b"),
            ]
        );
    }

    #[test]
    fn garbage_inputs_never_panic() {
        let alphabet = b"\",;\r\n ab";
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        let mut buf = Vec::with_capacity(256);
        for case in 0..1_000 {
            buf.clear();
            if case % 3 == 0 {
                buf.extend_from_slice(b"url,password\n");
            }
            let len = (next() as usize) % 128;
            for _ in 0..len {
                let idx = (next() as usize) % alphabet.len();
                buf.push(alphabet[idx]);
            }
            let _ = read(&buf);
        }
    }

    #[test]
    fn debug_output_hides_password_and_note() {
        let secret_pw = "super-secret-password-999";
        let secret_note = "private-recovery-phrase-777";
        let r = row("Site", &["https://example.com"], "alice", secret_pw, secret_note);
        let res = Read { rows: vec![r.clone()], ..Read::default() };

        let row_dbg = format!("{r:?}");
        let res_dbg = format!("{res:?}");
        assert!(!row_dbg.contains(secret_pw));
        assert!(!row_dbg.contains(secret_note));
        assert!(!res_dbg.contains(secret_pw));
        assert!(!res_dbg.contains(secret_note));
    }

    #[test]
    fn error_messages_are_plain_english() {
        assert_eq!(CsvError::TooLarge.to_string(), "The file is too large.");
        assert_eq!(CsvError::NotText.to_string(), "This isn't a text file.");
        assert_eq!(CsvError::NoColumns.to_string(), "This file has no columns for an address and a password in its first line.");
        assert_eq!(CsvError::Broken.to_string(), "The file ends in the middle of a field.");
    }
}
