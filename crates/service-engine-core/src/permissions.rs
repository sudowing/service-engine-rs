//! Permissions & publication policy (`src/utils.ts:945-1143`, PARITY §10).

use indexmap::IndexMap;

use crate::js::{js_ordered, truthy};
use crate::naming::get_first_if_separated;
use crate::service::{DbResources, SurveyRow};
use crate::value::JsValue;

/// create bit
pub const PERMIT_CREATE: u8 = 1;
/// read / search bit
pub const PERMIT_READ: u8 = 2;
/// update bit
pub const PERMIT_UPDATE: u8 = 4;
/// delete bit
pub const PERMIT_DELETE: u8 = 8;
/// every bit
pub const PERMIT_CRUD: u8 = PERMIT_CREATE | PERMIT_READ | PERMIT_UPDATE | PERMIT_DELETE;

/// The `permit()` builder (P-003). Each call ORs a flag in; `none()` resets.
///
/// Like Node's builder object, a permission is shared, mutable state: every
/// method changes the permission it is called on and returns it, and clones
/// are the same permission. So `let ro = permit().read(); ro.create();`
/// leaves `ro` allowing create and read, as `const ro = permit().read();
/// ro.create()` does in Node.
#[derive(Debug, Clone, Default)]
pub struct Permission(std::sync::Arc<std::sync::atomic::AtomicU8>);

