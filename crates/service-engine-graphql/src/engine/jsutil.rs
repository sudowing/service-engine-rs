//! graphql-js `jsutils` and printer pieces used in error messages:
//! `inspect`, `suggestionList`, `didYouMean`, `naturalCompare`,
//! `printString`, `printBlockString` and `printForError` for value and type
//! nodes.

use service_engine_core::js::js_ordered;
use service_engine_core::value::{JsValue, js_number_to_string};

use super::ast::{TypeNode, Value};

const MAX_ARRAY_LENGTH: usize = 10;
const MAX_RECURSIVE_DEPTH: usize = 2;

/// `JSON.stringify(string)`
pub fn json_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// `inspect(value)`
pub fn inspect(value: &JsValue) -> String {
    format_value(value, 0)
}

fn format_value(value: &JsValue, seen: usize) -> String {
    match value {
        JsValue::String(s) => json_string(s),
        JsValue::Undefined => "undefined".into(),
        JsValue::Null => "null".into(),
        JsValue::Bool(b) => b.to_string(),
        JsValue::Number(n) => js_number_to_string(*n),
        JsValue::Date(ms) => {
            // `toJSON()` is `toISOString()` (or null for an invalid date)
            match service_engine_core::value::date_to_iso_string(*ms) {
                Some(iso) => iso,
                None => "null".into(),
            }
        }
        JsValue::Buffer(bytes) => {
            let json = JsValue::Object(
                [
                    ("type".to_owned(), JsValue::from("Buffer")),
                    (
                        "data".to_owned(),
                        JsValue::Array(
                            bytes
                                .iter()
                                .map(|b| JsValue::Number(f64::from(*b)))
                                .collect(),
                        ),
                    ),
                ]
                .into_iter()
                .collect(),
            );
            format_value(&json, seen + 1)
        }
        JsValue::Array(items) => {
            if items.is_empty() {
                return "[]".into();
            }
            if seen + 1 > MAX_RECURSIVE_DEPTH {
                return "[Array]".into();
            }
            let len = items.len().min(MAX_ARRAY_LENGTH);
            let remaining = items.len() - len;
            let mut parts: Vec<String> = items[..len]
                .iter()
                .map(|v| format_value(v, seen + 1))
                .collect();
            if remaining == 1 {
                parts.push("... 1 more item".into());
            } else if remaining > 1 {
                parts.push(format!("... {remaining} more items"));
            }
            format!("[{}]", parts.join(", "))
        }
        JsValue::Object(map) => {
            if map.is_empty() {
                return "{}".into();
            }
            if seen + 1 > MAX_RECURSIVE_DEPTH {
                return "[Object]".into();
            }
            let parts: Vec<String> = js_ordered(map)
                .into_iter()
                .map(|(k, v)| format!("{k}: {}", format_value(v, seen + 1)))
                .collect();
            format!("{{ {} }}", parts.join(", "))
        }
    }
}

fn to_lower_utf16(s: &str) -> Vec<u16> {
    s.to_lowercase().encode_utf16().collect()
}

