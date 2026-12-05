//! The attachment tool. Listing is separate from reading, and reading opens a
//! document only. Junk, Deleted, and anything that is not a pdf or a text file stay closed.

use std::io::Read;

use flate2::read::ZlibDecoder;

use crate::net::json_string;

/// Decoded bytes the tool will accept. Larger files are named and left closed.
pub const MAX_BYTES: u64 = 8 << 20;
/// Text returned from one file, so a huge document cannot flood the reply.
const MAX_TEXT: usize = 12_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub inline: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A pdf or a text file. The tool may read it.
    Document,
    /// An inline picture, usually a signature. Named, not opened.
    Inline,
    /// A program, a script, a web page, or some other file. Named, not opened.
    Closed,
}

pub fn kind(file: &File) -> Kind {
    if file.inline && file.mime.to_ascii_lowercase().starts_with("image/") {
        return Kind::Inline;
    }
    if is_document(&file.name, &file.mime) {
        Kind::Document
    } else {
        Kind::Closed
    }
}

pub fn blocked_folder(parent: &str, junk: Option<&str>, deleted: Option<&str>) -> bool {
    !parent.is_empty() && (Some(parent) == junk || Some(parent) == deleted)
}

pub fn parse_list(body: &str) -> Vec<File> {
    objects(body, "value")
        .into_iter()
        .filter_map(|object| {
            let name = json_string(&object, "name")?;
            if name.is_empty() {
                return None;
            }
            Some(File {
                id: json_string(&object, "id").unwrap_or_default(),
                name,
                mime: json_string(&object, "contentType").unwrap_or_default(),
                size: json_u64(&object, "size").unwrap_or(0),
                inline: object.contains("\"isInline\":true")
                    || object.contains("\"isInline\": true"),
            })
        })
        .collect()
}

/// The file the caller named: an exact name, then a unique case-insensitive name.
pub fn pick<'a>(files: &'a [File], want: &str) -> Result<&'a File, String> {
    let want = want.trim();
    if want.is_empty() {
        return Err("name the attachment".into());
    }
    if let Some(file) = files.iter().find(|file| file.name == want) {
        return Ok(file);
    }
    let matches: Vec<_> = files
        .iter()
        .filter(|file| file.name.eq_ignore_ascii_case(want))
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(format!("no attachment {want}")),
        _ => Err(format!("more than one attachment is named {want}")),
    }
}

pub fn list_line(file: &File) -> String {
    let kind = match kind(file) {
        Kind::Document => "document",
        Kind::Inline => "inline",
        Kind::Closed => "closed",
    };
    format!(
        "{}\t{}\t{}\t{kind}",
        file.name,
        if file.mime.is_empty() {
            "unknown"
        } else {
            file.mime.as_str()
        },
        file.size
    )
}

/// Why a document was not opened, or nothing when it may be read.
pub fn refuse(file: &File, in_junk_or_trash: bool) -> Option<&'static str> {
    if in_junk_or_trash {
        return Some("this message is in Junk or Deleted, so its attachments stay closed");
    }
    if file.size > MAX_BYTES {
        return Some("the file is larger than 8 MB, so it stays closed");
    }
    match kind(file) {
        Kind::Document => None,
        Kind::Inline => Some("an inline picture stays closed"),
        Kind::Closed => {
            Some("LucinaMail reads a pdf or a text file, and leaves other files closed")
        }
    }
}

pub fn text_of(name: &str, mime: &str, bytes: &[u8]) -> Result<String, String> {
    if !is_document(name, mime) {
        return Err("LucinaMail reads a pdf or a text file, and leaves other files closed".into());
    }
    let text = if is_pdf(name, mime) {
        pdf_text(bytes)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    let text = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        return Err("the file has no text".into());
    }
    Ok(clip(&text))
}

fn is_document(name: &str, mime: &str) -> bool {
    is_pdf(name, mime) || is_text(name, mime)
}

fn is_pdf(name: &str, mime: &str) -> bool {
    let mime = mime.to_ascii_lowercase();
    mime == "application/pdf" || ext(name) == "pdf"
}

fn is_text(name: &str, mime: &str) -> bool {
    let mime = mime.to_ascii_lowercase();
    let ext = ext(name);
    mime.starts_with("text/plain")
        || mime == "text/csv"
        || mime == "application/rtf"
        || matches!(ext.as_str(), "txt" | "csv" | "text" | "rtf")
}

