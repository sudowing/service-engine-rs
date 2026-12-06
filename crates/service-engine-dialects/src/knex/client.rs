//! What differs between knex clients: identifier quoting, value escaping
//! (`toString`), native placeholders, `returning`, empty inserts. Postgres
//! follows `dialects/postgres/index.js` and `pg-querycompiler.js`; the
//! other clients still use knex's base `Client` behaviour and get their own
//! rules in prompts 8-12.

use std::sync::LazyLock;

use regex::Regex;
use service_engine_core::config::Client;
use service_engine_core::js::{date_to_string_utc_knex, is_nullish};
use service_engine_core::value::{JsValue, js_number_to_string};

/// knex config options that change the SQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KnexOptions {
    /// `useNullAsDefault`: missing insert values are `NULL` instead of `DEFAULT`
    pub use_null_as_default: bool,
}

pub(crate) fn is_mysql(client: Client) -> bool {
    matches!(client, Client::Mysql | Client::Mysql2)
}

fn is_backtick(client: Client) -> bool {
    client == Client::Sqlite3 || is_mysql(client)
}

fn is_pg_family(client: Client) -> bool {
    matches!(client, Client::Pg | Client::Redshift)
}

static ARRAY_ACCESSOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(.*?)(\[[0-9]+\])").expect("regex"));

/// `client.wrapIdentifierImpl(value)`.
pub fn wrap_identifier_impl(client: Client, value: &str) -> String {
    if value == "*" {
        return value.to_owned();
    }
    if client == Client::Mssql {
        // brackets are removed, not escaped
        return format!("[{}]", value.replace(['[', ']'], ""));
    }
    if is_pg_family(client) {
        // `"col"[1]`: an array accessor stays outside the quotes; anything
        // after it is dropped (knex keeps only the match groups)
        let (name, accessor) = match ARRAY_ACCESSOR.captures(value) {
            Some(c) => (
                c.get(1).map_or("", |m| m.as_str()),
                c.get(2).map_or("", |m| m.as_str()),
            ),
            None => (value, ""),
        };
        return format!("\"{}\"{accessor}", name.replace('"', "\"\""));
    }
    if is_backtick(client) {
        return format!("`{}`", value.replace('`', "``"));
    }
    format!("\"{}\"", value.replace('"', "\"\""))
}

/// `client.alias(first, second)`.
pub fn alias(client: Client, first: &str, second: &str) -> String {
    // oracle: no `as`
    if client == Client::Oracledb {
        format!("{first} {second}")
    } else {
        format!("{first} as {second}")
    }
}

/// `_aggregate`'s `aliasSeparator`.
pub fn aggregate_alias_separator(client: Client) -> &'static str {
    if client == Client::Oracledb {
        " "
    } else {
        " as "
    }
}

/// Whether the compiler emits `returning` (Redshift's compiler uses the
/// base insert/update/del, which ignore it).
pub fn supports_returning(client: Client) -> bool {
    matches!(client, Client::Pg | Client::Sqlite3 | Client::Mssql)
}

/// `_emptyInsertValue`.
pub fn empty_insert_value(client: Client) -> &'static str {
    if is_mysql(client) {
        "() values ()"
    } else {
        "default values"
    }
}

/// `client.positionBindings(sql)`: Postgres numbers the `?` (`$1`); an odd
/// run of backslashes before a `?` makes it a literal `?` (the backslashes
/// are dropped either way).
pub fn position_bindings(client: Client, sql: &str) -> String {
    if client == Client::Mssql {
        return mssql_position_bindings(sql, 0, "@p");
    }
    if client == Client::Oracledb {
        // every `?` (no `\?` escape) -> `:1`, `:2`, ...
        let mut n = 0;
        return sql
            .chars()
            .map(|c| {
                if c == '?' {
                    n += 1;
                    format!(":{n}")
                } else {
                    c.to_string()
                }
            })
            .collect();
    }
    if !is_pg_family(client) {
        return sql.to_owned();
    }
    let mut out = String::with_capacity(sql.len());
    let mut count = 0;
    let mut backslashes = 0usize;
    for c in sql.chars() {
        match c {
            '\\' => backslashes += 1,
            '?' => {
                if backslashes % 2 == 1 {
                    out.push('?');
                } else {
                    count += 1;
                    out.push_str(&format!("${count}"));
                }
                backslashes = 0;
            }
            other => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                out.push(other);
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes));
    out
}

/// mssql `positionBindings`: `\?` -> `?`, each `?` -> `@p0`, `@p1`, ...
/// (`first` / `prefix` let the tiberius driver number them `@P1`, ...).
pub fn mssql_position_bindings(sql: &str, first: usize, prefix: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut n = first;
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'?') => {
                chars.next();
                out.push('?');
            }
            '?' => {
                out.push_str(&format!("{prefix}{n}"));
                n += 1;
            }
            other => out.push(other),
        }
    }
    out
}

/// knex `makeEscape` default `escapeString` (`util/string.js`): backslash
/// escapes for `\0 \b \t \n \r \x1a " ' \`.
fn default_escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\0' => out.push_str("\\0"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{1a}' => out.push_str("\\Z"),
            '"' => out.push_str("\\\""),
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// Postgres `escapeString`: `'` and `\` doubled; `E'...'` when a backslash
/// was present.
fn pg_escape_string(s: &str) -> String {
    let escaped = s.replace('\'', "''").replace('\\', "\\\\");
    if s.contains('\\') {
        format!("E'{escaped}'")
    } else {
        format!("'{escaped}'")
    }
}

/// The base `Client` `escapeString`: `'` doubled.
fn base_escape_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Postgres `arrayString`: a `{...}` array literal.
fn pg_array_string(items: &[JsValue], client: Client) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|v| match v {
            v if is_nullish(v) => "NULL".to_owned(),
            JsValue::Array(inner) => pg_array_string(inner, client),
            JsValue::Number(n) => js_number_to_string(*n),
            JsValue::String(s) => JsValue::String(s.clone())
                .to_json_string()
                .unwrap_or_default(),
            other => JsValue::String(escape_binding(client, other))
                .to_json_string()
                .unwrap_or_default(),
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

/// `client._escapeBinding(value)` (`toString` values).
pub fn escape_binding(client: Client, value: &JsValue) -> String {
    // pg overrides escapeString; mysql keeps knex's default (backslash
    // escapes); the base Client (sqlite3) doubles quotes
    let escape_string = |s: &str| {
        if is_pg_family(client) {
            pg_escape_string(s)
        } else if is_mysql(client) {
            default_escape_string(s)
        } else {
            base_escape_string(s)
        }
    };
    match value {
        JsValue::Undefined | JsValue::Null => "NULL".to_owned(),
        JsValue::Bool(b) => b.to_string(),
        JsValue::Number(n) => js_number_to_string(*n),
        JsValue::String(s) => escape_string(s),
        JsValue::Date(ms) => escape_string(&date_to_string_utc_knex(*ms)),
        JsValue::Buffer(bytes) => {
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            format!("X{}", default_escape_string(&hex))
        }
        JsValue::Array(items) => {
            if is_pg_family(client) {
                escape_string(&pg_array_string(items, client))
            } else {
                // arrayToList: nested arrays in parentheses
                items
                    .iter()
                    .map(|i| match i {
                        JsValue::Array(_) => format!("({})", escape_binding(client, i)),
                        other => escape_binding(client, other),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        // escapeObject: JSON.stringify, not quoted
        JsValue::Object(_) => value.to_json_string().unwrap_or_default(),
    }
}
