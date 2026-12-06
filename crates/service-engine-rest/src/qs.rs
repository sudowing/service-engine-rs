//! `qs` 6.17.1 `parse` with the options co-body passes for
//! `application/x-www-form-urlencoded` bodies: the qs defaults plus
//! `allowDots: true` (`co-body/lib/form.js`).
//!
//! qs builds plain JS objects and arrays and mutates them while merging;
//! "overflow" objects (arrays past `arrayLimit`) and `strictMerge`
//! "conflict" containers are tracked by identity in side channels. Here each
//! container carries those marks itself, and values are owned: every
//! container qs creates while parsing is reachable from one place only, so
//! in-place mutation and moving are the same.
//!
//! The defaults that matter: `depth: 5`, `arrayLimit: 20`,
//! `parameterLimit: 1000`, `duplicates: "combine"`, `strictMerge: true`,
//! `allowPrototypes: false`, `plainObjects: false`, `parseArrays: true`,
//! `allowSparse: false`, `charset: "utf-8"`.

use indexmap::IndexMap;
use service_engine_core::value::{JsValue, array_index};

use crate::querystring::decode_uri_component;

const DEPTH: usize = 5;
const ARRAY_LIMIT: usize = 20;
const PARAMETER_LIMIT: usize = 1000;

/// The property names every plain object inherits (`has.call(Object.prototype, key)`).
const OBJECT_PROTOTYPE: [&str; 12] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "__proto__",
    "toLocaleString",
];

fn on_prototype(key: &str) -> bool {
    OBJECT_PROTOTYPE.contains(&key)
}

/// A JS value as qs sees it.
#[derive(Debug, Clone)]
enum Q {
    Str(String),
    /// a (possibly sparse) array; `None` is a hole
    Arr(Vec<Option<Q>>, Marks),
    /// a plain object, keys in insertion order (JS order is applied on read)
    Obj(IndexMap<String, Q>, Marks),
}

/// The side-channel marks qs keeps per container.
#[derive(Debug, Clone, Copy, Default)]
struct Marks {
    /// `overflowChannel`: the current max numeric index
    overflow: Option<i64>,
    /// `conflictChannel`: the current max numeric index
    conflict: Option<i64>,
}

/// `Object.keys(obj)`: integer-index keys ascending, then insertion order.
fn keys(map: &IndexMap<String, Q>) -> Vec<String> {
    let mut index: Vec<(u32, &String)> = Vec::new();
    let mut rest: Vec<&String> = Vec::new();
    for k in map.keys() {
        match array_index(k) {
            Some(i) => index.push((i, k)),
            None => rest.push(k),
        }
    }
    index.sort_by_key(|(i, _)| *i);
    index
        .into_iter()
        .map(|(_, k)| k.clone())
        .chain(rest.into_iter().cloned())
        .collect()
}

/// JS `parseInt(s, 10)` when `String(result) === s` (a canonical integer).
fn canonical_int(s: &str) -> Option<i64> {
    let n: i64 = s.parse().ok()?;
    (n.to_string() == s).then_some(n)
}

/// `utils.decode` (utf-8)
fn decode(s: &str) -> String {
    if !s.contains('%') {
        return s.replace('+', " ");
    }
    let spaced = s.replace('+', " ");
    decode_uri_component(&spaced).unwrap_or(spaced)
}

/// `utils.arrayToObject`: defined elements keyed by index.
fn array_to_object(items: &[Option<Q>]) -> IndexMap<String, Q> {
    items
        .iter()
        .enumerate()
        .filter_map(|(i, v)| v.clone().map(|v| (i.to_string(), v)))
        .collect()
}

/// `countElements`: own indices of a sparse array.
fn count_elements(items: &[Option<Q>]) -> usize {
    items.iter().filter(|v| v.is_some()).count()
}

fn set_index(items: &mut Vec<Option<Q>>, i: usize, value: Q) {
    if i >= items.len() {
        items.resize(i + 1, None);
    }
    items[i] = Some(value);
}

/// `[].concat(a, b)`: arrays are spread one level (holes kept).
fn concat(parts: Vec<Q>) -> Vec<Option<Q>> {
    let mut out = Vec::new();
    for part in parts {
        match part {
            Q::Arr(items, _) => out.extend(items),
            other => out.push(Some(other)),
        }
    }
    out
}

