//! Messages of the session server for Emacs: read here, with rows as finished text.

use emacs::{Env, IntoLisp, Result, Value};
use serde_json::Value as Json;
use std::collections::HashMap;

/// A row as text, and where which look starts and ends, in characters.
#[derive(Debug, Default, PartialEq)]
struct RowText<'j> {
    text: String,
    chars: i64,
    spans: Vec<(i64, i64, &'j Json)>,
}

/// Whether JSON is a row: a list of cells, or of runs of cells that look the same.
fn is_row(json: &Json) -> bool {
    json.as_array().is_some_and(|cells| {
        !cells.is_empty()
            && cells.iter().all(|cell| ["c", "f", "b", "a"].iter().all(|key| cell.get(key).is_some()))
    })
}

fn row_text(cells: &[Json]) -> RowText<'_> {
    let est_bytes: usize = cells
        .iter()
        .map(|cell| cell.get("c").and_then(Json::as_str).map_or(1, |s| s.len().max(1)))
        .sum();
    let mut row = RowText {
        text: String::with_capacity(est_bytes),
        chars: 0,
        spans: Vec::with_capacity(cells.len().min(16)),
    };
    for cell in cells {
        let text = cell.get("c").and_then(Json::as_str).unwrap_or_default();
        // The second cell of a wide character is empty, except for Hangul Jamo.
        let jamo = |c| matches!(c, '\u{1100}'..='\u{11ff}' | '\u{a960}'..='\u{a97f}' | '\u{d7b0}'..='\u{d7ff}');
        if cell.get("w").and_then(Json::as_i64) == Some(0) && !text.starts_with(jamo) {
            continue;
        }
        let start = row.chars;
        if text.is_empty() {
            row.text.push(' ');
            row.chars += 1;
        } else if !text.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
            row.text.push_str(text);
            row.chars += text.chars().count() as i64;
        } else {
            for c in text.chars() {
                row.text.push(if matches!(c, '\r' | '\n' | '\0') { ' ' } else { c });
                row.chars += 1;
            }
        }
        let same_look = |other: &Json| ["f", "b", "a"].iter().all(|key| other.get(key) == cell.get(key));
        match row.spans.last_mut() {
            Some((_, end, look)) if same_look(look) => *end = row.chars,
            _ => row.spans.push((start, row.chars, cell)),
        }
    }
    row
}

fn write_face_key(buf: &mut String, look: &Json) {
    use std::fmt::Write;
    buf.clear();
    let _ = write!(buf, "{}\x00{}\x00{}", look["f"], look["b"], look["a"]);
}

struct Reader<'e, 'j> {
    env: &'e Env,
    list: Value<'e>,
    face: Value<'e>,
    put: Value<'e>,
    nil: Value<'e>,
    t_sym: Value<'e>,
    json_false: Value<'e>,
    cell_to_face: Value<'e>,
    string_to_number: Value<'e>,
    f_sym: Value<'e>,
    b_sym: Value<'e>,
    a_sym: Value<'e>,
    /// Reusable buffer for face cache keys (zero allocation on cache hits).
    key_buf: String,
    /// Borrowed JSON object keys interned at most once per message.
    symbols: HashMap<&'j str, Value<'e>>,
    /// Emacs works out the face of each look once for a message.
    faces: HashMap<String, Value<'e>>,
}

