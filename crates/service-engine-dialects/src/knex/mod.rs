//! knex-compatible SQL compiler (ARCHITECTURE D1): knex 3.3's query
//! compiler, formatter and escaping for the statements in
//! [`service_engine_core::query`], reproducing its output byte for byte:
//! - `to_sql` = `builder.toSQL()` (`?` placeholders + bindings)
//! - [`to_native`] = `toSQL().toNative()` (the driver's placeholders)
//! - [`to_string`] = `builder.toString()`: `formatQuery`, which substitutes
//!   escaped bindings for `?` across the whole text
//!
//! Nested queries ([`TableExpr::Subquery`]) are compiled with the outer
//! query, their bindings merged in order, as knex does for `builder.as()`.
//!
//! The generic compiler is knex's base `QueryCompiler`; client differences
//! live in [`client`]. Pinned by `parity/fixtures/sql-snapshots.json`
//! (`parity/tools/gen-sql-snapshots.mjs`, the real `database.ts` on every
//! knex client). Postgres is complete (prompt 7); the other clients are
//! added in prompts 8-12.

pub mod client;

use std::sync::LazyLock;

use service_engine_core::config::Client;
use service_engine_core::dialect::{CompiledQuery, KnexError, QueryMethod};
use service_engine_core::js::{
    contains_undefined, is_nullish, js_trim, object_entries, to_js_string,
};
use service_engine_core::query::{
    ColumnItem, ColumnsStatement, Delete, Insert, OrderItem, Query, Raw, RawBinding, Select,
    TableExpr, Update, Where,
};
use service_engine_core::value::JsValue;

pub use client::KnexOptions;

/// `builder.toSQL()`.
pub fn to_sql(
    client: Client,
    options: KnexOptions,
    query: &Query,
) -> Result<CompiledQuery, KnexError> {
    let mut c = Compiler::new(client, options);
    let (sql, method) = c.query(query)?;
    let native_sql = client::position_bindings(client, &sql);
    Ok(CompiledQuery {
        sql,
        native_sql,
        bindings: c.bindings,
        method,
    })
}

thread_local! {
    static RENDERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times [`to_string`] ran on this thread: the equivalent of the
/// Node tests' spy on knex's `Builder#toString`, for checking that SQL is
/// rendered to text only when a caller asks for it (P18).
pub fn render_count() -> usize {
    RENDERS.with(std::cell::Cell::get)
}

/// `builder.toString()`.
pub fn to_string(client: Client, options: KnexOptions, query: &Query) -> Result<String, KnexError> {
    RENDERS.with(|n| n.set(n.get() + 1));
    let compiled = to_sql(client, options, query)?;
    Ok(format_query(client, &compiled.sql, &compiled.bindings))
}

/// `toSQL().toNative().sql`.
pub fn to_native(client: Client, sql: &str) -> String {
    client::position_bindings(client, sql)
}

/// knex `formatQuery`: `\?` -> `?`; each `?` takes the next escaped
/// binding; once they run out the `?` stays.
pub fn format_query(client: Client, sql: &str, bindings: &[JsValue]) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut index = 0;
    let mut chars = sql.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        match c {
            '\\' if chars.peek().map(|(_, n)| *n) == Some('?') => {
                chars.next();
                out.push('?');
            }
            '?' if index < bindings.len() => {
                out.push_str(&client::escape_binding(client, &bindings[index]));
                index += 1;
            }
            other => out.push(other),
        }
    }
    out
}

fn err(message: impl Into<String>) -> KnexError {
    KnexError(message.into())
}

/// One compiler (a knex `QueryCompiler` with its bindings holder).
struct Compiler {
    client: Client,
    options: KnexOptions,
    bindings: Vec<JsValue>,
    undefined_columns: Vec<String>,
}

impl Compiler {
    fn new(client: Client, options: KnexOptions) -> Self {
        Self {
            client,
            options,
            bindings: Vec::new(),
            undefined_columns: Vec::new(),
        }
    }

    /// `toSQL(method)` for a whole statement.
    fn query(&mut self, query: &Query) -> Result<(String, QueryMethod), KnexError> {
        let (sql, method, name) = match query {
            Query::Select(s) => (self.select(s)?, QueryMethod::Select, "SELECT"),
            Query::Insert(i) => {
                let sql = self.insert(i)?;
                let method = if i.returning.is_some() && client::supports_returning(self.client) {
                    QueryMethod::Returning
                } else {
                    QueryMethod::Insert
                };
                (sql, method, "INSERT")
            }
            Query::Update(u) => {
                let sql = self.update(u)?;
                let method = if u.returning.is_some() && client::supports_returning(self.client) {
                    QueryMethod::Returning
                } else {
                    QueryMethod::Update
                };
                (sql, method, "UPDATE")
            }
            Query::Delete(d) => (self.del(d)?, QueryMethod::Delete, "DEL"),
        };
        self.check_undefined(name, &sql)?;
        Ok((sql, method))
    }

    fn check_undefined(&self, method: &str, sql: &str) -> Result<(), KnexError> {
        if self.undefined_columns.is_empty() {
            return Ok(());
        }
        Err(err(format!(
            "Undefined binding(s) detected when compiling {method}. Undefined column(s): [{}] query: {sql}",
            self.undefined_columns.join(", ")
        )))
    }

