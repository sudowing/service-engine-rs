//! `GraphQLError` as Apollo formats it.

use indexmap::IndexMap;
use serde_json::Value;

use super::ast::Pos;

/// One `path` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathKey {
    Key(String),
    Index(usize),
}

impl PathKey {
    pub fn to_json(&self) -> Value {
        match self {
            PathKey::Key(k) => Value::from(k.clone()),
            PathKey::Index(i) => Value::from(*i),
        }
    }
}

/// `printPathArray(path)`
pub fn print_path(path: &[PathKey]) -> String {
    path.iter()
        .map(|k| match k {
            PathKey::Key(k) => format!(".{k}"),
            PathKey::Index(i) => format!("[{i}]"),
        })
        .collect()
}

/// A `GraphQLError`: message, node positions (for `locations`), `path` and
/// extensions in insertion order.
#[derive(Debug, Clone, PartialEq)]
pub struct GqlError {
    pub message: String,
    pub positions: Vec<Pos>,
    pub path: Option<Vec<PathKey>>,
    pub extensions: IndexMap<String, Value>,
    /// the JS error class for the stack's first line (`GraphQLError`, `Error`,
    /// `TypeError`, …)
    pub class: &'static str,
}

impl GqlError {
    pub fn new(message: impl Into<String>) -> Self {
        GqlError {
            message: message.into(),
            positions: Vec::new(),
            path: None,
            extensions: IndexMap::new(),
            class: "GraphQLError",
        }
    }

    pub fn at(mut self, positions: impl IntoIterator<Item = Pos>) -> Self {
        self.positions = positions.into_iter().collect();
        self
    }

    pub fn with_path(mut self, path: Vec<PathKey>) -> Self {
        self.path = Some(path);
        self
    }

    pub fn with_class(mut self, class: &'static str) -> Self {
        self.class = class;
        self
    }
}
