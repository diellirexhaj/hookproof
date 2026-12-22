//! Line numbers for JSON values, which `serde_json` does not keep.

use std::collections::HashMap;

#[derive(Debug, Default)]
pub struct Positions {
    /// JSON pointer to line, counted from 1.
    lines: HashMap<String, usize>,
    /// Keys that appear twice in one object. Only the last one counts.
    pub repeated: Vec<(String, usize)>,
}

impl Positions {
    pub fn line(&self, pointer: &str) -> usize {
        // Falls back to the closest parent, so there is always a line.
        let mut p = pointer;
        loop {
            if let Some(l) = self.lines.get(p) {
                return *l;
            }
            match p.rfind('/') {
                Some(cut) => p = &p[..cut],
                None => return 1,
            }
        }
    }
}

/// `text` must already have been accepted by `serde_json`, which also limits
/// how deep it can nest.
pub fn locate(text: &str) -> Positions {
    let mut w = Walker {
        bytes: text.as_bytes(),
        at: 0,
        line: 1,
        out: Positions::default(),
    };
    w.value(&mut String::new());
    w.out
}

struct Walker<'a> {
    bytes: &'a [u8],
    at: usize,
    line: usize,
    out: Positions,
}

impl Walker<'_> {
    fn peek(&mut self) -> Option<u8> {
        while let Some(&b) = self.bytes.get(self.at) {
            match b {
                b'\n' => self.line += 1,
                b' ' | b'\t' | b'\r' => {}
                _ => return Some(b),
            }
            self.at += 1;
        }
        None
    }

    fn string(&mut self) -> String {
        let start = self.at;
        self.at += 1;
        while let Some(&b) = self.bytes.get(self.at) {
            self.at += match b {
                b'\\' => 2,
                b'"' => {
                    self.at += 1;
                    break;
                }
                _ => 1,
            };
        }
        let raw = self.bytes.get(start..self.at).unwrap_or_default();
        serde_json::from_slice(raw).unwrap_or_default()
    }

    fn value(&mut self, path: &mut String) {
        let Some(first) = self.peek() else { return };
        self.out.lines.entry(path.clone()).or_insert(self.line);
        let base = path.len();
        match first {
            b'{' => {
                self.at += 1;
                let mut seen = std::collections::HashSet::new();
                while self.peek() == Some(b'"') {
                    let line = self.line;
                    let key = self.string();
                    path.push('/');
                    path.push_str(&key.replace('~', "~0").replace('/', "~1"));
                    if !seen.insert(key) {
                        self.out.repeated.push((path.clone(), line));
                    }
                    // The key's line reads better than the value's. The last
                    // duplicate wins, as it does for the value.
                    self.out.lines.insert(path.clone(), line);
                    if self.peek() == Some(b':') {
                        self.at += 1;
                    }
                    self.value(path);
                    path.truncate(base);
                    if self.peek() == Some(b',') {
                        self.at += 1;
                    }
                }
                self.at += 1;
            }
            b'[' => {
                self.at += 1;
                let mut i = 0;
                while self.peek().is_some_and(|b| b != b']') {
                    path.push_str(&format!("/{i}"));
                    self.out.lines.insert(path.clone(), self.line);
                    self.value(path);
                    path.truncate(base);
                    if self.peek() == Some(b',') {
                        self.at += 1;
                    }
                    i += 1;
                }
                self.at += 1;
            }
            b'"' => {
                self.string();
            }
            _ => {
                while self
                    .bytes
                    .get(self.at)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.'))
                {
                    self.at += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_lines_and_repeated_keys() {
        let text = "{\n \"a\": [1, \"x\\\"]}\",\n  {\"b\": null}],\n \"c/d\": -1.5e3,\n \"a\": {\n\"e\": true}\n}";
        serde_json::from_str::<serde_json::Value>(text).unwrap();
        let p = locate(text);
        assert_eq!(p.line("/a/1"), 2);
        assert_eq!(p.line("/a/2/b"), 3);
        assert_eq!(p.line("/c~1d"), 4);
        assert_eq!(p.line("/a"), 5);
        assert_eq!(p.line("/a/e"), 6);
        assert_eq!(p.line("/a/e/unknown"), 6);
        assert_eq!(p.repeated, [("/a".to_owned(), 5)]);
    }
}