    // ---------------------------------------------------------------- formatter

    /// `client.wrapIdentifier((value || '').trim())`
    fn wrap_as_identifier(&self, value: &str) -> String {
        client::wrap_identifier_impl(self.client, js_trim(value))
    }

    /// `wrapString`: ` as ` aliases and `.` segments.
    fn wrap_string(&self, value: &str) -> String {
        if let Some(i) = alias_separator_index(value) {
            let first = &value[..i];
            let second = &value[i + 4..];
            return client::alias(
                self.client,
                &self.wrap_string(first),
                &self.wrap_as_identifier(second),
            );
        }
        let Some(_) = value.find('.') else {
            return self.wrap_as_identifier(value);
        };
        let mut wrapped = String::new();
        for (i, segment) in value.split('.').enumerate() {
            if i == 0 {
                // the first segment may itself be aliased
                wrapped.push_str(&self.wrap_string(js_trim(segment)));
            } else {
                wrapped.push('.');
                wrapped.push_str(&self.wrap_as_identifier(segment));
            }
        }
        wrapped
    }

    /// `wrap(value)` for a plain value.
    fn wrap_value(&mut self, value: &JsValue) -> Result<String, KnexError> {
        Ok(match value {
            JsValue::Number(n) => service_engine_core::value::js_number_to_string(*n),
            JsValue::Object(_)
            | JsValue::Array(_)
            | JsValue::Null
            | JsValue::Date(_)
            | JsValue::Buffer(_) => self.parse_object(value)?,
            other => self.wrap_string(&to_js_string(other)),
        })
    }

    /// `parseObject`: `{ alias: column }` -> `column as alias`.
    fn parse_object(&mut self, value: &JsValue) -> Result<String, KnexError> {
        if matches!(value, JsValue::Null) {
            return Ok(String::new());
        }
        let mut out = Vec::new();
        for (alias, column) in object_entries(value).unwrap_or_default() {
            let wrapped = self.wrap_value(&column)?;
            out.push(client::alias(
                self.client,
                &wrapped,
                &self.wrap_as_identifier(&alias),
            ));
        }
        Ok(out.join(", "))
    }

    fn wrap_column_item(&mut self, item: &ColumnItem) -> Result<String, KnexError> {
        match item {
            ColumnItem::Value(v) => self.wrap_value(v),
            ColumnItem::Raw(raw) => self.raw(raw),
        }
    }

    /// `columnize(target)`.
    fn columnize(&mut self, target: &JsValue) -> Result<String, KnexError> {
        match target {
            JsValue::Array(items) => {
                let parts = items
                    .iter()
                    .map(|i| self.wrap_value(i))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(parts.join(", "))
            }
            other => self.wrap_value(other),
        }
    }

    /// `client.parameter(value)`: a binding (`?`).
    fn parameter(&mut self, value: &JsValue) -> String {
        self.bindings.push(value.clone());
        "?".to_owned()
    }

    fn binding_parameter(&mut self, binding: &RawBinding) -> Result<String, KnexError> {
        match binding {
            RawBinding::Value(v) => Ok(self.parameter(v)),
            RawBinding::Raw(raw) => self.raw(raw),
        }
    }