impl PartialEq for Permission {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl Eq for Permission {}

/// `permit()`: an empty permission to chain from.
pub fn permit() -> Permission {
    Permission::default()
}

impl Permission {
    fn or(&self, flag: u8) -> Self {
        self.0.fetch_or(flag, std::sync::atomic::Ordering::Relaxed);
        self.clone()
    }
    /// Allow create.
    pub fn create(&self) -> Self {
        self.or(PERMIT_CREATE)
    }
    /// Allow read and search.
    pub fn read(&self) -> Self {
        self.or(PERMIT_READ)
    }
    /// Allow update.
    pub fn update(&self) -> Self {
        self.or(PERMIT_UPDATE)
    }
    /// Allow delete.
    pub fn delete(&self) -> Self {
        self.or(PERMIT_DELETE)
    }
    /// Allow every operation.
    pub fn crud(&self) -> Self {
        self.create().read().update().delete()
    }
    /// Allow nothing (clears every bit).
    pub fn none(&self) -> Self {
        self.0.store(0, std::sync::atomic::Ordering::Relaxed);
        self.clone()
    }
    /// The bitmask (`get()` in Node).
    pub fn get(&self) -> u8 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Resolved permissions (`IConfigServicePermission`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ServicePermissions {
    #[serde(rename = "systemPermissions")]
    /// `systemPermissions` bits
    pub system: u8,
    #[serde(rename = "resourcePermissions")]
    /// `resourcePermissions` bits by resource
    pub resources: IndexMap<String, u8>,
}

/// `operationFlag` (P-155).
pub fn operation_flag(operation: &str) -> u8 {
    match operation {
        "create" => PERMIT_CREATE,
        "read" | "search" => PERMIT_READ,
        "update" => PERMIT_UPDATE,
        "delete" => PERMIT_DELETE,
        _ => 0,
    }
}

impl ServicePermissions {
    /// `permitted(resource, operation)` (P-156): a resource entry (even 0)
    /// replaces the system permission.
    pub fn permitted(&self, resource: &str, operation: &str) -> bool {
        let hurdle = operation_flag(operation);
        let grant = match self.resources.get(resource) {
            Some(perms) => hurdle & perms,
            None => hurdle & self.system,
        };
        grant != 0
    }
}

/// `extractPermissions(permissions)`: builders to bitmasks.
pub fn extract_permissions(permissions: &IndexMap<String, Permission>) -> IndexMap<String, u8> {
    permissions
        .iter()
        .map(|(k, p)| (k.clone(), p.get()))
        .collect()
}

/// Which operations a resource publishes (`IPublication`, P-157).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Publication {
    /// create is published
    pub create: bool,
    /// search is published
    pub search: bool,
    /// read (by key) is published
    pub read: bool,
    /// update is published
    pub update: bool,
    /// delete is published
    pub delete: bool,
    /// anything published at all
    pub any: bool,
}

/// `publicationPolicy(permissions, dbResources)(name)` (P-157).
///
/// Complex resources (`top:sub`) publish search only, and only if the
/// subresource is searchable or the complex resource has its own permission
/// entry. Views and materialized views are read-only unless they have their
/// own entry. Single-record operations need a primary key.
pub fn publication_policy(
    permissions: &ServicePermissions,
    db_resources: &DbResources,
    name: &str,
) -> Publication {
    let allow = |op: &str| permissions.permitted(name, op);
    let explicit = permissions.resources.contains_key(name);
    if name.contains(':') {
        let sub_resource = name.split(':').nth(1).unwrap_or_default();
        let search = allow("read")
            && (explicit || publication_policy(permissions, db_resources, sub_resource).search);
        return Publication {
            search,
            any: search,
            ..Publication::default()
        };
    }
    let columns: Vec<&SurveyRow> = db_resources
        .get(get_first_if_separated(name, ":"))
        .map(|cols| js_ordered(cols).into_iter().map(|(_, row)| row).collect())
        .unwrap_or_default();
    let keyed = columns
        .iter()
        .any(|c| truthy(c.get("primarykey").unwrap_or(&JsValue::Undefined)));
    let is_view = columns.first().is_some_and(|c| {
        matches!(c.get("resource_type"), Some(JsValue::String(t)) if t == "view" || t == "materialized view")
    });
    let writable = !is_view || explicit;
    let mut p = Publication {
        create: writable && allow("create"),
        search: allow("read"),
        read: keyed && allow("read"),
        update: keyed && writable && allow("update"),
        delete: keyed && writable && allow("delete"),
        any: false,
    };
    p.any = p.create || p.search || p.read || p.update || p.delete;
    p
}

/// `subqueryInputResources(policy, names)` (P-158): the subresources of
/// published complex resources that are not published themselves, in first
/// appearance order (a JS `Set`).
pub fn subquery_input_resources(
    policy: impl Fn(&str) -> Publication,
    names: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        if !name.contains(':') || !policy(name).any {
            continue;
        }
        let sub = name.split(':').nth(1).unwrap_or_default();
        if !policy(sub).any && !out.iter().any(|s| s == sub) {
            out.push(sub.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permit_chains_bitwise_flags() {
        assert_eq!(permit().get(), 0);
        assert_eq!(permit().create().read().get(), 3);
        assert_eq!(permit().crud().get(), PERMIT_CRUD);
        assert_eq!(permit().crud().none().get(), 0);
        assert_eq!(permit().none().read().get(), PERMIT_READ);
        // the builder is shared state, as in Node: an alias sees every call
        let ro = permit().read();
        let rw = ro.create();
        assert_eq!((ro.get(), rw.get()), (3, 3));
        ro.none();
        assert_eq!(rw.get(), 0);
    }

    #[test]
    fn resource_entry_replaces_system_permission() {
        let perms = ServicePermissions {
            system: PERMIT_CRUD,
            resources: IndexMap::from([("public_ro".to_owned(), permit().read().get())]),
        };
        assert!(perms.permitted("public_ro", "search"));
        assert!(!perms.permitted("public_ro", "create"));
        assert!(perms.permitted("public_other", "delete"));
        assert!(!perms.permitted("public_other", "nope"));
    }

    // ---- `permissions.spec.ts` at the policy level; the per-interface
    // observations (SDL, proto, OpenAPI, REST 404s) come with prompts 14-17.

    const OPS: [&str; 5] = ["create", "search", "read", "update", "delete"];

    fn chain(mask: u8) -> Permission {
        let mut p = permit();
        if mask & PERMIT_CREATE != 0 {
            p = p.create();
        }
        if mask & PERMIT_READ != 0 {
            p = p.read();
        }
        if mask & PERMIT_UPDATE != 0 {
            p = p.update();
        }
        if mask & PERMIT_DELETE != 0 {
            p = p.delete();
        }
        p
    }

    fn expected(mask: u8, keyed: bool) -> Vec<&'static str> {
        OPS.into_iter()
            .filter(|op| match *op {
                "create" => mask & PERMIT_CREATE != 0,
                "search" => mask & PERMIT_READ != 0,
                _ => keyed && mask & operation_flag(op) != 0,
            })
            .collect()
    }

    fn published(p: Publication) -> Vec<&'static str> {
        let flags = [p.create, p.search, p.read, p.update, p.delete];
        OPS.into_iter()
            .zip(flags)
            .filter(|(_, on)| *on)
            .map(|(op, _)| op)
            .collect()
    }

    fn table(keyed: bool, resource_type: &str) -> IndexMap<String, SurveyRow> {
        let row = |name: &str, pk: bool| -> SurveyRow {
            IndexMap::from([
                ("resource_type".to_owned(), JsValue::from(resource_type)),
                ("resource_column_name".to_owned(), JsValue::from(name)),
                (
                    "primarykey".to_owned(),
                    JsValue::Number(if pk { 1.0 } else { 0.0 }),
                ),
            ])
        };
        IndexMap::from([
            ("id".to_owned(), row("id", keyed)),
            ("name".to_owned(), row("name", false)),
        ])
    }

    fn matrix() -> (ServicePermissions, DbResources) {
        let mut db: DbResources = IndexMap::new();
        let mut resources = IndexMap::new();
        for mask in 0..16u8 {
            db.insert(format!("_p{mask}"), table(true, "table"));
            resources.insert(format!("_p{mask}"), chain(mask));
        }
        db.insert("_inherit".into(), table(true, "table"));
        db.insert("_keyless".into(), table(false, "table"));
        db.insert("_subonly".into(), table(true, "table"));
        db.insert("_readonly_view".into(), table(false, "view"));
        db.insert("_granted_view".into(), table(true, "view"));
        db.insert("_mat_view".into(), table(true, "materialized view"));
        resources.insert("_subonly".into(), permit().none());
        resources.insert("_granted_view".into(), permit().crud());
        resources.insert("_p15:_inherit".into(), permit().crud());
        let perms = ServicePermissions {
            system: PERMIT_CRUD,
            resources: extract_permissions(&resources),
        };
        (perms, db)
    }

    #[test]
    fn every_mask_publishes_its_operations() {
        let (perms, db) = matrix();
        for mask in 0..16u8 {
            let name = format!("_p{mask}");
            let p = publication_policy(&perms, &db, &name);
            assert_eq!(published(p), expected(mask, true), "{name}");
            assert_eq!(p.any, mask != 0, "{name}");
        }
    }

    #[test]
    fn inherit_system_permission_and_keyless_resources() {
        let (perms, db) = matrix();
        assert_eq!(
            published(publication_policy(&perms, &db, "_inherit")),
            expected(15, true)
        );
        assert_eq!(
            published(publication_policy(&perms, &db, "_keyless")),
            ["create", "search"]
        );
        assert_eq!(
            published(publication_policy(&perms, &db, "_keyless")),
            expected(15, false)
        );
    }

    #[test]
    fn views_are_read_only_unless_granted() {
        let (perms, db) = matrix();
        assert_eq!(
            published(publication_policy(&perms, &db, "_readonly_view")),
            ["search"]
        );
        assert_eq!(
            published(publication_policy(&perms, &db, "_mat_view")),
            ["search", "read"]
        );
        assert_eq!(
            published(publication_policy(&perms, &db, "_granted_view")),
            expected(15, true)
        );
    }

    #[test]
    fn system_none_with_a_resource_override() {
        let mut db: DbResources = IndexMap::new();
        db.insert("_open".into(), table(true, "table"));
        db.insert("_closed".into(), table(true, "table"));
        let perms = ServicePermissions {
            system: permit().none().get(),
            resources: extract_permissions(&IndexMap::from([(
                "_open".to_owned(),
                permit().read(),
            )])),
        };
        assert_eq!(
            published(publication_policy(&perms, &db, "_open")),
            ["search", "read"]
        );
        assert!(!publication_policy(&perms, &db, "_closed").any);
    }

    #[test]
    fn complex_resources_publish_search_only_and_respect_the_subresource() {
        let (perms, db) = matrix();
        let search_only = Publication {
            search: true,
            any: true,
            ..Publication::default()
        };
        // hidden subresource, no own entry
        assert_eq!(
            publication_policy(&perms, &db, "_p15:_p0"),
            Publication::default()
        );
        // readable subresource
        assert_eq!(publication_policy(&perms, &db, "_p15:_p2"), search_only);
        // explicit full grant: still search only
        assert_eq!(
            publication_policy(&perms, &db, "_p15:_inherit"),
            search_only
        );
        // no own entry: the complex name inherits the system permission
        assert_eq!(publication_policy(&perms, &db, "_p13:_p2"), search_only);
    }

    #[test]
    fn hidden_subresources_of_published_complex_resources_publish_search_inputs() {
        let (mut perms, db) = matrix();
        perms
            .resources
            .insert("_inherit:_subonly".into(), PERMIT_READ);
        let names: Vec<String> = [
            "_inherit:_subonly",
            "_p15:_p0",
            "_p15:_p2",
            "_inherit:_subonly",
        ]
        .map(str::to_owned)
        .to_vec();
        let inputs = subquery_input_resources(|n| publication_policy(&perms, &db, n), &names);
        assert_eq!(inputs, ["_subonly"]);
    }
}
