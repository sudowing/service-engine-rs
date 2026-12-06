//! Errors (`StartupError`, `src/setup.ts:37-47`; resource rejections, P-150).

use std::fmt;

/// `StartupError.code` (P-002).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupErrorCode {
    /// a published resource or column name GraphQL cannot represent
    UnsupportedCharacterInDb,
    /// a complex resource names a resource that does not exist
    BadConfigComplexResource,
    /// the gRPC server could not bind its port
    BadGrpcBind,
    /// `ENABLE_HARD_DELETE` asked for soft delete, which was removed
    SoftDeleteRemoved,
    /// the GraphQL SDL generated from the database does not parse (P26),
    /// e.g. a column name starting with a digit
    InvalidGraphqlSchema,
}

impl StartupErrorCode {
    /// The code string (`"BAD_GRPC_BIND"`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedCharacterInDb => "UNSUPPORTED_CHARACTER_IN_DB",
            Self::BadConfigComplexResource => "BAD_CONFIG_COMPLEX_RESOURCE",
            Self::BadGrpcBind => "BAD_GRPC_BIND",
            Self::SoftDeleteRemoved => "SOFT_DELETE_REMOVED",
            Self::InvalidGraphqlSchema => "INVALID_GRAPHQL_SCHEMA",
        }
    }
}

/// Raised when `ignite()` cannot start (P-002). `detail` is the JSON object
/// Node attaches.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct StartupError {
    /// what failed
    pub code: StartupErrorCode,
    /// the Node message text
    pub message: String,
    /// the JSON detail Node attaches
    pub detail: serde_json::Value,
}

/// Failures `ignite()` can report besides `StartupError` (driver errors,
/// invalid configuration such as a missing `appShortName`, P-012/P-013).
#[derive(Debug, thiserror::Error)]
pub enum IgniteError {
    /// a `StartupError`, as Node rejects with
    #[error(transparent)]
    Startup(#[from] StartupError),
    /// invalid configuration (Node throws a `TypeError` for these)
    #[error("{0}")]
    Config(String),
    /// the database could not be reached or surveyed
    #[error("database error: {0}")]
    Database(String),
}

/// `IRejectResource`: `{ errorType, error }` returned by resource calls
/// (P-150) and sent as the REST 400 body.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRejection {
    /// `context_errors` | `validation_error`
    pub error_type: String,
    /// serialized exactly as the Node JSON body
    pub error: serde_json::Value,
}

impl ServiceRejection {
    /// `rejectResource(errorType, error)`.
    pub fn new(error_type: &str, error: &crate::value::JsValue) -> Self {
        Self {
            error_type: error_type.to_owned(),
            error: error.to_json_value(),
        }
    }
}

/// `resolveResource(result)`: `{ result }`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedResource<T> {
    /// the resolved value
    pub result: T,
}

/// `resolveResource(result)`
pub fn resolve_resource<T>(result: T) -> ResolvedResource<T> {
    ResolvedResource { result }
}

impl fmt::Display for ServiceRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.error_type)
    }
}