/// `utils.combine(a, b, arrayLimit)`
fn combine(a: Q, b: Q) -> Q {
    if let Q::Obj(mut map, marks) = a.clone()
        && let Some(max) = marks.overflow
    {
        let values = match b {
            Q::Arr(items, _) => items,
            other => vec![Some(other)],
        };
        let mut index = max;
        for v in values {
            index += 1;
            // `a[newIndex] = bValues[i]` (a hole reads as undefined)
            if let Some(v) = v {
                map.insert(index.to_string(), v);
            }
        }
        return Q::Obj(
            map,
            Marks {
                overflow: Some(index),
                ..marks
            },
        );
    }
    let result = concat(vec![a, b]);
    if result.len() > ARRAY_LIMIT {
        let max = result.len() as i64 - 1;
        return Q::Obj(
            array_to_object(&result),
            Marks {
                overflow: Some(max),
                conflict: None,
            },
        );
    }
    Q::Arr(result, Marks::default())
}

/// `limitedPair(first, second)`; the caller marks a returned array as a conflict.
fn limited_pair(first: Q, second: Q) -> Q {
    // a pair never exceeds the default arrayLimit of 20
    Q::Arr(vec![Some(first), Some(second)], Marks::default())
}

fn is_container(q: &Q) -> bool {
    matches!(q, Q::Arr(..) | Q::Obj(..))
}

