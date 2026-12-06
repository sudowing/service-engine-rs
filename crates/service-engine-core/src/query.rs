//! The query model: the statements knex's query builder records for the
//! calls `src/database.ts` makes, as data. [`crate::database`] builds it
//! (the port of `database.ts`), and each dialect's knex-compatible compiler
//! (`service-engine-dialects::knex`) turns it into SQL text.
//!
//! The shapes follow knex 3's `_statements` / `_single` closely, because
//! knex's quirks live there: a `select(undefined)` adds no column
//! statement, a `distinct(undefined)` selects `"undefined"`, the `where`
//! callback runs lazily at compile time (so errors in it are compile errors,
//! [`Where::Throw`]), and a raw fragment without bindings is not scanned for
//! placeholders.

use indexmap::IndexMap;

use crate::value::JsValue;

/// A whole statement (knex `_method`).
#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    Select(Box<Select>),
    Insert(Insert),
    Update(Update),
    Delete(Delete),
}

/// `select` (also `first`, `count` and friends).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Select {
    /// `columns` statements in call order (`select`, `distinct`, `count`)
    pub columns: Vec<ColumnsStatement>,
    /// `from(...)` / the builder's table
    pub from: Option<TableExpr>,
    pub wheres: Vec<Where>,
    /// `groupBy(...)` statements, each a list of columns
    pub group_by: Vec<Vec<JsValue>>,
    pub order_by: Vec<OrderItem>,
    /// `_single.limit`: already `parseInt`ed (may be negative or huge)
    pub limit: Option<f64>,
    /// `_single.offset`: already `parseInt`ed and non-negative
    pub offset: Option<f64>,
}

/// One `columns` statement.
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnsStatement {
    /// `select(cols)` / `distinct(cols)`
    Columns {
        distinct: bool,
        value: Vec<ColumnItem>,
    },
    /// `count("* as count")` etc. (`_aggregate`)
    Aggregate { method: String, value: String },
}

/// A column in a `columns` statement: an identifier (wrapped; numbers are
/// written as they are) or a raw fragment.
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnItem {
    Value(JsValue),
    Raw(Raw),
}

/// A table: a name (`schema.table`, wrapped per segment), a raw fragment,
/// or a nested query (P20).
#[derive(Debug, Clone, PartialEq)]
pub enum TableExpr {
    Name(String),
    Raw(Raw),
    /// knex `from(builder.as(alias))`: the inner query is compiled with the
    /// outer one, so its values stay bound parameters (they are never
    /// rendered into the outer SQL as text). Written `(<inner>) as "alias"`
    /// (Oracle: `(<inner>) "alias"`).
    Subquery {
        query: Box<Select>,
        alias: String,
    },
}

/// `knex.raw(sql, bindings)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Raw {
    pub sql: String,
    /// `None`: no bindings given, the SQL is taken verbatim. `Some`: `??`
    /// takes an identifier, `?` a value, `\?` is a literal `?`; the count must
    /// match ("Expected n bindings, saw m").
    pub bindings: Option<Vec<RawBinding>>,
}

impl Raw {
    pub fn text(sql: impl Into<String>) -> Self {
        Raw {
            sql: sql.into(),
            bindings: None,
        }
    }
    pub fn with_bindings(sql: impl Into<String>, bindings: Vec<RawBinding>) -> Self {
        Raw {
            sql: sql.into(),
            bindings: Some(bindings),
        }
    }
}

/// A binding of a raw fragment: a value, or another raw fragment (inlined).
#[derive(Debug, Clone, PartialEq)]
pub enum RawBinding {
    Value(JsValue),
    Raw(Raw),
}

/// One `where` statement (`bool` is always `and` in service-engine).
#[derive(Debug, Clone, PartialEq)]
pub enum Where {
    /// `where(column, operator, value)` (`whereBasic`)
    Basic {
        column: JsValue,
        operator: String,
        value: JsValue,
        not: bool,
    },
    /// `whereIn(column, values)`; `column` may be an array (`("n") in (...)`)
    In {
        column: JsValue,
        values: JsValue,
        not: bool,
    },
    /// `whereNull(column)`
    Null { column: JsValue, not: bool },
    /// `whereBetween(column, [a, b])`
    Between {
        column: JsValue,
        values: Vec<JsValue>,
        not: bool,
    },
    /// `where(raw)` / `whereRaw(sql, bindings)`
    Raw { raw: Raw, not: bool },
    /// `where((qb) => ...)`: compiled as `(<inner>)`, omitted when empty
    Wrapped { wheres: Vec<Where>, not: bool },
    /// A JS exception thrown while knex runs a `where` callback. Callbacks
    /// run when the query is compiled, before the callback's statements are
    /// compiled, so compiling the enclosing group raises it.
    Throw(String),
}

/// `orderBy([{ column, order }])` item (`orderByBasic`).
#[derive(Debug, Clone, PartialEq)]
pub struct OrderItem {
    pub column: JsValue,
    /// `asc`/`desc` (any case) are kept as written; anything else is `asc`
    pub direction: JsValue,
}

/// `ISearchQueryContext.orderBy[]`: `{ column, order }`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OrderBy {
    pub column: String,
    /// `asc` | `desc`
    pub order: String,
}

/// `insert(data, returning).into(table)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Insert {
    pub table: TableExpr,
    /// an object or an array of objects
    pub data: JsValue,
    /// `_single.returning` (set only when not `isEmpty`)
    pub returning: Option<JsValue>,
}

/// `db(table).where(...).update(values, returning)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub table: TableExpr,
    pub wheres: Vec<Where>,
    /// `_single.update`, keys in JS order
    pub values: IndexMap<String, JsValue>,
    pub returning: Option<JsValue>,
}

/// `db(table).where(...).delete()`.
#[derive(Debug, Clone, PartialEq)]
pub struct Delete {
    pub table: TableExpr,
    pub wheres: Vec<Where>,
}
