//! A small JSON reader for Gmail responses.
//!
//! Gmail answers are deeply nested and full of nullable fields, and every identifier —
//! message id, thread id, label id, history id — is a *string* that must survive a round
//! trip byte for byte. A f64 number model would round a 19-digit history id, so numbers
//! keep their source text ([`Json::Number`]) and [`Json::as_text`] renders them back
//! without going through any float.

/// A JSON value with the number kept as its source token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(String),
    Text(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

/// Nested structures are capped so a hostile payload cannot overflow the stack.
const MAX_DEPTH: usize = 128;

impl Json {
    pub fn parse(text: &str) -> Result<Json, String> {
        let mut reader = Reader {
            bytes: text.as_bytes(),
            pos: 0,
            depth: 0,
        };
        reader.skip_space();
        let value = reader.value()?;
        reader.skip_space();
        if reader.pos != reader.bytes.len() {
            return Err(format!("trailing bytes after the JSON value at {}", reader.pos));
        }
        Ok(value)
    }

    pub fn field<'a>(&'a self, key: &str) -> Option<&'a Json> {
        match self {
            Json::Object(fields) => fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// A string member, or `None` for a missing, null or non-string member.
    pub fn string(&self, key: &str) -> Option<&str> {
        match self.field(key) {
            Some(Json::Text(value)) => Some(value.as_str()),
            _ => None,
        }
    }

    /// Members are read as text whatever the payload typed them as: Gmail has returned
    /// `historyId` as a number in some push paths, and an id must not be rejected for it.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Json::Text(value) => Some(value.as_str()),
            Json::Number(value) => Some(value.as_str()),
            Json::Bool(true) => Some("true"),
            Json::Bool(false) => Some("false"),
            _ => None,
        }
    }

    pub fn text_field(&self, key: &str) -> Option<&str> {
        self.field(key)?.as_text()
    }

    pub fn items(&self) -> &[Json] {
        match self {
            Json::Array(items) => items.as_slice(),
            _ => &[],
        }
    }

    pub fn array_of(&self, key: &str) -> &[Json] {
        self.field(key).map(Json::items).unwrap_or(&[])
    }

    pub fn as_i64(&self) -> Option<i64> {
        let raw = self.as_text()?.trim();
        let digits = raw.strip_prefix('+').unwrap_or(raw);
        if digits.is_empty() {
            return None;
        }
        let unsigned = digits.strip_prefix('-').unwrap_or(digits);
        if !unsigned.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse::<i64>().ok()
    }

    pub fn as_u64(&self) -> Option<u64> {
        self.as_i64().and_then(|value| u64::try_from(value).ok())
    }

    pub fn as_u32(&self) -> Option<u32> {
        self.as_u64().and_then(|value| u32::try_from(value).ok())
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl Reader<'_> {
    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn take(&mut self) -> Option<u8> {
        let byte = self.peek();
        if byte.is_some() {
            self.pos += 1;
        }
        byte
    }

    fn value(&mut self) -> Result<Json, String> {
        if self.depth > MAX_DEPTH {
            return Err("json is nested too deeply".to_string());
        }
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::Text(self.string()?)),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(b) if b == b'-' || b.is_ascii_digit() => self.number(),
            Some(b) => Err(format!("unexpected byte {:#04x} at {}", b, self.pos)),
            None => Err("unexpected end of input".to_string()),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(())
        } else {
            Err(format!("expected `{}` at {}", word, self.pos))
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.pos += 1;
        let mut fields = Vec::new();
        self.depth += 1;
        loop {
            self.skip_space();
            match self.take() {
                None => return Err("unterminated object".to_string()),
                Some(b'}') => break,
                Some(b'"') => {
                    self.pos -= 1;
                    let key = self.string()?;
                    self.skip_space();
                    if self.take() != Some(b':') {
                        return Err(format!("expected `:` after key `{}`", key));
                    }
                    self.skip_space();
                    let value = self.value()?;
                    fields.push((key, value));
                    self.skip_space();
                    match self.take() {
                        Some(b',') => {}
                        Some(b'}') => break,
                        _ => return Err("expected `,` or `}` inside an object".to_string()),
                    }
                }
                Some(other) => return Err(format!("expected a key, found {:#04x}", other)),
            }
        }
        self.depth -= 1;
        Ok(Json::Object(fields))
    }

    fn array(&mut self) -> Result<Json, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.depth += 1;
        loop {
            self.skip_space();
            match self.peek() {
                None => return Err("unterminated array".to_string()),
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    items.push(self.value()?);
                    self.skip_space();
                    match self.take() {
                        Some(b',') => {}
                        Some(b']') => break,
                        _ => return Err("expected `,` or `]` inside an array".to_string()),
                    }
                }
            }
        }
        self.depth -= 1;
        Ok(Json::Array(items))
    }

    fn string(&mut self) -> Result<String, String> {
        self.pos += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let byte = match self.take() {
                Some(byte) => byte,
                None => return Err("unterminated string".to_string()),
            };
            match byte {
                b'"' => break,
                b'\\' => {
                    let escape = match self.take() {
                        Some(escape) => escape,
                        None => return Err("unterminated escape".to_string()),
                    };
                    match escape {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => self.unicode_escape(&mut out)?,
                        other => return Err(format!("bad escape `\\{}`", other as char)),
                    }
                }
                0x00..=0x1f => {
                    return Err(format!("raw control byte {:#04x} in a string", byte));
                }
                other => out.push(other),
            }
        }
        String::from_utf8(out).map_err(|_| "string is not valid utf-8".to_string())
    }

    fn unicode_escape(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        let first = self.hex4()?;
        let code = if (0xd800..0xdc00).contains(&first) {
            if self.peek() == Some(b'\\') {
                self.pos += 1;
                if self.take() == Some(b'u') {
                    let second = self.hex4()?;
                    if (0xdc00..0xe000).contains(&second) {
                        0x1_0000 + ((first - 0xd800) << 10) + (second - 0xdc00)
                    } else {
                        push_replacement(out);
                        return Ok(());
                    }
                } else {
                    push_replacement(out);
                    return Ok(());
                }
            } else {
                push_replacement(out);
                return Ok(());
            }
        } else if (0xdc00..0xe000).contains(&first) {
            push_replacement(out);
            return Ok(());
        } else {
            first
        };
        match char::from_u32(code) {
            Some(ch) => {
                let mut buffer = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
            }
            None => push_replacement(out),
        }
        Ok(())
    }

    fn hex4(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape".to_string());
        }
        let mut code = 0u32;
        for index in 0..4 {
            let digit = self.bytes[self.pos + index];
            let value = match digit {
                b'0'..=b'9' => u32::from(digit - b'0'),
                b'a'..=b'f' => u32::from(digit - b'a') + 10,
                b'A'..=b'F' => u32::from(digit - b'A') + 10,
                _ => return Err("non-hex digit in a \\u escape".to_string()),
            };
            code = code * 16 + value;
        }
        self.pos += 4;
        Ok(code)
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') || self.peek() == Some(b'+') {
            self.pos += 1;
        }
        while matches!(
            self.peek(),
            Some(b'0'..=b'9') | Some(b'.') | Some(b'e') | Some(b'E') | Some(b'+') | Some(b'-')
        ) {
            self.pos += 1;
        }
        if start == self.pos {
            return Err("empty number".to_string());
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "number is not ascii".to_string())?;
        Ok(Json::Number(raw.to_string()))
    }
}