/// `LexicalDistance.measure`
fn lexical_distance(
    input: &str,
    input_lower: &[u16],
    option: &str,
    threshold: usize,
) -> Option<usize> {
    if input == option {
        return Some(0);
    }
    let option_lower = to_lower_utf16(option);
    if input_lower == option_lower.as_slice() {
        return Some(1);
    }
    let (mut a, mut b) = (option_lower.as_slice(), input_lower);
    if a.len() < b.len() {
        std::mem::swap(&mut a, &mut b);
    }
    let (a_len, b_len) = (a.len(), b.len());
    if a_len - b_len > threshold {
        return None;
    }
    let mut rows = vec![vec![0usize; b_len + 1]; 3];
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a_len {
        let up = (i - 1) % 3;
        let cur = i % 3;
        rows[cur][0] = i;
        let mut smallest = i;
        for j in 1..=b_len {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut cell = (rows[up][j] + 1)
                .min(rows[cur][j - 1] + 1)
                .min(rows[up][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                cell = cell.min(rows[(i - 2) % 3][j - 2] + 1);
            }
            smallest = smallest.min(cell);
            rows[cur][j] = cell;
        }
        if smallest > threshold {
            return None;
        }
    }
    let distance = rows[a_len % 3][b_len];
    (distance <= threshold).then_some(distance)
}

/// `suggestionList(input, options)`
pub fn suggestion_list<S: AsRef<str>>(input: &str, options: &[S]) -> Vec<String> {
    let input_lower = to_lower_utf16(input);
    let threshold = (input.encode_utf16().count() as f64 * 0.4).floor() as usize + 1;
    // `optionsByDistance` is an object: later duplicates overwrite earlier ones
    let mut by_distance: indexmap::IndexMap<String, usize> = indexmap::IndexMap::new();
    for option in options {
        let option = option.as_ref();
        if let Some(d) = lexical_distance(input, &input_lower, option, threshold) {
            by_distance.insert(option.to_owned(), d);
        }
    }
    let mut keys: Vec<(String, usize)> = js_ordered(&by_distance)
        .into_iter()
        .map(|(k, d)| (k.clone(), *d))
        .collect();
    keys.sort_by(|(a, da), (b, db)| da.cmp(db).then_with(|| natural_compare(a, b)));
    keys.into_iter().map(|(k, _)| k).collect()
}

/// `naturalCompare(a, b)`
pub fn natural_compare(a: &str, b: &str) -> std::cmp::Ordering {
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = b.encode_utf16().collect();
    let digit = |c: Option<&u16>| matches!(c, Some(0x30..=0x39));
    let (mut ai, mut bi) = (0, 0);
    while ai < a.len() && bi < b.len() {
        let (mut ac, mut bc) = (a.get(ai), b.get(bi));
        if digit(ac) && digit(bc) {
            let mut an: u64 = 0;
            loop {
                ai += 1;
                an = an
                    .saturating_mul(10)
                    .saturating_add(u64::from(*ac.unwrap_or(&0x30) - 0x30));
                ac = a.get(ai);
                if !(digit(ac) && an > 0) {
                    break;
                }
            }
            let mut bn: u64 = 0;
            loop {
                bi += 1;
                bn = bn
                    .saturating_mul(10)
                    .saturating_add(u64::from(*bc.unwrap_or(&0x30) - 0x30));
                bc = b.get(bi);
                if !(digit(bc) && bn > 0) {
                    break;
                }
            }
            match an.cmp(&bn) {
                std::cmp::Ordering::Equal => {}
                other => return other,
            }
        } else {
            match ac.cmp(&bc) {
                std::cmp::Ordering::Equal => {}
                other => return other,
            }
            ai += 1;
            bi += 1;
        }
    }
    (a.len() as isize - b.len() as isize).cmp(&0)
}

/// `didYouMean([subMessage,] suggestions)`
pub fn did_you_mean(sub_message: Option<&str>, suggestions: &[String]) -> String {
    let mut message = " Did you mean ".to_owned();
    if let Some(sub) = sub_message {
        message.push_str(sub);
        message.push(' ');
    }
    let quoted: Vec<String> = suggestions.iter().map(|s| format!("\"{s}\"")).collect();
    match quoted.len() {
        0 => String::new(),
        1 => format!("{message}{}?", quoted[0]),
        2 => format!("{message}{} or {}?", quoted[0], quoted[1]),
        _ => {
            let mut selected: Vec<String> = quoted.into_iter().take(5).collect();
            let last = selected.pop().unwrap_or_default();
            format!("{message}{}, or {last}?", selected.join(", "))
        }
    }
}

/// `printString`
pub fn print_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        let code = c as u32;
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            _ if code <= 0x1f || (0x7f..=0x9f).contains(&code) => {
                out.push_str(&format!("\\u{:04X}", code));
            }
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_white_space(c: Option<char>) -> bool {
    matches!(c, Some(' ' | '\t'))
}

/// `printBlockString(value)`
pub fn print_block_string(value: &str) -> String {
    let escaped = value.replace("\"\"\"", "\\\"\"\"");
    let lines: Vec<&str> = escaped
        .split("\r\n")
        .flat_map(|l| l.split(['\n', '\r']))
        .collect();
    let single = lines.len() == 1;
    let force_leading = lines.len() > 1
        && lines[1..]
            .iter()
            .all(|l| l.is_empty() || is_white_space(l.chars().next()));
    let trailing_triple = escaped.ends_with("\\\"\"\"");
    let trailing_quote = value.ends_with('"') && !trailing_triple;
    let trailing_slash = value.ends_with('\\');
    let force_trailing = trailing_quote || trailing_slash;
    let multiple = !single
        || value.encode_utf16().count() > 70
        || force_trailing
        || force_leading
        || trailing_triple;
    let mut result = String::new();
    let skip_leading = single && is_white_space(value.chars().next());
    if (multiple && !skip_leading) || force_leading {
        result.push('\n');
    }
    result.push_str(&escaped);
    if multiple || force_trailing {
        result.push('\n');
    }
    format!("\"\"\"{result}\"\"\"")
}

/// `print(valueNode)` / `printForError(valueNode)`
pub fn print_value(value: &Value) -> String {
    match value {
        Value::Variable(v) => format!("${}", v.name.value),
        Value::Int(s, _) | Value::Float(s, _) | Value::Enum(s, _) => s.clone(),
        Value::String { value, block, .. } => {
            if *block {
                print_block_string(value)
            } else {
                print_string(value)
            }
        }
        Value::Boolean(b, _) => b.to_string(),
        Value::Null(_) => "null".into(),
        Value::List(items, _) => format!(
            "[{}]",
            items.iter().map(print_value).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(fields, _) => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|f| format!("{}: {}", f.name.value, print_value(&f.value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `print(typeNode)`
pub fn print_type(ty: &TypeNode) -> String {
    match ty {
        TypeNode::Named(n) => n.name.value.clone(),
        TypeNode::List(t, _) => format!("[{}]", print_type(t)),
        TypeNode::NonNull(t, _) => format!("{}!", print_type(t)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_matches_graphql_js() {
        let v = JsValue::from(serde_json::json!({ "a": 1 }));
        assert_eq!(inspect(&v), "{ a: 1 }");
        let v = JsValue::from(serde_json::json!({ "b": [1, 2] }));
        assert_eq!(inspect(&v), "{ b: [1, 2] }");
        assert_eq!(
            inspect(&JsValue::Buffer(vec![1, 2])),
            "{ type: \"Buffer\", data: [Array] }"
        );
        assert_eq!(
            inspect(&JsValue::from(serde_json::json!([1, 2, 3]))),
            "[1, 2, 3]"
        );
        assert_eq!(
            inspect(&JsValue::from(
                serde_json::json!({ "a": { "b": { "c": 1 } } })
            )),
            "{ a: { b: [Object] } }"
        );
    }

    #[test]
    fn suggestions_match_graphql_js() {
        let opts = ["id", "handle", "email", "score", "active"];
        assert_eq!(suggestion_list("secret", &opts), ["score"]);
        assert_eq!(
            did_you_mean(None, &["a".into(), "b".into(), "c".into()]),
            " Did you mean \"a\", \"b\", or \"c\"?"
        );
        assert_eq!(natural_compare("a10", "a9"), std::cmp::Ordering::Greater);
    }
}
