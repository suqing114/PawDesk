//! Lenient JSON: CatTuber's hand-written tables contain trailing commas and
//! occasionally comments (accepted by jsoncpp). Strip those, then use serde_json.

use anyhow::Result;
use serde_json::Value;

pub fn sanitize(src: &str) -> String {
    let s = src.trim_start_matches('\u{feff}');
    let b: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
                i += 1;
            }
            '/' if i + 1 < b.len() && b[i + 1] == '/' => {
                while i < b.len() && b[i] != '\n' {
                    i += 1;
                }
            }
            '/' if i + 1 < b.len() && b[i + 1] == '*' => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
            }
            ',' => {
                // drop if next non-space is ] or }
                let mut j = i + 1;
                while j < b.len() && b[j].is_whitespace() {
                    j += 1;
                }
                if j < b.len() && (b[j] == ']' || b[j] == '}') {
                    i += 1;
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Parse the first JSON value, ignoring trailing bytes (some packs pad files with NULs).
fn first_value(s: &str) -> serde_json::Result<Value> {
    let s = s.trim_start_matches('\u{feff}').trim_end_matches(|c: char| c == '\0' || c.is_whitespace());
    match serde_json::from_str(s) {
        Ok(v) => Ok(v),
        Err(e) => {
            let mut it = serde_json::Deserializer::from_str(s).into_iter::<Value>();
            match it.next() {
                Some(Ok(v)) => Ok(v),
                _ => Err(e),
            }
        }
    }
}

pub fn parse(src: &str) -> Result<Value> {
    match first_value(src) {
        Ok(v) => Ok(v),
        // duplicate keys are fine with serde_json (last wins)
        Err(_) => Ok(first_value(&sanitize(src))?),
    }
}

pub fn parse_bytes(b: &[u8]) -> Result<Value> {
    // Original presets are UTF-8 but some fields (e.g. "HelloWorld") were written
    // in the ANSI code page; keep the valid UTF-8 parts intact.
    parse(&String::from_utf8_lossy(b))
}

/// Decode bytes in the system ANSI code page (GBK on zh-CN systems).
pub fn decode_ansi(b: &[u8]) -> String {
    use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
    unsafe {
        let n = MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b, None);
        if n <= 0 {
            return String::from_utf8_lossy(b).into_owned();
        }
        let mut w = vec![0u16; n as usize];
        MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b, Some(&mut w));
        String::from_utf16_lossy(&w)
    }
}

pub fn f32_of(v: &Value) -> Option<f32> {
    v.as_f64().map(|x| x as f32)
}