impl<'e, 'j> Reader<'e, 'j> {
    fn intern_key(&mut self, key: &'j str) -> Result<Value<'e>> {
        if let Some(&sym) = self.symbols.get(key) {
            return Ok(sym);
        }
        let sym = self.env.intern(key)?;
        self.symbols.insert(key, sym);
        Ok(sym)
    }

    /// Build only `(f b a)` for `vtermrs--server-cell-to-face', skipping `c` and `w`.
    fn cell_look(&mut self, look: &'j Json) -> Result<Value<'e>> {
        let f_val = self.plain(&look["f"])?;
        let b_val = self.plain(&look["b"])?;
        let a_val = self.plain(&look["a"])?;
        let env = self.env;
        let f_pair = env.cons(self.f_sym, f_val)?;
        let b_pair = env.cons(self.b_sym, b_val)?;
        let a_pair = env.cons(self.a_sym, a_val)?;
        env.call(self.list, [f_pair, b_pair, a_pair])
    }

    fn row(&mut self, cells: &'j [Json]) -> Result<Value<'e>> {
        let row = row_text(cells);
        let text = row.text.as_str().into_lisp(self.env)?;
        for (start, end, look) in row.spans {
            write_face_key(&mut self.key_buf, look);
            let face = match self.faces.get(self.key_buf.as_str()) {
                Some(&face) => face,
                None => {
                    let key = self.key_buf.clone();
                    let cell = self.cell_look(look)?;
                    let face = self.env.call(self.cell_to_face, [cell])?;
                    self.faces.insert(key, face);
                    face
                }
            };
            if face.is_not_nil() {
                self.env.call(
                    self.put,
                    [start.into_lisp(self.env)?, end.into_lisp(self.env)?, self.face, face, text],
                )?;
            }
        }
        Ok(text)
    }

    /// JSON as `json-parse-string' returns it, with alists and lists.
    fn plain(&mut self, json: &'j Json) -> Result<Value<'e>> {
        let env = self.env;
        match json {
            Json::Null => Ok(self.nil),
            Json::Bool(true) => Ok(self.t_sym),
            Json::Bool(false) => Ok(self.json_false),
            Json::Number(n) => match (n.as_i64(), n.as_f64()) {
                (Some(n), _) => n.into_lisp(env),
                // Larger than an integer of the module interface.
                _ if n.is_u64() => env.call(self.string_to_number, [n.to_string().into_lisp(env)?]),
                (None, Some(n)) => n.into_lisp(env),
                (None, None) => Ok(self.nil),
            },
            Json::String(s) => s.as_str().into_lisp(env),
            Json::Array(_) if is_row(json) => self.row(json.as_array().map_or(&[], Vec::as_slice)),
            Json::Array(items) => {
                let items = items.iter().map(|item| self.plain(item)).collect::<Result<Vec<_>>>()?;
                env.call(self.list, items.as_slice())
            }
            Json::Object(fields) => {
                let mut pairs = Vec::with_capacity(fields.len());
                for (key, value) in fields {
                    let sym = self.intern_key(key.as_str())?;
                    let value = self.plain(value)?;
                    pairs.push(env.cons(sym, value)?);
                }
                env.call(self.list, pairs.as_slice())
            }
        }
    }
}

/// Return the message LINE of the server as alists and lists. Rows are strings
/// with faces, for which `vtermrs--server-cell-to-face' is called.
pub(crate) fn read<'e>(env: &'e Env, line: &str) -> Result<Value<'e>> {
    let json: Json = serde_json::from_str(line)?;
    let mut reader = Reader {
        env,
        list: env.intern("list")?,
        face: env.intern("face")?,
        put: env.intern("put-text-property")?,
        nil: env.intern("nil")?,
        t_sym: env.intern("t")?,
        json_false: env.intern(":json-false")?,
        cell_to_face: env.intern("vtermrs--server-cell-to-face")?,
        string_to_number: env.intern("string-to-number")?,
        f_sym: env.intern("f")?,
        b_sym: env.intern("b")?,
        a_sym: env.intern("a")?,
        key_buf: String::with_capacity(64),
        symbols: HashMap::with_capacity(32),
        faces: HashMap::new(),
    };
    reader.plain(&json)
}

/// The line that sends BYTES as the input number SEQ to the session SESSION_ID.
pub(crate) fn input_line(session_id: &str, seq: i64, bytes: &[u8]) -> String {
    use std::fmt::Write;
    let id = Json::from(session_id);
    let mut line = String::with_capacity(bytes.len() * 4 + 96);
    let _ = write!(line, "{{\"type\":\"Input\",\"session_id\":{id},\"data\":[");
    for (i, byte) in bytes.iter().enumerate() {
        if i > 0 {
            line.push(',');
        }
        let _ = write!(line, "{byte}");
    }
    let _ = writeln!(line, "],\"seq\":{seq}}}");
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn input_is_one_line_of_json() {
        let line = input_line("a\"b-1", 7, "x한\n".as_bytes());
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
        assert_eq!(
            serde_json::from_str::<Json>(&line).unwrap(),
            json!({"type": "Input", "session_id": "a\"b-1", "seq": 7, "data": [120, 237, 149, 156, 10]})
        );
        assert!(input_line("s", 1, b"").contains("\"data\":[]"));
    }

    #[test]
    fn a_row_is_text_with_spans() {
        let cell = |c: &str, w: i64, bold: bool| {
            json!({"c": c, "w": w, "f": {"t": "D"}, "b": {"t": "D"}, "a": if bold { json!({"B": true}) } else { json!({}) }})
        };
        // Cells one by one as older servers send them, and a run of several.
        let row = json!([
            cell("a", 1, false), cell("한", 2, false), cell("", 0, false), cell("", 1, false),
            cell("b\n", 1, true), cell("\u{11ab}", 0, true), cell("run 👍🏽", 1, false),
        ]);
        assert!(is_row(&row));
        let row = row_text(row.as_array().unwrap());
        assert_eq!(row.text, "a한 b \u{11ab}run 👍🏽");
        let spans: Vec<_> = row.spans.iter().map(|&(start, end, _)| (start, end)).collect();
        assert_eq!(spans, [(0, 3), (3, 6), (6, 12)]);
        assert_eq!(row.chars, row.text.chars().count() as i64);
    }

    #[test]
    fn other_lists_are_no_rows() {
        for json in [json!([]), json!([1, 2]), json!([{"c": "x"}]), json!([[1, "c"]]), json!({"c": []}),
            json!([{"c": "x", "f": 1, "b": 1, "a": 1}, 2])] {
            assert!(!is_row(&json), "{json}");
        }
    }

    #[test]
    fn face_key_separates_fields_without_collisions() {
        let a = json!({"f": "ab", "b": "c", "a": {}});
        let b = json!({"f": "a", "b": "bc", "a": {}});
        let mut buf_a = String::new();
        let mut buf_b = String::new();
        write_face_key(&mut buf_a, &a);
        write_face_key(&mut buf_b, &b);
        assert_ne!(buf_a, buf_b);
        // Reusing the buffer resets previous contents cleanly.
        write_face_key(&mut buf_a, &b);
        assert_eq!(buf_a, buf_b);
    }
}