    /// `client.parameterize(values, notSetValue)`.
    fn parameterize(&mut self, values: &[JsValue], undefined_as_default: bool) -> String {
        values
            .iter()
            .map(|value| match value {
                JsValue::Object(_) => {
                    let json = value
                        .to_json_string()
                        .map_or(JsValue::Undefined, JsValue::String);
                    self.parameter(&json)
                }
                JsValue::Undefined if undefined_as_default => {
                    if self.options.use_null_as_default {
                        self.parameter(&JsValue::Null)
                    } else {
                        "DEFAULT".to_owned()
                    }
                }
                other => self.parameter(other),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// `operator(value)`.
    fn operator(&self, value: &str) -> Result<String, KnexError> {
        knex_operator(&value.to_lowercase())
            .map(str::to_owned)
            .ok_or_else(|| err(format!("The operator \"{value}\" is not permitted")))
    }

    /// `direction(value)`.
    fn direction(&self, value: &JsValue) -> Result<String, KnexError> {
        let text = match value {
            JsValue::Undefined | JsValue::Null => return Ok("asc".to_owned()),
            JsValue::String(s) if s.is_empty() => return Ok("asc".to_owned()),
            JsValue::String(s) => s,
            JsValue::Bool(false) => return Ok("asc".to_owned()),
            JsValue::Number(n) if *n == 0.0 || n.is_nan() => return Ok("asc".to_owned()),
            _ => return Err(err("(value || \"\").toLowerCase is not a function")),
        };
        let lower = text.to_lowercase();
        Ok(if lower == "asc" || lower == "desc" {
            text.clone()
        } else {
            "asc".to_owned()
        })
    }

    // ---------------------------------------------------------------- raw

    /// `raw.toSQL()` inlined (its bindings join ours).
    fn raw(&mut self, raw: &Raw) -> Result<String, KnexError> {
        let sql = raw.sql.clone();
        let Some(values) = &raw.bindings else {
            return Ok(sql);
        };
        let start = self.bindings.len();
        let mut out = String::with_capacity(sql.len());
        let mut index = 0;
        let bytes = sql.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            // /\\?\?\??/g
            let has_backslash = bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'?');
            if bytes[i] == b'?' || has_backslash {
                let mut end = i + 1 + usize::from(has_backslash);
                if bytes.get(end) == Some(&b'?') {
                    end += 1;
                }
                let matched = &sql[i..end];
                if matched == "\\?" {
                    out.push_str(matched);
                } else {
                    let value = values
                        .get(index)
                        .cloned()
                        .unwrap_or(RawBinding::Value(JsValue::Undefined));
                    index += 1;
                    if matched == "??" {
                        out.push_str(&match &value {
                            RawBinding::Value(v) => self.columnize(v)?,
                            RawBinding::Raw(r) => self.raw(r)?,
                        });
                    } else {
                        out.push_str(&self.binding_parameter(&value)?);
                    }
                }
                i = end;
            } else {
                let ch = sql[i..].chars().next().expect("char boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        if values.len() != index {
            return Err(err(format!(
                "Expected {} bindings, saw {index}",
                values.len()
            )));
        }
        if self.bindings[start..].iter().any(JsValue::is_undefined) {
            let keys: Vec<String> = values
                .iter()
                .enumerate()
                .filter(|(_, b)| matches!(b, RawBinding::Value(JsValue::Undefined)))
                .map(|(i, _)| i.to_string())
                .collect();
            return Err(err(format!(
                "Undefined binding(s) detected for keys [{}] when compiling RAW query: {out}",
                keys.join(",")
            )));
        }
        Ok(out)
    }

    // ---------------------------------------------------------------- statements

    fn table_name(&mut self, table: &TableExpr) -> Result<String, KnexError> {
        match table {
            TableExpr::Name(name) => Ok(self.wrap_string(name)),
            TableExpr::Raw(raw) => self.raw(raw),
            TableExpr::Subquery { query, alias } => {
                // `unwrapRaw` + `outputQuery`: the builder is compiled on
                // its own (`toSQL()`, with its undefined-binding check), its
                // bindings join ours, and the alias is wrapped (P20)
                let mut inner = Compiler::new(self.client, self.options);
                let sql = inner.select(query)?;
                inner.check_undefined("SELECT", &sql)?;
                self.bindings.append(&mut inner.bindings);
                if sql.is_empty() {
                    return Ok(sql);
                }
                Ok(client::alias(
                    self.client,
                    &format!("({sql})"),
                    &self.wrap_string(alias),
                ))
            }
        }
    }

    fn select(&mut self, s: &Select) -> Result<String, KnexError> {
        let mut parts = Vec::new();
        parts.push(self.columns(s)?);
        let wheres = self.wheres(&s.wheres)?;
        if !wheres.is_empty() {
            parts.push(wheres);
        }
        let group = self.group(&s.group_by)?;
        if !group.is_empty() {
            parts.push(group);
        }
        let order = self.order(&s.order_by)?;
        if !order.is_empty() {
            parts.push(order);
        }
        let has_offset = s.offset.is_some_and(|o| o != 0.0);
        if self.client == Client::Oracledb {
            return Ok(self.oracle_limit_offset(
                parts.join(" "),
                s.limit,
                s.offset.filter(|o| *o != 0.0),
            ));
        }
        if self.client == Client::Mssql {
            // `top (?)` is in the columns; `limit()` is empty; the offset
            // brings `fetch next`
            if let Some(offset) = s.offset.filter(|o| *o != 0.0) {
                let mut sql = format!("offset {} rows", self.parameter(&JsValue::Number(offset)));
                if let Some(limit) = s.limit {
                    sql.push_str(&format!(
                        " fetch next {} rows only",
                        self.parameter(&JsValue::Number(limit))
                    ));
                }
                parts.push(sql);
            }
            return Ok(parts.join(" "));
        }
        let limit = match (self.client, s.limit) {
            // sqlite: an offset needs a limit (`limit -1`)
            (Client::Sqlite3, None) if has_offset => Some(-1.0),
            (_, limit) => limit,
        };
        if client::is_mysql(self.client) && limit.is_none() && has_offset {
            // mysql: offset without a limit
            parts.push("limit 18446744073709551615".to_owned());
        } else if let Some(limit) = limit {
            parts.push(format!("limit {}", self.parameter(&JsValue::Number(limit))));
        }
        if let Some(offset) = s.offset.filter(|o| *o != 0.0) {
            parts.push(format!(
                "offset {}",
                self.parameter(&JsValue::Number(offset))
            ));
        }
        Ok(parts.join(" "))
    }

    fn columns(&mut self, s: &Select) -> Result<String, KnexError> {
        // mssql `top()`: a limit without an offset
        let top = match (self.client, s.limit) {
            (Client::Mssql, Some(limit)) if s.offset.is_none_or(|o| o == 0.0) => {
                format!("top ({}) ", self.parameter(&JsValue::Number(limit)))
            }
            _ => String::new(),
        };
        let mut distinct = "";
        let mut sql = Vec::new();
        for stmt in &s.columns {
            match stmt {
                ColumnsStatement::Columns { distinct: d, value } => {
                    if *d {
                        distinct = "distinct ";
                    }
                    if !value.is_empty() {
                        let parts = value
                            .iter()
                            .map(|i| self.wrap_column_item(i))
                            .collect::<Result<Vec<_>, _>>()?;
                        sql.push(parts.join(", "));
                    }
                }
                ColumnsStatement::Aggregate { method, value } => {
                    sql.push(self.aggregate(method, value)?)
                }
            }
        }
        if sql.is_empty() {
            sql.push("*".to_owned());
        }
        let from = match &s.from {
            Some(t) => format!(" from {}", self.table_name(t)?),
            None => String::new(),
        };
        Ok(format!("select {distinct}{top}{}{from}", sql.join(", ")))
    }

    /// `_aggregate` for a string column (`"* as count"`).
    fn aggregate(&mut self, method: &str, value: &str) -> Result<String, KnexError> {
        let (column, alias) = match alias_separator_index_lower(value) {
            Some(i) => (&value[..i], Some(&value[i + 4..])),
            None => (value, None),
        };
        let aggregated = format!("{method}({})", self.wrap_string(column));
        Ok(match alias {
            Some(a) => format!(
                "{aggregated}{}{}",
                client::aggregate_alias_separator(self.client),
                self.wrap_string(a)
            ),
            None => aggregated,
        })
    }

    /// `where()`: statements joined with `and`; `""` without any.
    fn wheres(&mut self, wheres: &[Where]) -> Result<String, KnexError> {
        let mut sql: Vec<String> = Vec::new();
        for stmt in wheres {
            // statements with a `value` are checked for undefined bindings
            let undefined_column = match stmt {
                Where::Basic { column, value, .. }
                | Where::In {
                    column,
                    values: value,
                    ..
                } => contains_undefined(value).then_some(column),
                Where::Between { column, values, .. } => {
                    values.iter().any(contains_undefined).then_some(column)
                }
                _ => None,
            };
            if let Some(column) = undefined_column {
                self.undefined_columns.push(to_js_string(column));
            }
            let val = self.where_statement(stmt)?;
            if !val.is_empty() {
                sql.push(if sql.is_empty() {
                    "where".to_owned()
                } else {
                    "and".to_owned()
                });
                sql.push(val);
            }
        }
        Ok(if sql.len() > 1 {
            sql.join(" ")
        } else {
            String::new()
        })
    }

    fn not(not: bool, s: &str) -> String {
        if not {
            format!("not {s}")
        } else {
            s.to_owned()
        }
    }

    fn where_statement(&mut self, stmt: &Where) -> Result<String, KnexError> {
        Ok(match stmt {
            Where::Basic {
                column,
                operator,
                value,
                not,
            } => {
                if client::is_mysql(self.client) && is_plain_object_or_array(value) {
                    return Err(err(
                        "The values in where clause must not be object or array.",
                    ));
                }
                let column = self.wrap_value(column)?;
                let op = self.operator(operator)?;
                let value = self.parameter(value);
                format!("{}{column} {op} {value}", Self::not(*not, ""))
            }
            Where::In {
                column,
                values,
                not,
            } => {
                let column = match column {
                    JsValue::Array(_) => format!("({})", self.columnize(column)?),
                    other => self.wrap_value(other)?,
                };
                let values = match values {
                    JsValue::Array(items) => match items.first() {
                        Some(JsValue::Array(_)) => {
                            let tuples = items
                                .iter()
                                .map(|row| match row {
                                    JsValue::Array(r) => {
                                        format!("({})", self.parameterize(r, false))
                                    }
                                    other => format!(
                                        "({})",
                                        self.parameterize(std::slice::from_ref(other), false)
                                    ),
                                })
                                .collect::<Vec<_>>();
                            format!("({})", tuples.join(", "))
                        }
                        _ => format!("({})", self.parameterize(items, false)),
                    },
                    other => self.parameter(other),
                };
                format!("{column} {}{values}", Self::not(*not, "in "))
            }
            Where::Null { column, not } => {
                format!(
                    "{} is {}",
                    self.wrap_value(column)?,
                    Self::not(*not, "null")
                )
            }
            Where::Between {
                column,
                values,
                not,
            } => {
                let column = self.wrap_value(column)?;
                let values = values
                    .iter()
                    .map(|v| self.parameter(v))
                    .collect::<Vec<_>>()
                    .join(" and ");
                format!("{column} {} {values}", Self::not(*not, "between"))
            }
            Where::Raw { raw, not } => {
                let bad = raw
                    .bindings
                    .iter()
                    .flatten()
                    .any(|b| matches!(b, RawBinding::Value(v) if is_plain_object_or_array(v)));
                if client::is_mysql(self.client) && bad {
                    return Err(err(
                        "The values in where clause must not be object or array.",
                    ));
                }
                format!("{}{}", Self::not(*not, ""), self.raw(raw)?)
            }
            Where::Wrapped { wheres, not } => {
                // the callback runs first: an exception in it wins
                if let Some(Where::Throw(message)) =
                    wheres.iter().find(|w| matches!(w, Where::Throw(_)))
                {
                    return Err(err(message.clone()));
                }
                let mut inner = Compiler::new(self.client, self.options);
                inner.bindings = std::mem::take(&mut self.bindings);
                let val = inner.wheres(wheres);
                self.bindings = std::mem::take(&mut inner.bindings);
                let val = val?;
                inner.check_undefined("WHERE", &val)?;
                if val.is_empty() {
                    String::new()
                } else {
                    format!("{}({})", Self::not(*not, ""), &val[6..])
                }
            }
            Where::Throw(message) => return Err(err(message.clone())),
        })
    }

    fn group(&mut self, groups: &[Vec<JsValue>]) -> Result<String, KnexError> {
        if groups.is_empty() {
            return Ok(String::new());
        }
        let parts = groups
            .iter()
            .map(|g| self.columnize(&JsValue::Array(g.clone())))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(format!("group by {}", parts.join(", ")))
    }

    fn order(&mut self, items: &[OrderItem]) -> Result<String, KnexError> {
        if items.is_empty() {
            return Ok(String::new());
        }
        let parts = items
            .iter()
            .map(|item| {
                Ok(format!(
                    "{} {}",
                    self.columnize(&item.column)?,
                    self.direction(&item.direction)?
                ))
            })
            .collect::<Result<Vec<String>, KnexError>>()?;
        Ok(format!("order by {}", parts.join(", ")))
    }

    fn returning(&mut self, returning: &Option<JsValue>) -> Result<String, KnexError> {
        match returning {
            Some(r)
                if matches!(self.client, Client::Pg | Client::Sqlite3)
                    && crate::knex::truthy_value(r) =>
            {
                Ok(format!(" returning {}", self.columnize(r)?))
            }
            _ => Ok(String::new()),
        }
    }

    /// oracle `_surroundQueryWithLimitAndOffset`.
    fn oracle_limit_offset(
        &mut self,
        query: String,
        limit: Option<f64>,
        offset: Option<f64>,
    ) -> String {
        match (limit, offset) {
            (None, None) => query,
            (Some(limit), None) => {
                format!(
                    "select * from ({query}) where rownum <= {}",
                    self.parameter(&JsValue::Number(limit))
                )
            }
            (limit, Some(offset)) => {
                let end_row = offset + limit.unwrap_or(10_000_000_000_000.0);
                let end = self.parameter(&JsValue::Number(end_row));
                let off = self.parameter(&JsValue::Number(offset));
                format!(
                    "select * from (select row_.*, ROWNUM rownum_ from ({query}) row_ where rownum <= {end}) where rownum_ > {off}"
                )
            }
        }
    }

    /// oracledb `_prepOutbindings`: the returned columns of each row
    /// (`ROWID` for `*`).
    fn oracle_out_columns(returning: &Option<JsValue>) -> Vec<JsValue> {
        let list = match returning {
            None => Vec::new(),
            Some(JsValue::Array(items)) => items.clone(),
            Some(other) => vec![other.clone()],
        };
        if matches!(list.first(), Some(JsValue::String(s)) if s == "*") {
            vec![JsValue::from("ROWID")]
        } else {
            list
        }
    }

    /// The `returning` / `into` lists with their `ReturningHelper`
    /// bindings (`{ columnName }`); `into_item` is `?` or ` ?`.
    fn oracle_returning_lists(
        &mut self,
        columns: &[JsValue],
        into_item: &str,
    ) -> Result<(String, String), KnexError> {
        let mut returning = Vec::new();
        let mut into = Vec::new();
        for column in columns {
            returning.push(self.wrap_value(column)?);
            into.push(into_item.to_owned());
            let helper = JsValue::Object(
                [("columnName".to_owned(), column.clone())]
                    .into_iter()
                    .collect(),
            );
            self.bindings.push(helper);
        }
        Ok((returning.join(","), into.join(",")))
    }

    /// oracledb `_addReturningToSqlAndConvert` (single statements).
    fn oracle_add_returning(
        &mut self,
        sql: String,
        columns: &[JsValue],
    ) -> Result<String, KnexError> {
        let (returning, into) = self.oracle_returning_lists(columns, "?")?;
        Ok(if returning.is_empty() {
            sql
        } else {
            format!("{sql} returning {returning} into {into}")
        })
    }

    /// oracledb `insert`. `_prepOutbindings` first deletes `undefined`
    /// members; several rows become an `execute immediate` block.
    fn oracle_insert(&mut self, i: &Insert) -> Result<String, KnexError> {
        let table = self.table_name(&i.table)?;
        let out_columns = Self::oracle_out_columns(&i.returning);
        let strip = |v: &JsValue| match v {
            JsValue::Object(map) => JsValue::Object(
                map.iter()
                    .filter(|(_, x)| !x.is_undefined())
                    .map(|(k, x)| (k.clone(), x.clone()))
                    .collect(),
            ),
            other => other.clone(),
        };
        let values: Vec<JsValue> = match &i.data {
            JsValue::Array(rows) => rows.iter().map(strip).collect(),
            JsValue::Object(_) => vec![strip(&i.data)],
            _ => Vec::new(),
        };
        if values.len() == 1 && service_engine_core::js::lodash_is_empty(&values[0]) {
            let fragment = match &i.returning {
                Some(r) => format!(" ({})", self.wrap_value(r)?),
                None => String::new(),
            };
            return self.oracle_add_returning(
                format!("insert into {table}{fragment} values (default)"),
                &out_columns,
            );
        }
        if service_engine_core::js::lodash_is_empty(&i.data) {
            return Ok(String::new());
        }
        let (columns, rows) = prep_insert(&JsValue::Array(values));
        let cols = columns
            .iter()
            .map(|c| self.wrap_string(c))
            .collect::<Vec<_>>()
            .join(", ");
        if rows.len() == 1 {
            let params = self.parameterize(&rows[0], false);
            return self.oracle_add_returning(
                format!("insert into {table} ({cols}) values ({params})"),
                &out_columns,
            );
        }
        let mut blocks = Vec::new();
        for row in &rows {
            let (params, mut sub_sql) = if columns.is_empty() {
                let returned = match &i.returning {
                    Some(r) => self.wrap_value(r)?,
                    None => "\"undefined\"".to_owned(),
                };
                (
                    String::new(),
                    format!("insert into {table} ({returned}) values (default)"),
                )
            } else {
                let params = self.parameterize(row, true);
                (
                    params.clone(),
                    format!("insert into {table} ({cols}) values ({params})"),
                )
            };
            let (returning, into) = self.oracle_returning_lists(&out_columns, " ?")?;
            if !returning.is_empty() {
                sub_sql.push_str(&format!(" returning {returning} into{into}"));
            }
            let sub_sql = client::position_bindings(self.client, &sub_sql);
            let out_clause = vec![" out ?"; out_columns.len()].join(",");
            let without_default = params
                .replace("DEFAULT, ", "")
                .replace(", DEFAULT", "")
                .replacen("EMPTY_BLOB(), ", "", 1)
                .replacen(", EMPTY_BLOB()", "", 1);
            let comma = if !without_default.is_empty() && !out_clause.is_empty() {
                ","
            } else {
                ""
            };
            blocks.push(format!(
                "execute immediate '{}' using {without_default}{comma}{out_clause};",
                sub_sql.replace('\'', "''")
            ));
        }
        Ok(format!("begin {}end;", blocks.join(" ")))
    }

    /// mssql `columnizeWithPrefix(prefix, target)`.
    fn columnize_with_prefix(
        &mut self,
        prefix: &str,
        target: &JsValue,
    ) -> Result<String, KnexError> {
        let columns = match target {
            JsValue::Array(items) => items.clone(),
            other => vec![other.clone()],
        };
        let parts = columns
            .iter()
            .map(|c| Ok(format!("{prefix}{}", self.wrap_value(c)?)))
            .collect::<Result<Vec<_>, KnexError>>()?;
        Ok(parts.join(", "))
    }

    /// mssql `_returning(method, value)`: `output inserted.[a], ...`.
    fn mssql_output(
        &mut self,
        prefix: &str,
        returning: &Option<JsValue>,
    ) -> Result<Option<String>, KnexError> {
        match returning {
            Some(r) if truthy_value(r) => Ok(Some(format!(
                "output {}",
                self.columnize_with_prefix(prefix, r)?
            ))),
            _ => Ok(None),
        }
    }

    /// mssql `standardInsert`: `output` goes before `values`.
    fn mssql_insert(&mut self, i: &Insert) -> Result<String, KnexError> {
        let table = self.table_name(&i.table)?;
        let sql = format!("insert into {table} ");
        let returning_sql = self
            .mssql_output("inserted.", &i.returning)?
            .map(|o| format!("{o} "))
            .unwrap_or_default();
        match &i.data {
            JsValue::Array(rows) if rows.is_empty() => return Ok(String::new()),
            JsValue::Object(map) if map.is_empty() => {
                return Ok(format!("{sql}{returning_sql}default values"));
            }
            JsValue::Null => return Ok(format!("{sql}{returning_sql}default values")),
            _ => {}
        }
        let (columns, rows) = prep_insert(&i.data);
        if !columns.is_empty() {
            let cols = columns
                .iter()
                .map(|c| self.wrap_string(c))
                .collect::<Vec<_>>()
                .join(", ");
            let values = rows
                .iter()
                .map(|row| self.parameterize(row, true))
                .collect::<Vec<_>>()
                .join("), (");
            Ok(format!("{sql}({cols}) {returning_sql}values ({values})"))
        } else if matches!(&i.data, JsValue::Array(rows) if rows.len() == 1 && !is_nullish(&rows[0]))
        {
            Ok(format!("{sql}{returning_sql}default values"))
        } else {
            // `_buildInsertData` returns '' but the prefix stays
            Ok(sql)
        }
    }

    fn insert(&mut self, i: &Insert) -> Result<String, KnexError> {
        if self.client == Client::Sqlite3 {
            return self.sqlite_insert(i);
        }
        if self.client == Client::Mssql {
            return self.mssql_insert(i);
        }
        if self.client == Client::Oracledb {
            return self.oracle_insert(i);
        }
        let table = self.table_name(&i.table)?;
        let body = match &i.data {
            JsValue::Array(rows) if rows.is_empty() => return Ok(String::new()),
            JsValue::Object(map) if map.is_empty() => {
                client::empty_insert_value(self.client).to_owned()
            }
            data => {
                let (columns, rows) = prep_insert(data);
                if !columns.is_empty() {
                    let cols = columns
                        .iter()
                        .map(|c| self.wrap_string(c))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let values = rows
                        .iter()
                        .map(|row| self.parameterize(row, true))
                        .collect::<Vec<_>>()
                        .join("), (");
                    format!("({cols}) values ({values})")
                } else if matches!(data, JsValue::Array(rows) if rows.len() == 1 && !is_nullish(&rows[0]))
                {
                    client::empty_insert_value(self.client).to_owned()
                } else {
                    return Ok(String::new());
                }
            }
        };
        let returning = self.returning(&i.returning)?;
        Ok(format!("insert into {table} {body}{returning}"))
    }

    /// `QueryCompiler_SQLite3.insert`: one row as `values (...)`, several as
    /// `select ? as `col`, ... union all select ...`.
    fn sqlite_insert(&mut self, i: &Insert) -> Result<String, KnexError> {
        let table = self.table_name(&i.table)?;
        let sql = format!("insert into {table} ");
        let default_values = |this: &mut Self| -> Result<String, KnexError> {
            let returning = this.returning(&i.returning)?;
            Ok(format!(
                "{sql}{}{returning}",
                client::empty_insert_value(this.client)
            ))
        };
        match &i.data {
            JsValue::Array(rows) if rows.is_empty() => return Ok(String::new()),
            JsValue::Array(rows)
                if rows.len() == 1
                    && service_engine_core::js::truthy(&rows[0])
                    && service_engine_core::js::lodash_is_empty(&rows[0]) =>
            {
                return default_values(self);
            }
            JsValue::Object(map) if map.is_empty() => return default_values(self),
            JsValue::Null => return default_values(self),
            _ => {}
        }
        let (columns, rows) = prep_insert(&i.data);
        if columns.is_empty() {
            return Ok(String::new());
        }
        let cols = columns
            .iter()
            .map(|c| self.wrap_string(c))
            .collect::<Vec<_>>()
            .join(", ");
        let mut sql = format!("{sql}({cols})");
        if !self.options.use_null_as_default && rows.iter().flatten().any(JsValue::is_undefined) {
            return Err(err(
                "`sqlite` does not support inserting default values. Specify values explicitly or use the `useNullAsDefault` config flag. (see docs https://knexjs.org/guide/query-builder.html#insert).",
            ));
        }
        if rows.len() == 1 {
            let params = self.parameterize(&rows[0], true);
            sql.push_str(&format!(" values ({params})"));
        } else {
            let blocks: Vec<String> = rows
                .iter()
                .map(|row| {
                    columns
                        .iter()
                        .enumerate()
                        .map(|(k, column)| {
                            let value = row.get(k).cloned().unwrap_or_default();
                            let param = self.parameter(&value);
                            client::alias(self.client, &param, &self.wrap_string(column))
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .collect();
            sql.push_str(&format!(" select {}", blocks.join(" union all select ")));
        }
        let returning = self.returning(&i.returning)?;
        Ok(format!("{sql}{returning}"))
    }

    fn update(&mut self, u: &Update) -> Result<String, KnexError> {
        let table_raw = match &u.table {
            TableExpr::Name(n) => Some(n.clone()),
            TableExpr::Raw(_) | TableExpr::Subquery { .. } => None,
        };
        let mut sets = Vec::new();
        for (column, value) in &u.values {
            if value.is_undefined() {
                continue;
            }
            let wrapped = self.wrap_string(column);
            let param = self.parameter(value);
            sets.push(format!("{wrapped} = {param}"));
        }
        if sets.is_empty() {
            // oracle's `_prepOutbindings` already deleted the undefined members
            let columns: Vec<&str> = u
                .values
                .iter()
                .filter(|(_, v)| self.client != Client::Oracledb || !v.is_undefined())
                .map(|(k, _)| k.as_str())
                .collect();
            return Err(err(format!(
                "Empty .update() call detected! Update data does not contain any values to update. This will result in a faulty query. {} Columns: {}.",
                table_raw.map_or(String::new(), |t| format!("Table: {t}.")),
                columns.join(",")
            )));
        }
        let wheres = self.wheres(&u.wheres)?;
        let table = self.table_name(&u.table)?;
        if self.client == Client::Oracledb {
            let out_columns = Self::oracle_out_columns(&u.returning);
            let (returning, into) = self.oracle_returning_lists(&out_columns, " ?")?;
            let mut sql = format!(
                "update {table} set {}{}",
                sets.join(", "),
                if wheres.is_empty() {
                    String::new()
                } else {
                    format!(" {wheres}")
                }
            );
            if !returning.is_empty() {
                sql.push_str(&format!(" returning {returning} into{into}"));
            }
            return Ok(sql);
        }
        if self.client == Client::Mssql {
            // `output inserted.*` before the where; `;select @@rowcount` without it
            let output = self.mssql_output("inserted.", &u.returning)?;
            let rowcount = if output.is_none() {
                ";select @@rowcount"
            } else {
                ""
            };
            return Ok(format!(
                "update {table} set {}{}{}{rowcount}",
                sets.join(", "),
                output.map(|o| format!(" {o}")).unwrap_or_default(),
                if wheres.is_empty() {
                    String::new()
                } else {
                    format!(" {wheres}")
                }
            ));
        }
        let returning = self.returning(&u.returning)?;
        Ok(format!(
            "update {table} set {}{}{returning}",
            sets.join(", "),
            if wheres.is_empty() {
                String::new()
            } else {
                format!(" {wheres}")
            }
        ))
    }

    fn del(&mut self, d: &Delete) -> Result<String, KnexError> {
        let table = self.table_name(&d.table)?;
        let wheres = self.wheres(&d.wheres)?;
        if self.client == Client::Mssql {
            return Ok(format!(
                "delete from {table}{};select @@rowcount",
                if wheres.is_empty() {
                    String::new()
                } else {
                    format!(" {wheres}")
                }
            ));
        }
        Ok(format!(
            "delete from {table}{}",
            if wheres.is_empty() {
                String::new()
            } else {
                format!(" {wheres}")
            }
        ))
    }
}

/// JS truthiness (`value ? ... : ''`).
pub(crate) fn truthy_value(v: &JsValue) -> bool {
    service_engine_core::js::truthy(v)
}

/// `_prepInsert`: columns sorted (UTF-16 order) from the first row, new
/// keys of later rows spliced in sorted, missing values `undefined`.
fn prep_insert(data: &JsValue) -> (Vec<String>, Vec<Vec<JsValue>>) {
    let rows: Vec<JsValue> = match data {
        JsValue::Array(items) => items.clone(),
        other if service_engine_core::js::truthy(other) => vec![other.clone()],
        _ => Vec::new(),
    };
    let sort = |c: &mut Vec<String>| c.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let mut columns: Vec<String> = Vec::new();
    let mut values: Vec<Vec<JsValue>> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if is_nullish(row) {
            break;
        }
        let entries = object_entries(row).unwrap_or_default();
        if i == 0 {
            columns = entries.iter().map(|(k, _)| k.clone()).collect();
            sort(&mut columns);
        }
        let mut out = vec![JsValue::Undefined; columns.len()];
        for (key, value) in entries {
            let idx = match columns.iter().position(|c| *c == key) {
                Some(idx) => idx,
                None => {
                    columns.push(key.clone());
                    sort(&mut columns);
                    let idx = columns.iter().position(|c| *c == key).expect("just added");
                    for earlier in &mut values {
                        earlier.insert(idx, JsValue::Undefined);
                    }
                    out.insert(idx, JsValue::Undefined);
                    idx
                }
            };
            out[idx] = value;
        }
        values.push(out);
    }
    (columns, values)
}

/// lodash `isPlainObject(v) || Array.isArray(v)`.
fn is_plain_object_or_array(v: &JsValue) -> bool {
    matches!(v, JsValue::Object(_) | JsValue::Array(_))
}

/// `getAliasSeparatorIndex`: a case-insensitive ` as `.
fn alias_separator_index(value: &str) -> Option<usize> {
    let b = value.as_bytes();
    let mut i = 0;
    while let Some(pos) = value[i..].find(' ') {
        let p = i + pos;
        if p + 3 < b.len() && (b[p + 1] | 32) == b'a' && (b[p + 2] | 32) == b's' && b[p + 3] == b' '
        {
            return Some(p);
        }
        i = p + 1;
    }
    None
}

/// `value.toLowerCase().indexOf(' as ')` (`_aggregate`).
fn alias_separator_index_lower(value: &str) -> Option<usize> {
    value
        .to_lowercase()
        .find(" as ")
        .filter(|i| value.is_char_boundary(*i))
}

static OPERATORS: LazyLock<Vec<(&'static str, &'static str)>> = LazyLock::new(|| {
    let plain = [
        "=",
        "<",
        ">",
        "<=",
        "<=>",
        ">=",
        "<>",
        "!=",
        "like",
        "not like",
        "between",
        "not between",
        "ilike",
        "not ilike",
        "exists",
        "not exist",
        "rlike",
        "not rlike",
        "regexp",
        "not regexp",
        "match",
        "similar to",
        "not similar to",
        "&",
        "|",
        "^",
        "<<",
        ">>",
        "~",
        "~=",
        "~*",
        "!~",
        "!~*",
        "#",
        "&&",
        "@>",
        "<@",
        "||",
        "&<",
        "&>",
        "-|-",
        "@@",
        "!!",
    ];
    let mut ops: Vec<(&str, &str)> = plain.into_iter().map(|o| (o, o)).collect();
    ops.extend([("?", "\\?"), ("?|", "\\?|"), ("?&", "\\?&")]);
    ops
});

fn knex_operator(lower: &str) -> Option<&'static str> {
    OPERATORS.iter().find(|(k, _)| *k == lower).map(|(_, v)| *v)
}

#[cfg(test)]
mod tests;
