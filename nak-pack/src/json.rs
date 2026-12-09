use std::str;

const MAX_DEPTH: usize = 64;

pub(crate) enum JsonValue {
    Null,
    Bool,
    Number,
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    pub(crate) fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(members) => members.iter().find(|(name, _)| name == key).map(|(_, value)| value),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }
}

pub(crate) fn parse_json(text: &str) -> Option<JsonValue> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        position: 0,
    };
    let value = reader.read_value(0)?;
    reader.skip_whitespace();
    (reader.position == reader.bytes.len()).then_some(value)
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl Reader<'_> {
    fn read_value(&mut self, depth: usize) -> Option<JsonValue> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.skip_whitespace();
        match self.peek()? {
            b'{' => self.read_object(depth),
            b'[' => self.read_array(depth),
            b'"' => self.read_string().map(JsonValue::String),
            b't' => self.read_literal(b"true", JsonValue::Bool),
            b'f' => self.read_literal(b"false", JsonValue::Bool),
            b'n' => self.read_literal(b"null", JsonValue::Null),
            _ => self.read_number(),
        }
    }

    fn read_object(&mut self, depth: usize) -> Option<JsonValue> {
        self.position += 1;
        let mut members = Vec::new();
        self.skip_whitespace();
        if self.eat(b'}') {
            return Some(JsonValue::Object(members));
        }
        loop {
            self.skip_whitespace();
            if self.peek()? != b'"' {
                return None;
            }
            let key = self.read_string()?;
            self.skip_whitespace();
            if !self.eat(b':') {
                return None;
            }
            members.push((key, self.read_value(depth + 1)?));
            self.skip_whitespace();
            if self.eat(b'}') {
                return Some(JsonValue::Object(members));
            }
            if !self.eat(b',') {
                return None;
            }
        }
    }

    fn read_array(&mut self, depth: usize) -> Option<JsonValue> {
        self.position += 1;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.eat(b']') {
            return Some(JsonValue::Array(items));
        }
        loop {
            items.push(self.read_value(depth + 1)?);
            self.skip_whitespace();
            if self.eat(b']') {
                return Some(JsonValue::Array(items));
            }
            if !self.eat(b',') {
                return None;
            }
        }
    }

    fn read_string(&mut self) -> Option<String> {
        self.position += 1;
        let mut text = String::new();
        loop {
            let start = self.position;
            while self
                .peek()
                .is_some_and(|byte| byte != b'"' && byte != b'\\' && byte >= 0x20)
            {
                self.position += 1;
            }
            text.push_str(str::from_utf8(self.bytes.get(start..self.position)?).ok()?);
            match self.next_byte()? {
                b'"' => return Some(text),
                b'\\' => text.push(self.read_escape()?),
                _ => return None,
            }
        }
    }

    fn read_escape(&mut self) -> Option<char> {
        match self.next_byte()? {
            b'"' => Some('"'),
            b'\\' => Some('\\'),
            b'/' => Some('/'),
            b'b' => Some('\u{8}'),
            b'f' => Some('\u{c}'),
            b'n' => Some('\n'),
            b'r' => Some('\r'),
            b't' => Some('\t'),
            b'u' => self.read_unicode_escape(),
            _ => None,
        }
    }

    fn read_unicode_escape(&mut self) -> Option<char> {
        let high = self.read_hex4()?;
        if !(0xD800..0xDC00).contains(&high) {
            return char::from_u32(high);
        }
        if !(self.eat(b'\\') && self.eat(b'u')) {
            return None;
        }
        let low = self.read_hex4()?;
        if !(0xDC00..0xE000).contains(&low) {
            return None;
        }
        char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00))
    }

    fn read_hex4(&mut self) -> Option<u32> {
        let digits = self.bytes.get(self.position..self.position + 4)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        self.position += 4;
        u32::from_str_radix(str::from_utf8(digits).ok()?, 16).ok()
    }

    fn read_number(&mut self) -> Option<JsonValue> {
        let start = self.position;
        while self
            .peek()
            .is_some_and(|byte| byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E'))
        {
            self.position += 1;
        }
        let text = str::from_utf8(self.bytes.get(start..self.position)?).ok()?;
        text.parse::<f64>().ok().map(|_| JsonValue::Number)
    }

    fn read_literal(&mut self, literal: &[u8], value: JsonValue) -> Option<JsonValue> {
        let end = self.position + literal.len();
        if self.bytes.get(self.position..end)? != literal {
            return None;
        }
        self.position = end;
        Some(value)
    }

    fn skip_whitespace(&mut self) {
        while self
            .peek()
            .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.position += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        let is_next = self.peek() == Some(byte);
        if is_next {
            self.position += 1;
        }
        is_next
    }

    fn next_byte(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.position += 1;
        Some(byte)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.position).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::{JsonValue, MAX_DEPTH, parse_json};

    #[test]
    fn strings_decode_every_escape_and_surrogate_pairs() {
        let text = concat!(
            "{\"path\":\"C:\\\\work\\\\my-app\",",
            "\"quote\":\"\\\"\\/\\b\\f\\n\\r\\t\",",
            "\"greek\":\"\\u039d\\u03b1\\u03b9\",",
            "\"emoji\":\"\\ud83d\\ude00\"}",
        );
        let value = parse_json(text).unwrap();
        assert_eq!(value.get("path").and_then(JsonValue::as_str), Some("C:\\work\\my-app"));
        assert_eq!(
            value.get("quote").and_then(JsonValue::as_str),
            Some("\"/\u{8}\u{c}\n\r\t")
        );
        assert_eq!(value.get("greek").and_then(JsonValue::as_str), Some("Ναι"));
        assert_eq!(value.get("emoji").and_then(JsonValue::as_str), Some("\u{1F600}"));
    }

    #[test]
    fn values_of_every_kind_nest_inside_arrays_and_objects() {
        let value = parse_json(" { \"a\" : [ 1 , -2.5e3 , true , false , null , { } , [ ] , \"x\" ] } ").unwrap();
        let items = value.get("a").and_then(JsonValue::as_array).unwrap();
        assert_eq!(items.len(), 8);
        assert!(matches!(items[0], JsonValue::Number));
        assert!(matches!(items[2], JsonValue::Bool));
        assert!(matches!(items[4], JsonValue::Null));
        assert_eq!(items[7].as_str(), Some("x"));
        assert!(value.get("b").is_none());
    }

    #[test]
    fn malformed_text_is_refused() {
        let rows = [
            "",
            "{",
            "{\"a\" 1}",
            "{\"a\":1,}",
            "[1 2]",
            "\"open",
            "\"tab\there\"",
            "\"\\x\"",
            "\"\\ud83d\"",
            "\"\\ude00\"",
            "\"\\u12g4\"",
            "tru",
            "-",
            "{} {}",
            "Compiling nak-sdk",
        ];
        for row in rows {
            assert!(parse_json(row).is_none(), "{row}");
        }
    }

    #[test]
    fn nesting_past_the_depth_limit_is_refused() {
        let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(parse_json(&nested(MAX_DEPTH + 1)).is_some());
        assert!(parse_json(&nested(MAX_DEPTH + 2)).is_none());
    }
}
