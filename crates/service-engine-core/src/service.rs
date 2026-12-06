//! State built at startup (`prepare()`, `src/setup.ts`) and shared by the
//! REST, GraphQL and gRPC interfaces.

use indexmap::IndexMap;

use crate::config::Metadata;
use crate::log::Logger;
use crate::permissions::{Publication, ServicePermissions};
use crate::validation::ResourceValidator;
use crate::value::JsValue;

/// One raw survey row, column order as the driver returned it (P-223).
pub type SurveyRow = IndexMap<String, JsValue>;

/// `dbResources`: resource name -> column -> survey row. Complex resources
/// are appended pointing at their top resource's columns (P-039).
pub type DbResources = IndexMap<String, IndexMap<String, SurveyRow>>;

pub use crate::resource::ResourceMap;

pub struct ServiceState {
    pub metadata: Metadata,
    pub logger: Logger,
    pub resources: ResourceMap,
    pub db_resources: DbResources,
    pub survey_rows: Vec<SurveyRow>,
    /// the resource validators (`validators`, unredacted)
    pub validators: IndexMap<String, ResourceValidator>,
    pub permissions: ServicePermissions,
    pub supports_return: bool,
    pub hard_delete: bool,
    /// `AppShortName`: gRPC service name (P-012)
    pub app_short_name: String,
}

impl ServiceState {
    /// `publicationPolicy(permissions, dbResources)(name)` (P-157).
    pub fn publication(&self, name: &str) -> Publication {
        crate::permissions::publication_policy(&self.permissions, &self.db_resources, name)
    }
}