/// JS truthiness of a merge source (`if (!source) return target`).
fn truthy(q: &Option<Q>) -> bool {
    match q {
        None => false,
        Some(Q::Str(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `utils.merge(target, source, options)`; `None` is `undefined`.
fn merge(target: Option<Q>, source: Option<Q>) -> Option<Q> {
    if !truthy(&source) {
        return target;
    }
    let source = source.expect("truthy");

    if !is_container(&source) {
        return Some(match target {
            Some(Q::Arr(mut items, marks)) => {
                let next = items.len();
                if count_elements(&items) >= ARRAY_LIMIT {
                    let mut all = items;
                    all.push(Some(source));
                    Q::Obj(
                        array_to_object(&all),
                        Marks {
                            overflow: Some(next as i64),
                            conflict: None,
                        },
                    )
                } else {
                    set_index(&mut items, next, source);
                    Q::Arr(items, marks)
                }
            }
            Some(Q::Obj(mut map, mut marks)) => {
                if let Some(max) = marks.overflow {
                    let index = max + 1;
                    map.insert(index.to_string(), source);
                    marks.overflow = Some(index);
                    Q::Obj(map, marks)
                } else if let Some(conflict) = marks.conflict {
                    let next = conflict + 1;
                    map.insert(next.to_string(), source);
                    marks.conflict = Some(next);
                    Q::Obj(map, marks)
                } else {
                    // strictMerge: wrap both in a conflict pair
                    mark_conflict(limited_pair(Q::Obj(map, marks), source))
                }
            }
            Some(primitive) => limited_pair(primitive, source),
            None => limited_pair_undefined(source),
        });
    }

    let target = match target {
        Some(t) if is_container(&t) => t,
        // `!target || typeof target !== 'object'`
        other => {
            if let Q::Obj(map, marks) = &source
                && let Some(max) = marks.overflow
            {
                let mut result: IndexMap<String, Q> = IndexMap::new();
                if let Some(t) = other {
                    result.insert("0".into(), t);
                }
                for k in keys(map) {
                    let old: i64 = js_parse_int(&k);
                    result.insert((old + 1).to_string(), map[&k].clone());
                }
                return Some(Q::Obj(
                    result,
                    Marks {
                        overflow: Some(max + 1),
                        conflict: None,
                    },
                ));
            }
            let mut combined: Vec<Option<Q>> = vec![other];
            match source {
                Q::Arr(items, _) => combined.extend(items),
                obj => combined.push(Some(obj)),
            }
            if combined.len() > ARRAY_LIMIT {
                let max = combined.len() as i64 - 1;
                return Some(Q::Obj(
                    array_to_object(&combined),
                    Marks {
                        overflow: Some(max),
                        conflict: None,
                    },
                ));
            }
            return Some(Q::Arr(combined, Marks::default()));
        }
    };

    match (target, source) {
        (Q::Arr(mut items, marks), Q::Arr(src, _)) => {
            // `source.forEach` skips holes
            for (i, item) in src.into_iter().enumerate() {
                let Some(item) = item else { continue };
                match items.get(i).cloned().flatten() {
                    Some(existing) => {
                        if is_container(&existing) && is_container(&item) {
                            items[i] = merge(Some(existing), Some(item));
                        } else {
                            items.push(Some(item));
                        }
                    }
                    None => set_index(&mut items, i, item),
                }
            }
            if count_elements(&items) > ARRAY_LIMIT {
                let max = items.len() as i64 - 1;
                return Some(Q::Obj(
                    array_to_object(&items),
                    Marks {
                        overflow: Some(max),
                        conflict: None,
                    },
                ));
            }
            Some(Q::Arr(items, marks))
        }
        (target, source) => {
            let (mut acc, mut acc_marks) = match target {
                Q::Arr(items, marks) => {
                    let mut m = Marks::default();
                    if marks.conflict.is_some() {
                        m.conflict = Some(items.len() as i64 - 1);
                    }
                    (array_to_object(&items), m)
                }
                Q::Obj(map, marks) => (map, marks),
                Q::Str(_) => unreachable!("container"),
            };
            let (src_map, src_marks) = match source {
                Q::Arr(items, marks) => (array_to_object(&items), marks),
                Q::Obj(map, marks) => (map, marks),
                Q::Str(_) => unreachable!("container"),
            };
            for key in keys(&src_map) {
                let value = src_map[&key].clone();
                let merged = match acc.get(&key) {
                    Some(existing) => merge(Some(existing.clone()), Some(value)),
                    None => Some(value),
                };
                match merged {
                    Some(v) => {
                        acc.insert(key.clone(), v);
                    }
                    None => {
                        acc.shift_remove(&key);
                    }
                }
                if let Some(src_max) = src_marks.overflow
                    && acc_marks.overflow.is_none()
                {
                    acc_marks.overflow = Some(max_numeric_index(&acc, src_max));
                }
                if let Some(max) = acc_marks.overflow
                    && let Some(n) = canonical_int(&key)
                    && n >= 0
                    && n > max
                {
                    acc_marks.overflow = Some(n);
                }
                if let Some(max) = acc_marks.conflict
                    && let Some(n) = canonical_int(&key)
                    && n > max
                {
                    acc_marks.conflict = Some(n);
                }
            }
            Some(Q::Obj(acc, acc_marks))
        }
    }
}

/// `limitedPair(undefined, source)`: `[undefined, source]` keeps a hole-like
/// undefined slot (compact drops it).
fn limited_pair_undefined(source: Q) -> Q {
    Q::Arr(vec![None, Some(source)], Marks::default())
}

fn mark_conflict(q: Q) -> Q {
    match q {
        Q::Arr(items, mut marks) => {
            marks.conflict = Some(1);
            Q::Arr(items, marks)
        }
        other => other,
    }
}

/// JS `parseInt(s, 10)` for the numeric keys of an overflow object.
fn js_parse_int(s: &str) -> i64 {
    let digits: String = s
        .trim_start()
        .chars()
        .enumerate()
        .take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+')))
        .map(|(_, c)| c)
        .collect();
    digits.parse().unwrap_or(0)
}

/// `maxNumericIndex(obj, min)`
fn max_numeric_index(map: &IndexMap<String, Q>, min: i64) -> i64 {
    map.keys()
        .filter_map(|k| canonical_int(k))
        .fold(min, i64::max)
}

/// `topLevelDotsToBrackets(key)`
fn top_level_dots_to_brackets(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    let mut result = String::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '[' {
            depth += 1;
            result.push('[');
        } else if c == ']' {
            depth = depth.saturating_sub(1);
            result.push(']');
        } else if c == '.'
            && depth == 0
            && i + 1 < chars.len()
            && chars[i + 1] != '.'
            && chars[i + 1] != '['
        {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && chars[j] != '.' && chars[j] != '[' {
                j += 1;
            }
            result.push('[');
            result.extend(&chars[start..j]);
            result.push(']');
            i = j;
            continue;
        } else {
            result.push(c);
        }
        i += 1;
    }
    result
}

/// `splitKeyIntoSegments(key, options)`; `None` when a prototype guard drops the key.
fn split_key_into_segments(original: &str) -> Option<Vec<String>> {
    let key: Vec<char> = top_level_dots_to_brackets(original).chars().collect();
    let text = |a: usize, b: usize| key[a..b].iter().collect::<String>();
    let n = key.len();
    let mut segments = Vec::new();
    let first = key.iter().position(|&c| c == '[');
    let parent = text(0, first.unwrap_or(n));
    if !parent.is_empty() {
        if on_prototype(&parent) {
            return None;
        }
        segments.push(parent);
    }
    let mut open = first;
    let mut collected = 0;
    while let Some(o) = open {
        if collected >= DEPTH {
            break;
        }
        let mut level = 1;
        let mut i = o + 1;
        let mut close = None;
        while i < n && close.is_none() {
            match key[i] {
                '[' => level += 1,
                ']' => {
                    level -= 1;
                    if level == 0 {
                        close = Some(i);
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let Some(c) = close else {
            segments.push(format!("[{}]", text(o, n)));
            return Some(segments);
        };
        let content = text(o + 1, c);
        if on_prototype(&content) {
            return None;
        }
        segments.push(text(o, c + 1));
        collected += 1;
        open = key[c + 1..]
            .iter()
            .position(|&ch| ch == '[')
            .map(|p| p + c + 1);
    }
    if let Some(o) = open {
        segments.push(format!("[{}]", text(o, n)));
    }
    Some(segments)
}

/// `parseObject(chain, val, options, true)`
fn parse_object(chain: &[String], value: Q) -> Q {
    let mut leaf = value;
    for root in chain.iter().rev() {
        let obj = if root == "[]" {
            match leaf {
                Q::Obj(_, marks) if marks.overflow.is_some() => leaf,
                other => combine(Q::Arr(Vec::new(), Marks::default()), other),
            }
        } else {
            let clean = root
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(root);
            let index = canonical_int(clean).filter(|&i| root != clean && i >= 0);
            match index {
                Some(i) if (i as usize) < ARRAY_LIMIT => {
                    let mut items = Vec::new();
                    set_index(&mut items, i as usize, leaf);
                    Q::Arr(items, Marks::default())
                }
                Some(i) => Q::Obj(
                    IndexMap::from([(i.to_string(), leaf)]),
                    Marks {
                        overflow: Some(i),
                        conflict: None,
                    },
                ),
                None if clean == "__proto__" => Q::Obj(IndexMap::new(), Marks::default()),
                None => Q::Obj(IndexMap::from([(clean.to_owned(), leaf)]), Marks::default()),
            }
        };
        leaf = obj;
    }
    leaf
}

/// `parseValues(str, options)`: the flat `key -> value` map.
fn parse_values(text: &str) -> IndexMap<String, Q> {
    let clean = replace_ci(&replace_ci(text, "%5B", "["), "%5D", "]");
    let mut obj: IndexMap<String, Q> = IndexMap::new();
    for part in clean.split('&').take(PARAMETER_LIMIT) {
        let pos = match part.find("]=") {
            Some(i) => Some(i + 1),
            None => part.find('='),
        };
        let (key, val) = match pos {
            None => (decode(part), String::new()),
            Some(p) => (decode(&part[..p]), decode(&part[p + 1..])),
        };
        let val = Q::Str(val);
        // duplicates: "combine" (an empty-bracket key `a[]` combines too,
        // which "combine" already covers)
        match obj.get(&key).cloned() {
            Some(existing) => {
                obj.insert(key, combine(existing, val));
            }
            None => {
                obj.insert(key, val);
            }
        }
    }
    obj
}

/// `str.replace(/<pat>/gi, with)` for an ASCII pattern.
fn replace_ci(s: &str, pat: &str, with: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let pat = pat.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while let Some(found) = lower[i..].find(&pat) {
        out.push_str(&s[i..i + found]);
        out.push_str(with);
        i += found + pat.len();
    }
    out.push_str(&s[i..]);
    out
}

/// `utils.compact`: drop holes from every array.
fn compact(q: Q) -> Option<JsValue> {
    Some(match q {
        Q::Str(s) => JsValue::String(s),
        Q::Arr(items, _) => {
            JsValue::Array(items.into_iter().flatten().filter_map(compact).collect())
        }
        Q::Obj(map, _) => {
            let mut out = IndexMap::new();
            for k in keys(&map) {
                if let Some(v) = map.get(&k).cloned().and_then(compact) {
                    out.insert(k, v);
                }
            }
            JsValue::Object(out)
        }
    })
}

/// `qs.parse(text, { allowDots: true })`
pub fn parse(text: &str) -> IndexMap<String, JsValue> {
    if text.is_empty() {
        return IndexMap::new();
    }
    let flat = parse_values(text);
    let mut obj = Some(Q::Obj(IndexMap::new(), Marks::default()));
    for key in keys(&flat) {
        if key.is_empty() {
            continue;
        }
        let Some(chain) = split_key_into_segments(&key) else {
            continue;
        };
        let built = parse_object(&chain, flat[&key].clone());
        obj = merge(obj, Some(built));
    }
    match obj.and_then(compact) {
        Some(JsValue::Object(map)) => map,
        Some(JsValue::Array(items)) => items
            .into_iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v))
            .collect(),
        _ => IndexMap::new(),
    }
}
