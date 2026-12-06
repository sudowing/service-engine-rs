//! A graphql-js 16.15-compatible GraphQL engine: the parser with its syntax
//! errors, the schema built from SDL (graphql-js type order, built-in
//! descriptions, introspection), the specified validation rules with their
//! messages, input/output coercion and execution. The REST-facing service
//! (`crate::service`) and the Apollo endpoint (`crate::http`) sit on top.
//!
//! async-graphql is not used: its introspection order, built-in
//! descriptions and directives, validation rules and messages, parse
//! errors and scalar coercion messages all differ from graphql-js, and the
//! parity fixtures pin every one of them.

pub mod ast;
pub mod error;
pub mod execute;
pub mod jsutil;
pub mod parser;
pub mod schema;
pub mod validation;
pub mod values;