fn ext(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn clip(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT {
        return text.to_string();
    }
    let mut out: String = text.chars().take(MAX_TEXT).collect();
    out.push_str("\n…");
    out
}

fn pdf_text(bytes: &[u8]) -> String {
    let mut parts = Vec::new();
    let mut at = 0;
    while let Some(found) = find_at(bytes, b"stream", at) {
        let mut data_at = found + b"stream".len();
        if bytes.get(data_at) == Some(&b'\r') {
            data_at += 1;
        }
        if bytes.get(data_at) == Some(&b'\n') {
            data_at += 1;
        }
        let Some(end) = find_at(bytes, b"endstream", data_at) else {
            break;
        };
        let raw = &bytes[data_at..end];
        let header_from = found.saturating_sub(300);
        let header = &bytes[header_from..found];
        let decoded = if find_at(header, b"FlateDecode", 0).is_some() {
            inflate(raw).unwrap_or_else(|| raw.to_vec())
        } else {
            raw.to_vec()
        };
        if find_at(&decoded, b"Tj", 0).is_some() || find_at(&decoded, b"TJ", 0).is_some() {
            parts.extend(pdf_strings(&decoded));
        }
        at = end + b"endstream".len();
    }
    parts.join("\n")
}

fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(data);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).ok()?;
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn pdf_strings(data: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        match data[i] {
            b'(' => {
                let (text, next) = pdf_literal(&data[i + 1..]);
                if !text.is_empty() {
                    out.push(text);
                }
                i += 1 + next;
            }
            b'<' => {
                if let Some((text, next)) = pdf_hex(&data[i + 1..]) {
                    if !text.is_empty() {
                        out.push(text);
                    }
                    i += 1 + next;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

fn pdf_literal(data: &[u8]) -> (String, usize) {
    let mut raw = Vec::new();
    let mut i = 0;
    let mut depth = 1;
    while i < data.len() {
        match data[i] {
            b'\\' if i + 1 < data.len() => {
                raw.push(data[i]);
                raw.push(data[i + 1]);
                i += 2;
            }
            b'(' => {
                depth += 1;
                raw.push(data[i]);
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return (pdf_unescape(&raw), i + 1);
                }
                raw.push(data[i]);
                i += 1;
            }
            byte => {
                raw.push(byte);
                i += 1;
            }
        }
    }
    (pdf_unescape(&raw), data.len())
}

fn pdf_unescape(raw: &[u8]) -> String {
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] != b'\\' {
            bytes.push(raw[i]);
            i += 1;
            continue;
        }
        i += 1;
        let Some(next) = raw.get(i).copied() else {
            break;
        };
        match next {
            b'n' => bytes.push(b'\n'),
            b'r' => bytes.push(b'\r'),
            b't' => bytes.push(b'\t'),
            b'(' | b')' | b'\\' => bytes.push(next),
            b'0'..=b'7' => {
                let mut n = (next - b'0') as u32;
                let mut taken = 1;
                while taken < 3 {
                    let Some(digit) = raw.get(i + taken).copied() else {
                        break;
                    };
                    if !digit.is_ascii_digit() || digit > b'7' {
                        break;
                    }
                    n = n * 8 + u32::from(digit - b'0');
                    taken += 1;
                }
                bytes.push(n as u8);
                i += taken;
                continue;
            }
            _ => bytes.push(next),
        }
        i += 1;
    }
    if bytes.first() == Some(&0xfe) && bytes.get(1) == Some(&0xff) && bytes.len() % 2 == 0 {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn pdf_hex(data: &[u8]) -> Option<(String, usize)> {
    let end = data.iter().position(|b| *b == b'>')?;
    let hex: Vec<u8> = data[..end]
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if hex.is_empty() || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < hex.len() {
        let hi = hex_val(hex[i])?;
        let lo = if i + 1 < hex.len() {
            i += 2;
            hex_val(hex[i - 1])?
        } else {
            i += 1;
            0
        };
        bytes.push((hi << 4) | lo);
    }
    Some((String::from_utf8_lossy(&bytes).into_owned(), end + 1))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn find_at(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| from + at)
}

fn json_u64(body: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let at = body.find(&needle)?;
    let rest =
        body[at + needle.len()..].trim_start_matches(|c: char| c == ':' || c.is_whitespace());
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn objects(body: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(at) = body.find(&needle) else {
        return Vec::new();
    };
    let Some(start) = body[at..].find('[') else {
        return Vec::new();
    };
    let mut rest = &body[at + start + 1..];
    let mut out = Vec::new();
    while let Some(open) = rest.find('{') {
        let mut depth = 0;
        let mut end = None;
        for (i, c) in rest[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        out.push(rest[open..end].to_string());
        rest = &rest[end..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn file(name: &str, mime: &str, size: u64) -> File {
        File {
            id: "1".into(),
            name: name.into(),
            mime: mime.into(),
            size,
            inline: false,
        }
    }

    #[test]
    fn a_pdf_is_a_document_and_a_program_stays_closed() {
        assert_eq!(
            kind(&file("form.pdf", "application/pdf", 10)),
            Kind::Document
        );
        assert_eq!(kind(&file("note.txt", "text/plain", 10)), Kind::Document);
        assert!(refuse(&file("form.pdf", "application/pdf", 10), false).is_none());
        assert!(refuse(&file("setup.exe", "application/octet-stream", 10), false).is_some());
        assert!(refuse(&file("form.pdf", "application/pdf", 10), true).is_some());
        assert!(refuse(&file("form.pdf", "application/pdf", MAX_BYTES + 1), false).is_some());
        assert!(blocked_folder("junk-id", Some("junk-id"), Some("trash-id")));
        assert!(!blocked_folder(
            "inbox-id",
            Some("junk-id"),
            Some("trash-id")
        ));
    }

    #[test]
    fn the_list_keeps_the_file_name() {
        let raw = r#"{"value":[{"id":"a","name":"De Minimis.pdf","contentType":"application/pdf","size":40,"isInline":false}]}"#;
        let files = parse_list(raw);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "De Minimis.pdf");
        assert_eq!(pick(&files, "de minimis.pdf").unwrap().id, "a");
    }

    #[test]
    fn a_pdf_literal_is_the_text() {
        let pdf = b"1 0 obj\n<< /Length 20 >>\nstream\nBT (De Minimis) Tj ET\nendstream\nendobj\n";
        assert_eq!(
            text_of("form.pdf", "application/pdf", pdf).unwrap(),
            "De Minimis"
        );
    }

    #[test]
    fn a_compressed_pdf_literal_is_the_text() {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(b"BT (Signed form) Tj ET").unwrap();
        let compressed = encoder.finish().unwrap();
        // The dictionary that names the filter sits just before `stream`.
        let mut wrapped = b"<< /Filter /FlateDecode >>\nstream\n".to_vec();
        wrapped.extend_from_slice(&compressed);
        wrapped.extend_from_slice(b"\nendstream\n");
        assert_eq!(
            text_of("form.pdf", "application/pdf", &wrapped).unwrap(),
            "Signed form"
        );
    }
}