fn push_replacement(out: &mut Vec<u8>) {
    out.extend_from_slice('\u{fffd}'.encode_utf8(&mut [0u8; 4]).as_bytes());
}

#[cfg(test)]
mod tests {
    use super::Json;

    #[test]
    fn reads_a_nested_gmail_payload() {
        let value = Json::parse(
            r#"{"id":"m1","payload":{"headers":[{"name":"Subject","value":"hi"}],"parts":[{"filename":"","body":{"data":"YWJj"}}]},"unread":true,"size":17}"#,
        )
        .expect("parses");
        assert_eq!(value.string("id"), Some("m1"));
        assert_eq!(
            value
                .field("payload")
                .and_then(|p| p.array_of("headers"))
                .first()
                .and_then(|h| h.string("value")),
            Some("hi")
        );
        assert_eq!(
            value
                .field("payload")
                .and_then(|p| p.array_of("parts"))
                .first()
                .and_then(|p| p.field("body"))
                .and_then(|b| b.string("data")),
            Some("YWJj")
        );
        assert_eq!(value.field("unread").and_then(Json::as_bool), Some(true));
        assert_eq!(value.field("size").and_then(Json::as_u64), Some(17));
    }

    #[test]
    fn keeps_a_long_history_id_exact_instead_of_rounding_it() {
        let value = Json::parse(r#"{"historyId":12345678901234567890}"#).expect("parses");
        assert_eq!(value.text_field("historyId"), Some("12345678901234567890"));
    }

    #[test]
    fn a_null_member_is_absent_not_empty() {
        let value = Json::parse(r#"{"name":null,"id":"x"}"#).expect("parses");
        assert_eq!(value.string("name"), None);
        assert_eq!(value.text_field("name"), None);
        assert_eq!(value.string("id"), Some("x"));
        assert!(value.items().is_empty());
    }

    #[test]
    fn unescapes_strings_including_surrogate_pairs() {
        let value = Json::parse(r#"{"s":"a\"\n\\A😀\t"}"#).expect("parses");
        assert_eq!(value.string("s"), Some("a\"\n\\A😀\t"));
    }

    #[test]
    fn rejects_malformed_input_instead_of_guessing() {
        assert!(Json::parse("{\"a\":").is_err());
        assert!(Json::parse("{\"a\":1}trailing").is_err());
        assert!(Json::parse("[1,2").is_err());
        assert!(Json::parse("{}{}").is_err());
    }

    #[test]
    fn refuses_deeply_nested_input_before_it_can_overflow() {
        let text = "[".repeat(400);
        assert!(Json::parse(&text).is_err());
    }

    #[test]
    fn rejects_a_raw_control_byte_inside_a_string() {
        let text = format!("{{\"a\":\"{}\"}}", "line\nbreak");
        assert!(Json::parse(&text).is_err());
    }
}
