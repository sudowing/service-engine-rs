//! change-case v5 (`5.4.4`) `pascalCase` / `snakeCase` and resource naming
//! helpers (P-185, P-186, P-005).
//!
//! Not `heck` (ARCHITECTURE D2): change-case keeps digits inside a word
//! (`a1b` is one word), splits `HTTPServer` as `HTTP|Server`, and its
//! `pascalCase` prefixes a later word that starts with a digit with `_`
//! (`public_a_1` -> `PublicA_1`). Every rule below is a line of
//! `change-case/dist/index.js`. Pinned by the `changeCase` goldens in
//! `parity/fixtures/utils.json` (edge cases plus 600 random strings).

use std::sync::LazyLock;

use regex::Regex;

use crate::constants::COMPLEX_RESOLVER_SEPARATOR;
use crate::js::js_trim;

// JS `\d` is ASCII even in unicode mode; Rust's `\d` is not.
static SPLIT_LOWER_UPPER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([\p{Ll}0-9])(\p{Lu})").expect("valid regex"));
static SPLIT_UPPER_UPPER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\p{Lu})(\p{Lu}\p{Ll})").expect("valid regex"));
static DEFAULT_STRIP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\p{L}0-9]+").expect("valid regex"));

/// change-case `split(value)`: the words of `value`.
pub fn split_words(value: &str) -> Vec<String> {
    let result = js_trim(value);
    let result = SPLIT_LOWER_UPPER.replace_all(result, "${1}\0${2}");
    let result = SPLIT_UPPER_UPPER.replace_all(&result, "${1}\0${2}");
    let result = DEFAULT_STRIP.replace_all(&result, "\0");
    let trimmed = result.trim_matches('\0');
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed.split('\0').map(str::to_owned).collect()
}

/// JS `toLowerCase()` / `toLocaleLowerCase()` (en-US).
fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// `pascalCaseTransformFactory`: `upper(word[0]) + lower(word.slice(1))`,
/// with `_` before a leading digit after the first word. `word[0]` is a
/// UTF-16 code unit: a character outside the BMP is half of a surrogate
/// pair, which upper-casing leaves alone.
fn pascal_word(word: &str, index: usize) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let rest = lower(chars.as_str());
    if index > 0 && first.is_ascii_digit() {
        format!("_{first}{rest}")
    } else if first.len_utf16() == 2 {
        format!("{first}{rest}")
    } else {
        format!("{}{rest}", first.to_uppercase())
    }
}

/// change-case v5 `pascalCase`.
pub fn pascal_case(input: &str) -> String {
    split_words(input)
        .iter()
        .enumerate()
        .map(|(i, w)| pascal_word(w, i))
        .collect()
}

/// change-case v5 `snakeCase` (`noCase` with `_`).
pub fn snake_case(input: &str) -> String {
    split_words(input)
        .iter()
        .map(|w| lower(w))
        .collect::<Vec<_>>()
        .join("_")
}

/// `transformNameforResolver`: `top:sub` -> `Top_subquery_Sub` (P-185).
pub fn transform_name_for_resolver(name: &str) -> String {
    name.split(':')
        .map(pascal_case)
        .collect::<Vec<_>>()
        .join(COMPLEX_RESOLVER_SEPARATOR)
}

/// `getFirstIfSeparated(str, separator = ":")` (also exported under the
/// legacy spelling `getFirstIfSeperated`).
pub fn get_first_if_separated<'a>(s: &'a str, separator: &str) -> &'a str {
    if s.contains(separator) {
        s.split(separator).next().unwrap_or_default()
    } else {
        s
    }
}

/// `nameRestEndpointGetRecords(resource, prefix = "service")`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestEndpoints {
    pub resource_endpoint: String,
    pub unique_endpoint: String,
}

pub fn name_rest_endpoint_get_records(resource: &str, prefix: Option<&str>) -> RestEndpoints {
    let prefix = prefix.unwrap_or("service");
    RestEndpoints {
        resource_endpoint: format!("/{prefix}/{resource}"),
        unique_endpoint: format!("/{prefix}/{resource}/record"),
    }
}

/// `appendIndex(el, i)`: proto message field numbering, `"<el> = <i + 1>"`.
pub fn append_index(el: &str, i: usize) -> String {
    format!("{el} = {}", i + 1)
}

/// `appendSemicolon(el)`.
pub fn append_semicolon(el: &str) -> String {
    format!("{el};")
}
