//! Port of graphql-js 16.15 `validate(schema, document, specifiedRules)`:
//! `TypeInfo`, `visitInParallel` semantics (rules run in `specifiedRules`
//! order at every node; a rule that returns `false` skips the subtree for
//! itself only), every specified rule with its exact message, the 100-error
//! limit and the fragment / complexity work budgets.

use std::collections::{HashMap, HashSet};

use indexmap::{IndexMap, IndexSet};
use service_engine_core::value::JsValue;

use super::ast::*;
use super::error::GqlError;
use super::jsutil::{did_you_mean, natural_compare, print_type, print_value, suggestion_list};
use super::schema::{DirectiveDef, FieldDef, InputValueDef, Schema, TypeDef, TypeKind, TypeRef};
use super::values::parse_literal;

const MAX_ERRORS: usize = 100;
const MAX_FRAGMENT_WORK: i64 = 50000;
const MAX_COMPLEXITY_BUDGET: i64 = 500000;
const MAX_CONFLICT_DETAIL_LENGTH: usize = 1000;
const MAX_CONFLICT_NODES: usize = 20;
const MAX_LISTS_DEPTH: usize = 3;

/// Validation stopped early (error limit or work budget).
struct Abort;

type VResult = Result<(), Abort>;

// ------------------------------------------------------------------ TypeInfo

#[derive(Clone, Default)]
struct TypeInfo<'s> {
    type_stack: Vec<Option<TypeRef>>,
    parent_type_stack: Vec<Option<&'s TypeDef>>,
    input_type_stack: Vec<Option<TypeRef>>,
    field_def_stack: Vec<Option<&'s FieldDef>>,
    default_value_stack: Vec<Option<JsValue>>,
    directive: Option<&'s DirectiveDef>,
    argument: Option<&'s InputValueDef>,
}

impl<'s> TypeInfo<'s> {
    fn get_type(&self) -> Option<&TypeRef> {
        self.type_stack.last().and_then(Option::as_ref)
    }
    fn get_parent_type(&self) -> Option<&'s TypeDef> {
        self.parent_type_stack.last().copied().flatten()
    }
    fn get_input_type(&self) -> Option<&TypeRef> {
        self.input_type_stack.last().and_then(Option::as_ref)
    }
    fn get_parent_input_type(&self) -> Option<&TypeRef> {
        let n = self.input_type_stack.len();
        if n < 2 {
            return None;
        }
        self.input_type_stack[n - 2].as_ref()
    }
    fn get_field_def(&self) -> Option<&'s FieldDef> {
        self.field_def_stack.last().copied().flatten()
    }
    fn get_default_value(&self) -> Option<&JsValue> {
        self.default_value_stack.last().and_then(Option::as_ref)
    }
}

#[derive(Clone, Copy)]
enum Node<'a> {
    Document(&'a Document),
    Operation(&'a OperationDefinition),
    Fragment(&'a FragmentDefinition),
    TypeSystem(&'a TypeSystemDefinition),
    VariableDefinition(&'a VariableDefinition),
    SelectionSet(&'a SelectionSet),
    Field(&'a Field),
    FragmentSpread(&'a FragmentSpread),
    InlineFragment(&'a InlineFragment),
    Argument(&'a Argument),
    Directive(&'a Directive, Option<&'static str>),
    NamedType(&'a NamedType, bool),
    Value(&'a Value),
    ObjectField(&'a ObjectField),
    FieldDefinition(&'a FieldDefinition),
    InputValueDefinition(&'a InputValueDefinition),
    EnumValueDefinition(&'a EnumValueDefinition),
}

impl Node<'_> {
    fn id(&self) -> usize {
        match self {
            Node::Document(n) => *n as *const _ as usize,
            Node::Operation(n) => *n as *const _ as usize,
            Node::Fragment(n) => *n as *const _ as usize,
            Node::TypeSystem(n) => *n as *const _ as usize,
            Node::VariableDefinition(n) => *n as *const _ as usize,
            Node::SelectionSet(n) => *n as *const _ as usize,
            Node::Field(n) => *n as *const _ as usize,
            Node::FragmentSpread(n) => *n as *const _ as usize,
            Node::InlineFragment(n) => *n as *const _ as usize,
            Node::Argument(n) => *n as *const _ as usize,
            Node::Directive(n, _) => *n as *const _ as usize,
            Node::NamedType(n, _) => *n as *const _ as usize,
            Node::Value(n) => *n as *const _ as usize,
            Node::ObjectField(n) => *n as *const _ as usize,
            Node::FieldDefinition(n) => *n as *const _ as usize,
            Node::InputValueDefinition(n) => *n as *const _ as usize,
            Node::EnumValueDefinition(n) => *n as *const _ as usize,
        }
    }
}

fn type_enter<'s>(schema: &'s Schema, ti: &mut TypeInfo<'s>, node: Node<'_>) {
    match node {
        Node::SelectionSet(_) => {
            let named = ti
                .get_type()
                .and_then(|t| schema.named(t))
                .filter(|t| t.is_composite());
            ti.parent_type_stack.push(named);
        }
        Node::Field(f) => {
            let parent = ti.get_parent_type();
            let def = parent.and_then(|p| schema.field_def(&p.name, &f.name.value));
            let ty = def
                .map(|d| d.ty.clone())
                .filter(|t| schema.is_output_type(t));
            ti.field_def_stack.push(def);
            ti.type_stack.push(ty);
        }
        Node::Directive(d, _) => ti.directive = schema.directive(&d.name.value),
        Node::Operation(op) => {
            let root = schema
                .root_type(op.operation)
                .filter(|t| t.kind == TypeKind::Object);
            ti.type_stack
                .push(root.map(|t| TypeRef::Named(t.name.clone())));
        }
        Node::InlineFragment(i) => {
            let ty = match &i.type_condition {
                Some(tc) => schema.type_from_ast(&TypeNode::Named(tc.clone())),
                None => ti.get_type().map(|t| TypeRef::Named(t.named().to_owned())),
            };
            ti.type_stack.push(ty.filter(|t| schema.is_output_type(t)));
        }
        Node::Fragment(f) => {
            let ty = schema.type_from_ast(&TypeNode::Named(f.type_condition.clone()));
            ti.type_stack.push(ty.filter(|t| schema.is_output_type(t)));
        }
        Node::VariableDefinition(v) => {
            let ty = schema
                .type_from_ast(&v.ty)
                .filter(|t| schema.is_input_type(t));
            ti.input_type_stack.push(ty);
        }
        Node::Argument(a) => {
            let args: Option<&'s [InputValueDef]> = match ti.directive {
                Some(d) => Some(&d.args),
                None => ti.get_field_def().map(|f| f.args.as_slice()),
            };
            let def = args.and_then(|args| args.iter().find(|x| x.name == a.name.value));
            ti.argument = def;
            ti.default_value_stack
                .push(def.and_then(|d| d.default_value.clone()));
            ti.input_type_stack.push(
                def.map(|d| d.ty.clone())
                    .filter(|t| schema.is_input_type(t)),
            );
        }
        Node::Value(Value::List(..)) => {
            let item = ti.get_input_type().map(|t| match t.nullable() {
                TypeRef::List(inner) => (**inner).clone(),
                other => other.clone(),
            });
            ti.default_value_stack.push(None);
            ti.input_type_stack
                .push(item.filter(|t| schema.is_input_type(t)));
        }
        Node::ObjectField(f) => {
            let object = ti.get_input_type().and_then(|t| schema.named(t));
            let field = object
                .filter(|o| o.kind == TypeKind::InputObject)
                .and_then(|o| o.input_fields.get(&f.name.value));
            ti.default_value_stack
                .push(field.and_then(|d| d.default_value.clone()));
            ti.input_type_stack.push(
                field
                    .map(|d| d.ty.clone())
                    .filter(|t| schema.is_input_type(t)),
            );
        }
        _ => {}
    }
}

fn type_leave(ti: &mut TypeInfo<'_>, node: Node<'_>) {
    match node {
        Node::SelectionSet(_) => {
            ti.parent_type_stack.pop();
        }
        Node::Field(_) => {
            ti.field_def_stack.pop();
            ti.type_stack.pop();
        }
        Node::Directive(..) => ti.directive = None,
        Node::Operation(_) | Node::InlineFragment(_) | Node::Fragment(_) => {
            ti.type_stack.pop();
        }
        Node::VariableDefinition(_) => {
            ti.input_type_stack.pop();
        }
        Node::Argument(_) => {
            ti.argument = None;
            ti.default_value_stack.pop();
            ti.input_type_stack.pop();
        }
        Node::Value(Value::List(..)) | Node::ObjectField(_) => {
            ti.default_value_stack.pop();
            ti.input_type_stack.pop();
        }
        _ => {}
    }
}

/// Children in graphql-js `QueryDocumentKeys` order (descriptions skipped).
fn children<'a>(node: Node<'a>, in_sdl: bool) -> Vec<Node<'a>> {
    let mut out = Vec::new();
    let directives = |out: &mut Vec<Node<'a>>, ds: &'a [Directive], loc: Option<&'static str>| {
        for d in ds {
            out.push(Node::Directive(d, loc));
        }
    };
    match node {
        Node::Document(d) => {
            for def in &d.definitions {
                out.push(match def {
                    Definition::Operation(o) => Node::Operation(o),
                    Definition::Fragment(f) => Node::Fragment(f),
                    Definition::TypeSystem(t) => Node::TypeSystem(t),
                });
            }
        }
        Node::Operation(o) => {
            for v in &o.variable_definitions {
                out.push(Node::VariableDefinition(v));
            }
            let loc = match o.operation {
                OperationType::Query => "QUERY",
                OperationType::Mutation => "MUTATION",
                OperationType::Subscription => "SUBSCRIPTION",
            };
            directives(&mut out, &o.directives, Some(loc));
            out.push(Node::SelectionSet(&o.selection_set));
        }
        Node::VariableDefinition(v) => {
            push_type(&mut out, &v.ty, false);
            if let Some(d) = &v.default_value {
                out.push(Node::Value(d));
            }
            directives(&mut out, &v.directives, Some("VARIABLE_DEFINITION"));
        }
        Node::SelectionSet(s) => {
            for sel in &s.selections {
                out.push(match sel {
                    Selection::Field(f) => Node::Field(f),
                    Selection::FragmentSpread(f) => Node::FragmentSpread(f),
                    Selection::InlineFragment(f) => Node::InlineFragment(f),
                });
            }
        }
        Node::Field(f) => {
            for a in &f.arguments {
                out.push(Node::Argument(a));
            }
            directives(&mut out, &f.directives, Some("FIELD"));
            if let Some(s) = &f.selection_set {
                out.push(Node::SelectionSet(s));
            }
        }
        Node::Argument(a) => out.push(Node::Value(&a.value)),
        Node::FragmentSpread(s) => directives(&mut out, &s.directives, Some("FRAGMENT_SPREAD")),
        Node::InlineFragment(i) => {
            if let Some(tc) = &i.type_condition {
                out.push(Node::NamedType(tc, false));
            }
            directives(&mut out, &i.directives, Some("INLINE_FRAGMENT"));
            out.push(Node::SelectionSet(&i.selection_set));
        }
        Node::Fragment(f) => {
            out.push(Node::NamedType(&f.type_condition, false));
            directives(&mut out, &f.directives, Some("FRAGMENT_DEFINITION"));
            out.push(Node::SelectionSet(&f.selection_set));
        }
        Node::Value(Value::List(items, _)) => {
            for v in items {
                out.push(Node::Value(v));
            }
        }
        Node::Value(Value::Object(fields, _)) => {
            for f in fields {
                out.push(Node::ObjectField(f));
            }
        }
        Node::ObjectField(f) => out.push(Node::Value(&f.value)),
        Node::Directive(d, _) => {
            for a in &d.arguments {
                out.push(Node::Argument(a));
            }
        }
        Node::TypeSystem(t) => {
            let loc: Option<&'static str> = Some(match t.kind {
                TypeSystemKind::Schema => "SCHEMA",
                TypeSystemKind::Scalar => "SCALAR",
                TypeSystemKind::Object => "OBJECT",
                TypeSystemKind::Interface => "INTERFACE",
                TypeSystemKind::Union => "UNION",
                TypeSystemKind::Enum => "ENUM",
                TypeSystemKind::InputObject => "INPUT_OBJECT",
                TypeSystemKind::Directive => "DIRECTIVE_DEFINITION",
            });
            if t.kind == TypeSystemKind::Directive {
                for a in &t.input_fields {
                    out.push(Node::InputValueDefinition(a));
                }
                return out;
            }
            if t.kind == TypeSystemKind::Schema {
                directives(&mut out, &t.directives, loc);
                for (_, named, _) in &t.operation_types {
                    out.push(Node::NamedType(named, true));
                }
                return out;
            }
            for i in &t.interfaces {
                out.push(Node::NamedType(i, true));
            }
            if t.kind != TypeSystemKind::Union {
                directives(&mut out, &t.directives, loc);
            }
            for f in &t.fields {
                out.push(Node::FieldDefinition(f));
            }
            if t.kind == TypeSystemKind::Union {
                directives(&mut out, &t.directives, loc);
                for m in &t.types {
                    out.push(Node::NamedType(m, true));
                }
            }
            for v in &t.values {
                out.push(Node::EnumValueDefinition(v));
            }
            for f in &t.input_fields {
                out.push(Node::InputValueDefinition(f));
            }
        }
        Node::FieldDefinition(f) => {
            for a in &f.arguments {
                out.push(Node::InputValueDefinition(a));
            }
            push_type(&mut out, &f.ty, true);
            directives(&mut out, &f.directives, Some("FIELD_DEFINITION"));
        }
        Node::InputValueDefinition(v) => {
            push_type(&mut out, &v.ty, true);
            if let Some(d) = &v.default_value {
                out.push(Node::Value(d));
            }
            // the location is fixed up by the caller (argument vs input field)
            directives(&mut out, &v.directives, None);
        }
        Node::EnumValueDefinition(v) => directives(&mut out, &v.directives, Some("ENUM_VALUE")),
        _ => {}
    }
    let _ = in_sdl;
    out
}

fn push_type<'a>(out: &mut Vec<Node<'a>>, ty: &'a TypeNode, sdl: bool) {
    out.push(Node::NamedType(ty.named(), sdl));
}

// ------------------------------------------------------------------ context

struct Usage<'a> {
    node: &'a Variable,
    ty: Option<TypeRef>,
    default_value: Option<JsValue>,
    parent_type: Option<TypeRef>,
}

struct Context<'a, 's> {
    schema: &'s Schema,
    document: &'a Document,
    fragments: HashMap<&'a str, &'a FragmentDefinition>,
    errors: Vec<GqlError>,
    fragment_work: i64,
}

impl<'a, 's> Context<'a, 's> {
    fn report(&mut self, e: GqlError) -> VResult {
        if self.errors.len() >= MAX_ERRORS {
            self.errors.push(GqlError::new(
                "Too many validation errors, error limit reached. Validation aborted.",
            ));
            return Err(Abort);
        }
        self.errors.push(e);
        Ok(())
    }

    fn spend_fragment_work(&mut self, cost: usize) -> VResult {
        self.fragment_work -= cost as i64;
        if self.fragment_work < 0 {
            return Err(Abort);
        }
        Ok(())
    }

    fn fragment(&self, name: &str) -> Option<&'a FragmentDefinition> {
        self.fragments.get(name).copied()
    }

    /// `getFragmentSpreads(selectionSet)`
    fn fragment_spreads(&self, set: &'a SelectionSet) -> Vec<&'a FragmentSpread> {
        let mut spreads = Vec::new();
        let mut to_visit = vec![set];
        while let Some(set) = to_visit.pop() {
            for sel in &set.selections {
                match sel {
                    Selection::FragmentSpread(s) => spreads.push(s),
                    Selection::Field(f) => {
                        if let Some(s) = &f.selection_set {
                            to_visit.push(s);
                        }
                    }
                    Selection::InlineFragment(i) => to_visit.push(&i.selection_set),
                }
            }
        }
        spreads
    }

    /// `getRecursivelyReferencedFragmentsForOperations(operations)`
    fn recursively_referenced_fragments(
        &mut self,
        sets: &[&'a SelectionSet],
    ) -> Result<Vec<&'a FragmentDefinition>, Abort> {
        let mut names: IndexSet<String> = IndexSet::new();
        for set in sets {
            for s in self.fragment_spreads(set) {
                names.insert(s.name.value.clone());
            }
        }
        self.spend_fragment_work(names.len())?;
        let mut fragments = Vec::new();
        let mut i = 0;
        while i < names.len() {
            let name = names[i].clone();
            i += 1;
            if let Some(frag) = self.fragment(&name) {
                fragments.push(frag);
                let spreads = self.fragment_spreads(&frag.selection_set);
                self.spend_fragment_work(spreads.len())?;
                for s in spreads {
                    names.insert(s.name.value.clone());
                }
            }
        }
        Ok(fragments)
    }

    /// `getVariableUsages(node)` for an operation or fragment.
    fn variable_usages(&self, node: Node<'a>) -> Vec<Usage<'a>> {
        let mut ti = TypeInfo::default();
        let mut usages = Vec::new();
        self.walk_usages(node, &mut ti, &mut usages);
        usages
    }

    fn walk_usages(&self, node: Node<'a>, ti: &mut TypeInfo<'s>, usages: &mut Vec<Usage<'a>>) {
        if let Node::VariableDefinition(_) = node {
            return;
        }
        type_enter(self.schema, ti, node);
        if let Node::Value(Value::Variable(v)) = node {
            usages.push(Usage {
                node: v,
                ty: ti.get_input_type().cloned(),
                default_value: ti.get_default_value().cloned(),
                parent_type: ti.get_parent_input_type().cloned(),
            });
        }
        for child in children(node, false) {
            self.walk_usages(child, ti, usages);
        }
        type_leave(ti, node);
    }

    /// `getRecursiveVariableUsages(operation)`
    fn recursive_variable_usages(
        &mut self,
        op: &'a OperationDefinition,
    ) -> Result<Vec<Usage<'a>>, Abort> {
        let fragments = self.recursively_referenced_fragments(&[&op.selection_set])?;
        self.spend_fragment_work(fragments.len())?;
        let mut fragment_usages = Vec::new();
        for frag in fragments {
            let local = self.variable_usages(Node::Fragment(frag));
            self.spend_fragment_work(local.len())?;
            fragment_usages.extend(local);
        }
        self.spend_fragment_work(fragment_usages.len())?;
        let mut usages = self.variable_usages(Node::Operation(op));
        usages.extend(fragment_usages);
        Ok(usages)
    }
}

// ------------------------------------------------------------------ rules

#[derive(Default)]
struct RuleState<'a> {
    // LoneAnonymousOperation
    operation_count: usize,
    // UniqueOperationNames / UniqueFragmentNames
    known_operation_names: HashMap<String, Pos>,
    known_fragment_names: HashMap<String, Pos>,
    // NoUnusedFragments
    operation_defs: Vec<&'a OperationDefinition>,
    fragment_defs: Vec<&'a FragmentDefinition>,
    // NoFragmentCycles
    visited_frags: HashSet<String>,
    // NoUndefinedVariables / NoUnusedVariables / VariablesInAllowedPosition
    defined_variables: HashSet<String>,
    variable_defs: Vec<&'a VariableDefinition>,
    var_def_map: HashMap<String, &'a VariableDefinition>,
    // UniqueDirectivesPerLocation
    type_directives: HashMap<String, HashMap<String, Pos>>,
    schema_directives: HashMap<String, Pos>,
    // UniqueInputFieldNames
    known_names_stack: Vec<HashMap<String, Pos>>,
    known_names: HashMap<String, Pos>,
    // MaxIntrospectionDepth
    checked_fragments: HashMap<String, usize>,
    exceeded_fragments: HashMap<String, usize>,
    // OverlappingFieldsCanBeMerged
    overlap: OverlapState<'a>,
}

/// Rules whose subtree skipping changes what they see.
#[derive(Default)]
struct Skips {
    known_argument_names: Option<usize>,
    values_of_correct_type: Option<usize>,
    max_introspection_depth: Option<usize>,
}

struct Validator<'a, 's> {
    ctx: Context<'a, 's>,
    ti: TypeInfo<'s>,
    rules: RuleState<'a>,
    skips: Skips,
    /// the top-level definition being visited is a type-system node
    in_sdl: bool,
    /// for each enclosing input value definition: is its parent an input object
    input_value_parents: Vec<bool>,
    /// the selection set being entered belongs to an inline fragment
    current_parent_is_inline: bool,
    /// Apollo's `NoIntrospection` rule (introspection disabled)
    no_introspection: bool,
}

fn is_type_definition(def: &TypeSystemDefinition) -> bool {
    !matches!(def.kind, TypeSystemKind::Schema | TypeSystemKind::Directive)
}

impl<'a, 's> Validator<'a, 's> {
    fn walk(&mut self, node: Node<'a>) -> VResult {
        if let Node::TypeSystem(_) = node {
            self.in_sdl = true;
        }
        if let Node::Operation(_) | Node::Fragment(_) = node {
            self.in_sdl = false;
        }
        type_enter(self.ctx.schema, &mut self.ti, node);
        self.enter(node)?;
        for child in children(node, self.in_sdl) {
            let child = match (node, child) {
                // directives on an input value definition: argument vs input field
                (Node::InputValueDefinition(_), Node::Directive(d, None)) => {
                    Node::Directive(d, Some(self.input_value_location()))
                }
                (_, Node::NamedType(n, _)) => Node::NamedType(n, self.in_sdl),
                _ => child,
            };
            if let Node::InputValueDefinition(_) = child {
                self.input_value_parents.push(
                    matches!(node, Node::TypeSystem(t) if t.kind == TypeSystemKind::InputObject),
                );
                self.walk(child)?;
                self.input_value_parents.pop();
                continue;
            }
            if let (Node::InlineFragment(_), Node::SelectionSet(_)) = (node, child) {
                self.current_parent_is_inline = true;
            }
            self.walk(child)?;
        }
        self.leave(node)?;
        type_leave(&mut self.ti, node);
        Ok(())
    }

    fn input_value_location(&self) -> &'static str {
        if self.input_value_parents.last().copied().unwrap_or(false) {
            "INPUT_FIELD_DEFINITION"
        } else {
            "ARGUMENT_DEFINITION"
        }
    }

    fn skipping(slot: Option<usize>) -> bool {
        slot.is_some()
    }

    fn enter(&mut self, node: Node<'a>) -> VResult {
        let id = node.id();
        match node {
            Node::Document(doc) => {
                // ExecutableDefinitions
                for def in &doc.definitions {
                    if let Definition::TypeSystem(t) = def {
                        let name = if t.kind == TypeSystemKind::Schema {
                            "schema".to_owned()
                        } else {
                            format!(
                                "\"{}\"",
                                t.name.as_ref().map(|n| n.value.as_str()).unwrap_or("")
                            )
                        };
                        self.ctx.report(
                            GqlError::new(format!("The {name} definition is not executable."))
                                .at([t.pos]),
                        )?;
                    }
                }
                // LoneAnonymousOperation
                self.rules.operation_count = doc
                    .definitions
                    .iter()
                    .filter(|d| matches!(d, Definition::Operation(_)))
                    .count();
            }
            Node::Operation(op) => {
                // UniqueOperationNames
                if let Some(name) = &op.name {
                    if let Some(first) = self.rules.known_operation_names.get(&name.value) {
                        let first = *first;
                        self.ctx.report(
                            GqlError::new(format!(
                                "There can be only one operation named \"{}\".",
                                name.value
                            ))
                            .at([first, name.pos]),
                        )?;
                    } else {
                        self.rules
                            .known_operation_names
                            .insert(name.value.clone(), name.pos);
                    }
                }
                // LoneAnonymousOperation
                if op.name.is_none() && self.rules.operation_count > 1 {
                    self.ctx.report(
                        GqlError::new(
                            "This anonymous operation must be the only defined operation.",
                        )
                        .at([op.pos]),
                    )?;
                }
                // SingleFieldSubscriptions: the schema has no subscription type
                // NoUnusedFragments
                self.rules.operation_defs.push(op);
                // UniqueVariableNames
                let mut seen: IndexMap<&str, Vec<Pos>> = IndexMap::new();
                for v in &op.variable_definitions {
                    seen.entry(v.variable.name.value.as_str())
                        .or_default()
                        .push(v.variable.name.pos);
                }
                for (name, positions) in seen {
                    if positions.len() > 1 {
                        self.ctx.report(
                            GqlError::new(format!(
                                "There can be only one variable named \"${name}\"."
                            ))
                            .at(positions),
                        )?;
                    }
                }
                // NoUndefinedVariables / NoUnusedVariables / VariablesInAllowedPosition
                self.rules.defined_variables.clear();
                self.rules.variable_defs.clear();
                self.rules.var_def_map.clear();
                // UniqueDirectivesPerLocation
                self.unique_directives(&op.directives, None)?;
            }
            Node::Fragment(frag) => {
                // FragmentsOnCompositeTypes
                if let Some(t) = self
                    .ctx
                    .schema
                    .type_from_ast(&TypeNode::Named(frag.type_condition.clone()))
                    && !self.ctx.schema.named(&t).is_some_and(TypeDef::is_composite)
                {
                    self.ctx.report(
                        GqlError::new(format!(
                            "Fragment \"{}\" cannot condition on non composite type \"{}\".",
                            frag.name.value, frag.type_condition.name.value
                        ))
                        .at([frag.type_condition.pos]),
                    )?;
                }
                // UniqueFragmentNames
                if let Some(first) = self.rules.known_fragment_names.get(&frag.name.value) {
                    let first = *first;
                    self.ctx.report(
                        GqlError::new(format!(
                            "There can be only one fragment named \"{}\".",
                            frag.name.value
                        ))
                        .at([first, frag.name.pos]),
                    )?;
                } else {
                    self.rules
                        .known_fragment_names
                        .insert(frag.name.value.clone(), frag.name.pos);
                }
                // NoUnusedFragments
                self.rules.fragment_defs.push(frag);
                // NoFragmentCycles
                let mut path: Vec<&'a FragmentSpread> = Vec::new();
                let mut index: HashMap<String, usize> = HashMap::new();
                self.detect_cycle(frag, &mut path, &mut index)?;
                // UniqueDirectivesPerLocation
                self.unique_directives(&frag.directives, None)?;
            }
            Node::TypeSystem(t) => {
                self.in_sdl = true;
                let key = if t.kind == TypeSystemKind::Schema {
                    None
                } else if is_type_definition(t) {
                    Some(format!(
                        "type:{}",
                        t.name.as_ref().map(|n| n.value.as_str()).unwrap_or("")
                    ))
                } else {
                    Some(format!(
                        "directive:{}",
                        t.name.as_ref().map(|n| n.value.as_str()).unwrap_or("")
                    ))
                };
                match key {
                    None => self.unique_directives_in(&t.directives, true, None)?,
                    Some(k) => self.unique_directives_in(&t.directives, false, Some(k))?,
                }
            }
            Node::VariableDefinition(v) => {
                // VariablesAreInputTypes
                if let Some(t) = self.ctx.schema.type_from_ast(&v.ty)
                    && !self.ctx.schema.is_input_type(&t)
                {
                    self.ctx.report(
                        GqlError::new(format!(
                            "Variable \"${}\" cannot be non-input type \"{}\".",
                            v.variable.name.value,
                            print_type(&v.ty)
                        ))
                        .at([v.ty.pos()]),
                    )?;
                }
                self.rules
                    .defined_variables
                    .insert(v.variable.name.value.clone());
                self.rules.variable_defs.push(v);
                self.rules
                    .var_def_map
                    .insert(v.variable.name.value.clone(), v);
                self.unique_directives(&v.directives, None)?;
            }
            Node::SelectionSet(set) => {
                self.overlapping_fields(set)?;
            }
            Node::Field(field) => {
                self.scalar_leafs(field)?;
                self.fields_on_correct_type(field)?;
                self.unique_directives(&field.directives, None)?;
                self.unique_argument_names(&field.arguments)?;
                if !Self::skipping(self.skips.max_introspection_depth) {
                    self.max_introspection_depth(field, id)?;
                }
                if self.no_introspection
                    && (field.name.value == "__schema" || field.name.value == "__type")
                {
                    let mut e = GqlError::new(
                        "GraphQL introspection is not allowed by Apollo Server, but the query contained __schema or __type. To enable introspection, pass introspection: true to ApolloServer in production",
                    )
                    .at([field.pos]);
                    e.extensions.insert(
                        "validationErrorCode".into(),
                        serde_json::Value::from("INTROSPECTION_DISABLED"),
                    );
                    self.ctx.report(e)?;
                }
            }
            Node::FragmentSpread(spread) => {
                // KnownFragmentNames
                if self.ctx.fragment(&spread.name.value).is_none() {
                    self.ctx.report(
                        GqlError::new(format!("Unknown fragment \"{}\".", spread.name.value))
                            .at([spread.name.pos]),
                    )?;
                }
                // PossibleFragmentSpreads
                let frag_type = self
                    .ctx
                    .fragment(&spread.name.value)
                    .and_then(|f| self.ctx.schema.get(&f.type_condition.name.value))
                    .filter(|t| t.is_composite());
                if let (Some(frag_type), Some(parent)) = (frag_type, self.ti.get_parent_type())
                    && !self.ctx.schema.do_types_overlap(frag_type, parent)
                {
                    self.ctx.report(
                        GqlError::new(format!(
                            "Fragment \"{}\" cannot be spread here as objects of type \"{}\" can never be of type \"{}\".",
                            spread.name.value, parent.name, frag_type.name
                        ))
                        .at([spread.pos]),
                    )?;
                }
                self.unique_directives(&spread.directives, None)?;
            }
            Node::InlineFragment(inline) => {
                // FragmentsOnCompositeTypes
                if let Some(tc) = &inline.type_condition
                    && let Some(t) = self.ctx.schema.type_from_ast(&TypeNode::Named(tc.clone()))
                    && !self.ctx.schema.named(&t).is_some_and(TypeDef::is_composite)
                {
                    self.ctx.report(
                        GqlError::new(format!(
                            "Fragment cannot condition on non composite type \"{}\".",
                            tc.name.value
                        ))
                        .at([tc.pos]),
                    )?;
                }
                // PossibleFragmentSpreads
                let frag_type = self
                    .ti
                    .get_type()
                    .and_then(|t| self.ctx.schema.named(t))
                    .filter(|t| t.is_composite());
                let parent = self.ti.get_parent_type();
                if let (Some(frag_type), Some(parent)) = (frag_type, parent)
                    && !self.ctx.schema.do_types_overlap(frag_type, parent)
                {
                    self.ctx.report(
                        GqlError::new(format!(
                            "Fragment cannot be spread here as objects of type \"{}\" can never be of type \"{}\".",
                            parent.name, frag_type.name
                        ))
                        .at([inline.pos]),
                    )?;
                }
                self.unique_directives(&inline.directives, None)?;
            }
            Node::NamedType(named, sdl) => {
                // KnownTypeNames
                let name = &named.name.value;
                let defined_in_doc = self.ctx.document.definitions.iter().any(|d| {
                    matches!(d, Definition::TypeSystem(t) if is_type_definition(t) && !t.extension && t.name.as_ref().is_some_and(|n| &n.value == name))
                });
                if self.ctx.schema.get(name).is_none() && !defined_in_doc {
                    let standard: Vec<String> = [
                        "String",
                        "Int",
                        "Float",
                        "Boolean",
                        "ID",
                        "__Schema",
                        "__Type",
                        "__Field",
                        "__InputValue",
                        "__EnumValue",
                        "__Directive",
                        "__TypeKind",
                        "__DirectiveLocation",
                    ]
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
                    if sdl && standard.contains(name) {
                        return Ok(());
                    }
                    let mut names: Vec<String> = self.ctx.schema.types.keys().cloned().collect();
                    for d in &self.ctx.document.definitions {
                        if let Definition::TypeSystem(t) = d
                            && is_type_definition(t)
                            && !t.extension
                            && let Some(n) = &t.name
                            && !names.contains(&n.value)
                        {
                            names.push(n.value.clone());
                        }
                    }
                    let options = if sdl {
                        standard.into_iter().chain(names).collect::<Vec<_>>()
                    } else {
                        names
                    };
                    let suggestions = suggestion_list(name, &options);
                    self.ctx.report(
                        GqlError::new(format!(
                            "Unknown type \"{name}\".{}",
                            did_you_mean(None, &suggestions)
                        ))
                        .at([named.pos]),
                    )?;
                }
            }
            Node::Directive(directive, location) => {
                // KnownDirectives
                let name = &directive.name.value;
                let known: Option<Vec<String>> = self
                    .ctx
                    .schema
                    .directive(name)
                    .map(|d| d.locations.clone())
                    .or_else(|| {
                        self.ctx.document.definitions.iter().find_map(|d| match d {
                            Definition::TypeSystem(t)
                                if t.kind == TypeSystemKind::Directive
                                    && !t.extension
                                    && t.name.as_ref().is_some_and(|n| &n.value == name) =>
                            {
                                Some(t.locations.iter().map(|l| l.value.clone()).collect())
                            }
                            _ => None,
                        })
                    });
                match known {
                    None => {
                        self.ctx.report(
                            GqlError::new(format!("Unknown directive \"@{name}\"."))
                                .at([directive.pos]),
                        )?;
                    }
                    Some(locations) => {
                        if let Some(loc) = location
                            && !locations.iter().any(|l| l == loc)
                        {
                            self.ctx.report(
                                GqlError::new(format!(
                                    "Directive \"@{name}\" may not be used on {loc}."
                                ))
                                .at([directive.pos]),
                            )?;
                        }
                    }
                }
                // KnownArgumentNames (directives part; skips the arguments)
                if !Self::skipping(self.skips.known_argument_names) {
                    let known_args: Option<Vec<String>> = self
                        .ctx
                        .schema
                        .directive(name)
                        .map(|d| d.args.iter().map(|a| a.name.clone()).collect())
                        .or_else(|| {
                            self.ctx.document.definitions.iter().find_map(|d| match d {
                                Definition::TypeSystem(t)
                                    if t.kind == TypeSystemKind::Directive
                                        && t.name.as_ref().is_some_and(|n| &n.value == name) =>
                                {
                                    Some(
                                        t.input_fields
                                            .iter()
                                            .map(|a| a.name.value.clone())
                                            .collect(),
                                    )
                                }
                                _ => None,
                            })
                        });
                    if let Some(known_args) = known_args {
                        for arg in &directive.arguments {
                            if !known_args.contains(&arg.name.value) {
                                let suggestions = suggestion_list(&arg.name.value, &known_args);
                                self.ctx.report(
                                    GqlError::new(format!(
                                        "Unknown argument \"{}\" on directive \"@{name}\".{}",
                                        arg.name.value,
                                        did_you_mean(None, &suggestions)
                                    ))
                                    .at([arg.pos]),
                                )?;
                            }
                        }
                    }
                    self.skips.known_argument_names = Some(id);
                }
                // UniqueArgumentNames
                self.unique_argument_names(&directive.arguments)?;
            }
            Node::Argument(arg) => {
                // KnownArgumentNames
                if !Self::skipping(self.skips.known_argument_names) {
                    let field_def = self.ti.get_field_def();
                    let parent = self.ti.get_parent_type();
                    if self.ti.argument.is_none()
                        && let (Some(field_def), Some(parent)) = (field_def, parent)
                    {
                        let names: Vec<&String> = field_def.args.iter().map(|a| &a.name).collect();
                        let suggestions = suggestion_list(&arg.name.value, &names);
                        self.ctx.report(
                            GqlError::new(format!(
                                "Unknown argument \"{}\" on field \"{}.{}\".{}",
                                arg.name.value,
                                parent.name,
                                field_def.name,
                                did_you_mean(None, &suggestions)
                            ))
                            .at([arg.pos]),
                        )?;
                    }
                }
            }
            Node::Value(value) => {
                if !Self::skipping(self.skips.values_of_correct_type) {
                    self.values_of_correct_type(value, id)?;
                }
                if let Value::Object(..) = value {
                    let prev = std::mem::take(&mut self.rules.known_names);
                    self.rules.known_names_stack.push(prev);
                }
            }
            Node::ObjectField(field) => {
                if !Self::skipping(self.skips.values_of_correct_type) {
                    let parent = self
                        .ti
                        .get_parent_input_type()
                        .and_then(|t| self.ctx.schema.named(t));
                    if self.ti.get_input_type().is_none()
                        && let Some(parent) = parent.filter(|p| p.kind == TypeKind::InputObject)
                    {
                        let names: Vec<&String> = parent.input_fields.keys().collect();
                        let suggestions = suggestion_list(&field.name.value, &names);
                        self.ctx.report(
                            GqlError::new(format!(
                                "Field \"{}\" is not defined by type \"{}\".{}",
                                field.name.value,
                                parent.name,
                                did_you_mean(None, &suggestions)
                            ))
                            .at([field.pos]),
                        )?;
                    }
                }
                // UniqueInputFieldNames
                if let Some(first) = self.rules.known_names.get(&field.name.value) {
                    let first = *first;
                    self.ctx.report(
                        GqlError::new(format!(
                            "There can be only one input field named \"{}\".",
                            field.name.value
                        ))
                        .at([first, field.name.pos]),
                    )?;
                } else {
                    self.rules
                        .known_names
                        .insert(field.name.value.clone(), field.name.pos);
                }
            }
            Node::FieldDefinition(f) => self.unique_directives(&f.directives, None)?,
            Node::InputValueDefinition(v) => self.unique_directives(&v.directives, None)?,
            Node::EnumValueDefinition(v) => self.unique_directives(&v.directives, None)?,
        }
        Ok(())
    }

    fn leave(&mut self, node: Node<'a>) -> VResult {
        let id = node.id();
        match node {
            Node::Document(_) => {
                // NoUnusedFragments
                let sets: Vec<&'a SelectionSet> = self
                    .rules
                    .operation_defs
                    .iter()
                    .map(|o| &o.selection_set)
                    .collect();
                let used: HashSet<String> = self
                    .ctx
                    .recursively_referenced_fragments(&sets)?
                    .iter()
                    .map(|f| f.name.value.clone())
                    .collect();
                for frag in self.rules.fragment_defs.clone() {
                    if !used.contains(&frag.name.value) {
                        self.ctx.report(
                            GqlError::new(format!(
                                "Fragment \"{}\" is never used.",
                                frag.name.value
                            ))
                            .at([frag.pos]),
                        )?;
                    }
                }
            }
            Node::Operation(op) => {
                // NoUndefinedVariables
                let usages = self.ctx.recursive_variable_usages(op)?;
                for u in &usages {
                    let name = &u.node.name.value;
                    if !self.rules.defined_variables.contains(name) {
                        let message = match &op.name {
                            Some(n) => format!(
                                "Variable \"${name}\" is not defined by operation \"{}\".",
                                n.value
                            ),
                            None => format!("Variable \"${name}\" is not defined."),
                        };
                        self.ctx
                            .report(GqlError::new(message).at([u.node.pos, op.pos]))?;
                    }
                }
                // NoUnusedVariables
                let usages = self.ctx.recursive_variable_usages(op)?;
                let used: HashSet<&str> =
                    usages.iter().map(|u| u.node.name.value.as_str()).collect();
                for def in self.rules.variable_defs.clone() {
                    let name = &def.variable.name.value;
                    if !used.contains(name.as_str()) {
                        let message = match &op.name {
                            Some(n) => format!(
                                "Variable \"${name}\" is never used in operation \"{}\".",
                                n.value
                            ),
                            None => format!("Variable \"${name}\" is never used."),
                        };
                        self.ctx.report(GqlError::new(message).at([def.pos]))?;
                    }
                }
                // VariablesInAllowedPosition
                let usages = self.ctx.recursive_variable_usages(op)?;
                for u in &usages {
                    let name = &u.node.name.value;
                    let (Some(def), Some(ty)) = (self.rules.var_def_map.get(name).copied(), &u.ty)
                    else {
                        continue;
                    };
                    let Some(var_type) = self.ctx.schema.type_from_ast(&def.ty) else {
                        continue;
                    };
                    if !self.allowed_variable_usage(
                        &var_type,
                        def.default_value.as_ref(),
                        ty,
                        u.default_value.as_ref(),
                    ) {
                        self.ctx.report(
                            GqlError::new(format!(
                                "Variable \"${name}\" of type \"{var_type}\" used in position expecting type \"{ty}\"."
                            ))
                            .at([def.pos, u.node.pos]),
                        )?;
                    }
                    if let Some(parent) = u
                        .parent_type
                        .as_ref()
                        .and_then(|t| self.ctx.schema.named(t))
                        && parent.kind == TypeKind::InputObject
                        && parent.is_one_of
                        && !var_type.is_non_null()
                    {
                        self.ctx.report(
                            GqlError::new(format!(
                                "Variable \"${name}\" is of type \"{var_type}\" but must be non-nullable to be used for OneOf Input Object \"{}\".",
                                parent.name
                            ))
                            .at([def.pos, u.node.pos]),
                        )?;
                    }
                }
            }
            Node::Field(field) => {
                // ProvidedRequiredArguments
                if let Some(def) = self.ti.get_field_def() {
                    let provided: HashSet<&str> = field
                        .arguments
                        .iter()
                        .map(|a| a.name.value.as_str())
                        .collect();
                    for arg in &def.args {
                        if !provided.contains(arg.name.as_str())
                            && arg.ty.is_non_null()
                            && arg.default_value.is_none()
                        {
                            self.ctx.report(
                                GqlError::new(format!(
                                    "Field \"{}\" argument \"{}\" of type \"{}\" is required, but it was not provided.",
                                    def.name, arg.name, arg.ty
                                ))
                                .at([field.pos]),
                            )?;
                        }
                    }
                }
                if self.skips.max_introspection_depth == Some(id) {
                    self.skips.max_introspection_depth = None;
                }
            }
            Node::Directive(directive, _) => {
                if self.skips.known_argument_names == Some(id) {
                    self.skips.known_argument_names = None;
                }
                // ProvidedRequiredArguments (directives)
                let name = &directive.name.value;
                if let Some(def) = self.ctx.schema.directive(name) {
                    let provided: HashSet<&str> = directive
                        .arguments
                        .iter()
                        .map(|a| a.name.value.as_str())
                        .collect();
                    for arg in def
                        .args
                        .iter()
                        .filter(|a| a.ty.is_non_null() && a.default_value.is_none())
                    {
                        if !provided.contains(arg.name.as_str()) {
                            self.ctx.report(
                                GqlError::new(format!(
                                    "Directive \"@{name}\" argument \"{}\" of type \"{}\" is required, but it was not provided.",
                                    arg.name, arg.ty
                                ))
                                .at([directive.pos]),
                            )?;
                        }
                    }
                }
            }
            Node::Value(value) => {
                if self.skips.values_of_correct_type == Some(id) {
                    self.skips.values_of_correct_type = None;
                }
                if let Value::Object(..) = value {
                    self.rules.known_names = self.rules.known_names_stack.pop().unwrap_or_default();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn unique_directives(&mut self, directives: &'a [Directive], _key: Option<String>) -> VResult {
        let mut seen: HashMap<String, Pos> = HashMap::new();
        self.check_unique_directives(directives, &mut seen)
    }

    fn unique_directives_in(
        &mut self,
        directives: &'a [Directive],
        schema: bool,
        key: Option<String>,
    ) -> VResult {
        let mut seen = if schema {
            std::mem::take(&mut self.rules.schema_directives)
        } else {
            self.rules
                .type_directives
                .remove(key.as_deref().unwrap_or(""))
                .unwrap_or_default()
        };
        let result = self.check_unique_directives(directives, &mut seen);
        if schema {
            self.rules.schema_directives = seen;
        } else {
            self.rules
                .type_directives
                .insert(key.unwrap_or_default(), seen);
        }
        result
    }

    fn check_unique_directives(
        &mut self,
        directives: &'a [Directive],
        seen: &mut HashMap<String, Pos>,
    ) -> VResult {
        for d in directives {
            let name = &d.name.value;
            let unique = match self.ctx.schema.directive(name) {
                Some(def) => !def.is_repeatable,
                None => self.ctx.document.definitions.iter().any(|x| {
                    matches!(x, Definition::TypeSystem(t) if t.kind == TypeSystemKind::Directive && !t.repeatable && t.name.as_ref().is_some_and(|n| &n.value == name))
                }),
            };
            if !unique {
                continue;
            }
            if let Some(first) = seen.get(name) {
                let first = *first;
                self.ctx.report(
                    GqlError::new(format!(
                        "The directive \"@{name}\" can only be used once at this location."
                    ))
                    .at([first, d.pos]),
                )?;
            } else {
                seen.insert(name.clone(), d.pos);
            }
        }
        Ok(())
    }

    fn unique_argument_names(&mut self, args: &'a [Argument]) -> VResult {
        let mut seen: IndexMap<&str, Vec<Pos>> = IndexMap::new();
        for a in args {
            seen.entry(a.name.value.as_str())
                .or_default()
                .push(a.name.pos);
        }
        for (name, positions) in seen {
            if positions.len() > 1 {
                self.ctx.report(
                    GqlError::new(format!("There can be only one argument named \"{name}\"."))
                        .at(positions),
                )?;
            }
        }
        Ok(())
    }

    fn scalar_leafs(&mut self, field: &'a Field) -> VResult {
        let Some(ty) = self.ti.get_type().cloned() else {
            return Ok(());
        };
        let name = &field.name.value;
        let is_leaf = self.ctx.schema.named(&ty).is_some_and(TypeDef::is_leaf);
        if is_leaf {
            if let Some(set) = &field.selection_set {
                self.ctx.report(
                    GqlError::new(format!("Field \"{name}\" must not have a selection since type \"{ty}\" has no subfields.")).at([set.pos]),
                )?;
            }
        } else if field.selection_set.is_none() {
            self.ctx.report(
                GqlError::new(format!(
                    "Field \"{name}\" of type \"{ty}\" must have a selection of subfields. Did you mean \"{name} {{ ... }}\"?"
                ))
                .at([field.pos]),
            )?;
        } else if field
            .selection_set
            .as_ref()
            .is_some_and(|s| s.selections.is_empty())
        {
            self.ctx.report(
                GqlError::new(format!(
                    "Field \"{name}\" of type \"{ty}\" must have at least one field selected."
                ))
                .at([field.pos]),
            )?;
        }
        Ok(())
    }

    fn fields_on_correct_type(&mut self, field: &'a Field) -> VResult {
        let Some(parent) = self.ti.get_parent_type() else {
            return Ok(());
        };
        if self.ti.get_field_def().is_some() {
            return Ok(());
        }
        let name = &field.name.value;
        let schema = self.ctx.schema;
        // getSuggestedTypeNames (abstract types only)
        let mut suggestion = String::new();
        if parent.is_abstract() {
            let mut suggested: Vec<&TypeDef> = Vec::new();
            let mut usage: HashMap<String, usize> = HashMap::new();
            for possible in schema.possible_types(parent) {
                if !possible.fields.contains_key(name) {
                    continue;
                }
                suggested.push(possible);
                usage.insert(possible.name.clone(), 1);
                for iface in &possible.interfaces {
                    if let Some(i) = schema.get(iface)
                        && i.fields.contains_key(name)
                    {
                        if !suggested.iter().any(|s| s.name == i.name) {
                            suggested.push(i);
                        }
                        *usage.entry(i.name.clone()).or_insert(0) += 1;
                    }
                }
            }
            suggested.sort_by(|a, b| {
                usage[&b.name].cmp(&usage[&a.name]).then_with(|| {
                    if a.kind == TypeKind::Interface && schema.is_sub_type(a, b) {
                        std::cmp::Ordering::Less
                    } else if b.kind == TypeKind::Interface && schema.is_sub_type(b, a) {
                        std::cmp::Ordering::Greater
                    } else {
                        natural_compare(&a.name, &b.name)
                    }
                })
            });
            let names: Vec<String> = suggested.iter().map(|t| t.name.clone()).collect();
            suggestion = did_you_mean(Some("to use an inline fragment on"), &names);
        }
        if suggestion.is_empty() && matches!(parent.kind, TypeKind::Object | TypeKind::Interface) {
            let names: Vec<&String> = parent.fields.keys().collect();
            suggestion = did_you_mean(None, &suggestion_list(name, &names));
        }
        self.ctx.report(
            GqlError::new(format!(
                "Cannot query field \"{name}\" on type \"{}\".{suggestion}",
                parent.name
            ))
            .at([field.pos]),
        )
    }

    fn detect_cycle(
        &mut self,
        fragment: &'a FragmentDefinition,
        path: &mut Vec<&'a FragmentSpread>,
        index: &mut HashMap<String, usize>,
    ) -> VResult {
        let name = fragment.name.value.clone();
        if self.rules.visited_frags.contains(&name) {
            return Ok(());
        }
        self.rules.visited_frags.insert(name.clone());
        let spreads = self.ctx.fragment_spreads(&fragment.selection_set);
        if spreads.is_empty() {
            return Ok(());
        }
        index.insert(name.clone(), path.len());
        for spread in spreads {
            let spread_name = spread.name.value.clone();
            let cycle_index = index.get(&spread_name).copied();
            path.push(spread);
            match cycle_index {
                None => {
                    if let Some(f) = self.ctx.fragment(&spread_name) {
                        self.detect_cycle(f, path, index)?;
                    }
                }
                Some(ci) => {
                    let cycle: Vec<&FragmentSpread> = path[ci..].to_vec();
                    let via: Vec<String> = cycle[..cycle.len() - 1]
                        .iter()
                        .map(|s| format!("\"{}\"", s.name.value))
                        .collect();
                    let via = via.join(", ");
                    let message = if via.is_empty() {
                        format!("Cannot spread fragment \"{spread_name}\" within itself.")
                    } else {
                        format!("Cannot spread fragment \"{spread_name}\" within itself via {via}.")
                    };
                    self.ctx
                        .report(GqlError::new(message).at(cycle.iter().map(|s| s.pos)))?;
                }
            }
            path.pop();
        }
        index.remove(&name);
        Ok(())
    }

    fn allowed_variable_usage(
        &self,
        var_type: &TypeRef,
        var_default: Option<&Value>,
        location: &TypeRef,
        location_default: Option<&JsValue>,
    ) -> bool {
        let schema = self.ctx.schema;
        if let TypeRef::NonNull(inner) = location
            && !var_type.is_non_null()
        {
            let has_non_null_default = var_default.is_some_and(|v| !matches!(v, Value::Null(_)));
            let has_location_default = location_default.is_some();
            if !has_non_null_default && !has_location_default {
                return false;
            }
            return schema.is_type_sub_type_of(var_type, inner);
        }
        schema.is_type_sub_type_of(var_type, location)
    }

    fn values_of_correct_type(&mut self, value: &'a Value, id: usize) -> VResult {
        let schema = self.ctx.schema;
        match value {
            Value::List(..) => {
                let parent = self
                    .ti
                    .get_parent_input_type()
                    .map(|t| t.nullable().clone());
                if !parent.as_ref().is_some_and(TypeRef::is_list) {
                    self.is_valid_value_node(value)?;
                    self.skips.values_of_correct_type = Some(id);
                }
            }
            Value::Object(fields, pos) => {
                let named = self.ti.get_input_type().and_then(|t| schema.named(t));
                let Some(ty) = named.filter(|t| t.kind == TypeKind::InputObject) else {
                    self.is_valid_value_node(value)?;
                    self.skips.values_of_correct_type = Some(id);
                    return Ok(());
                };
                let mut by_name: IndexMap<&str, &ObjectField> = IndexMap::new();
                for f in fields {
                    by_name.insert(f.name.value.as_str(), f);
                }
                for def in ty.input_fields.values() {
                    if !by_name.contains_key(def.name.as_str())
                        && def.ty.is_non_null()
                        && def.default_value.is_none()
                    {
                        self.ctx.report(
                            GqlError::new(format!(
                                "Field \"{}.{}\" of required type \"{}\" was not provided.",
                                ty.name, def.name, def.ty
                            ))
                            .at([*pos]),
                        )?;
                    }
                }
                if ty.is_one_of {
                    if by_name.len() != 1 {
                        self.ctx.report(
                            GqlError::new(format!(
                                "OneOf Input Object \"{}\" must specify exactly one key.",
                                ty.name
                            ))
                            .at([*pos]),
                        )?;
                    } else if let Some((key, f)) = by_name.iter().next()
                        && matches!(f.value, Value::Null(_))
                    {
                        self.ctx.report(
                            GqlError::new(format!("Field \"{}.{key}\" must be non-null.", ty.name))
                                .at([*pos]),
                        )?;
                    }
                }
            }
            Value::Null(pos) => {
                if let Some(ty) = self.ti.get_input_type()
                    && ty.is_non_null()
                {
                    let ty = ty.clone();
                    self.ctx.report(
                        GqlError::new(format!("Expected value of type \"{ty}\", found null."))
                            .at([*pos]),
                    )?;
                }
            }
            Value::Variable(_) => {}
            _ => self.is_valid_value_node(value)?,
        }
        Ok(())
    }

    fn is_valid_value_node(&mut self, node: &'a Value) -> VResult {
        let Some(location) = self.ti.get_input_type().cloned() else {
            return Ok(());
        };
        let schema = self.ctx.schema;
        let Some(ty) = schema.named(&location) else {
            return Ok(());
        };
        if !ty.is_leaf() {
            return self.ctx.report(
                GqlError::new(format!(
                    "Expected value of type \"{location}\", found {}.",
                    print_value(node)
                ))
                .at([node.pos()]),
            );
        }
        let result = if ty.kind == TypeKind::Enum {
            match node {
                Value::Enum(v, _) if ty.enum_values.iter().any(|e| &e.name == v) => {
                    Ok(JsValue::String(v.clone()))
                }
                Value::Enum(v, _) => {
                    let names: Vec<&String> = ty.enum_values.iter().map(|e| &e.name).collect();
                    Err(format!(
                        "Value \"{v}\" does not exist in \"{}\" enum.{}",
                        ty.name,
                        did_you_mean(None, &suggestion_list(v, &names))
                    ))
                }
                other => Err(format!(
                    "Enum \"{}\" cannot represent non-enum value: {}.",
                    ty.name,
                    print_value(other)
                )),
            }
        } else {
            parse_literal(ty, node, None)
        };
        match result {
            Ok(JsValue::Undefined) => self.ctx.report(
                GqlError::new(format!(
                    "Expected value of type \"{location}\", found {}.",
                    print_value(node)
                ))
                .at([node.pos()]),
            ),
            Ok(_) => Ok(()),
            Err(message) => self.ctx.report(GqlError::new(message).at([node.pos()])),
        }
    }

    fn max_introspection_depth(&mut self, field: &'a Field, id: usize) -> VResult {
        if field.name.value != "__schema" && field.name.value != "__type" {
            return Ok(());
        }
        let mut visited: HashMap<String, usize> = HashMap::new();
        if self.check_depth(DepthNode::Field(field), &mut visited, 0) {
            self.ctx
                .report(GqlError::new("Maximum introspection depth exceeded").at([field.pos]))?;
            self.skips.max_introspection_depth = Some(id);
        }
        Ok(())
    }

    fn check_depth(
        &mut self,
        node: DepthNode<'a>,
        visited: &mut HashMap<String, usize>,
        mut depth: usize,
    ) -> bool {
        let selection_set: Option<&'a SelectionSet> = match node {
            DepthNode::Spread(name) => {
                if let Some(&exceeded) = self.rules.exceeded_fragments.get(name)
                    && exceeded <= depth
                {
                    return true;
                }
                let v = visited.get(name).copied();
                let c = self.rules.checked_fragments.get(name).copied();
                if v.is_some_and(|v| v >= depth) || c.is_some_and(|c| c >= depth) {
                    return false;
                }
                let Some(fragment) = self.ctx.fragment(name) else {
                    return false;
                };
                visited.insert(name.to_owned(), depth);
                if self.check_depth(DepthNode::Fragment(fragment), visited, depth) {
                    self.rules.exceeded_fragments.insert(name.to_owned(), depth);
                    return true;
                }
                self.rules.checked_fragments.insert(name.to_owned(), depth);
                return false;
            }
            DepthNode::Field(f) => {
                if matches!(
                    f.name.value.as_str(),
                    "fields" | "interfaces" | "possibleTypes" | "inputFields"
                ) {
                    depth += 1;
                    if depth >= MAX_LISTS_DEPTH {
                        return true;
                    }
                }
                f.selection_set.as_ref()
            }
            DepthNode::Inline(i) => Some(&i.selection_set),
            DepthNode::Fragment(f) => Some(&f.selection_set),
        };
        if let Some(set) = selection_set {
            for sel in &set.selections {
                let child = match sel {
                    Selection::Field(f) => DepthNode::Field(f),
                    Selection::InlineFragment(i) => DepthNode::Inline(i),
                    Selection::FragmentSpread(s) => DepthNode::Spread(&s.name.value),
                };
                if self.check_depth(child, visited, depth) {
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Clone, Copy)]
enum DepthNode<'a> {
    Field(&'a Field),
    Inline(&'a InlineFragment),
    Fragment(&'a FragmentDefinition),
    Spread(&'a str),
}

// ------------------------------------------------------- OverlappingFields

#[derive(Clone)]
struct FieldDetail<'a> {
    parent_type: Option<String>,
    node: &'a Field,
    definition: Option<FieldDef>,
    is_simple_leaf: bool,
}

#[derive(Clone, Default)]
struct Collected<'a> {
    grouped: IndexMap<String, Vec<FieldDetail<'a>>>,
    fragment_names: Vec<String>,
}

struct Conflict<'a> {
    response_name: String,
    reason: String,
    fields1: Vec<Pos>,
    fields2: Vec<Pos>,
    _marker: std::marker::PhantomData<&'a ()>,
}

#[derive(Default)]
struct OverlapState<'a> {
    budget: i64,
    compared_fragment_pairs: HashMap<(String, String), bool>,
    cache: HashMap<(Option<String>, usize), std::rc::Rc<Collected<'a>>>,
    compared_fragments: HashMap<usize, HashMap<String, bool>>,
}

fn maybe_abbreviate(text: &str) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > MAX_CONFLICT_DETAIL_LENGTH {
        format!(
            "{}...",
            String::from_utf16_lossy(&units[..MAX_CONFLICT_DETAIL_LENGTH])
        )
    } else {
        text.to_owned()
    }
}

/// `stringifyValue`: a canonical form of an argument value.
fn stringify_value(v: &Value) -> String {
    match v {
        Value::Variable(var) => format!(
            "[\"Variable\",{}]",
            super::jsutil::json_string(&var.name.value)
        ),
        Value::Object(fields, _) => {
            let mut sorted: Vec<&ObjectField> = fields.iter().collect();
            sorted.sort_by(|a, b| a.name.value.encode_utf16().cmp(b.name.value.encode_utf16()));
            format!(
                "[\"ObjectValue\",[{}]]",
                sorted
                    .iter()
                    .map(|f| format!(
                        "[{},{}]",
                        super::jsutil::json_string(&f.name.value),
                        stringify_value(&f.value)
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        Value::List(items, _) => format!(
            "[\"ListValue\",[{}]]",
            items
                .iter()
                .map(stringify_value)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::String { value, block, .. } => format!(
            "[\"StringValue\",{},{}]",
            super::jsutil::json_string(value),
            block
        ),
        Value::Int(s, _) => format!("[\"IntValue\",{}]", super::jsutil::json_string(s)),
        Value::Float(s, _) => format!("[\"FloatValue\",{}]", super::jsutil::json_string(s)),
        Value::Enum(s, _) => format!("[\"EnumValue\",{}]", super::jsutil::json_string(s)),
        Value::Boolean(b, _) => format!("[\"BooleanValue\",{b}]"),
        Value::Null(_) => "[\"NullValue\",null]".into(),
    }
}

impl<'a, 's> Validator<'a, 's> {
    fn spend(&mut self, cost: i64) -> VResult {
        self.rules.overlap.budget -= cost;
        if self.rules.overlap.budget < 0 {
            return Err(Abort);
        }
        Ok(())
    }

    fn overlapping_fields(&mut self, set: &'a SelectionSet) -> VResult {
        // the selection set of an inline fragment is checked with its parent
        if std::mem::take(&mut self.current_parent_is_inline) {
            return Ok(());
        }
        if set.selections.len() <= 1
            && !matches!(set.selections.first(), Some(Selection::InlineFragment(_)))
        {
            return Ok(());
        }
        let parent = self.ti.get_parent_type().map(|t| t.name.clone());
        let conflicts = self.find_conflicts_within(parent, set)?;
        for c in conflicts {
            let mut positions = c.fields1;
            positions.extend(c.fields2);
            self.ctx.report(
                GqlError::new(format!(
                    "Fields \"{}\" conflict because {}. Use different aliases on the fields to fetch both if this was intentional.",
                    maybe_abbreviate(&c.response_name),
                    c.reason
                ))
                .at(positions),
            )?;
        }
        Ok(())
    }

    fn collect_fields(
        &mut self,
        parent: Option<String>,
        set: &'a SelectionSet,
    ) -> std::rc::Rc<Collected<'a>> {
        let key = (parent.clone(), set as *const _ as usize);
        if let Some(c) = self.rules.overlap.cache.get(&key) {
            return c.clone();
        }
        let mut collected = Collected::default();
        let mut names: IndexSet<String> = IndexSet::new();
        self.collect_fields_impl(parent, set, &mut collected.grouped, &mut names);
        collected.fragment_names = names.into_iter().collect();
        let rc = std::rc::Rc::new(collected);
        self.rules.overlap.cache.insert(key, rc.clone());
        rc
    }

    fn collect_fields_impl(
        &self,
        parent: Option<String>,
        set: &'a SelectionSet,
        grouped: &mut IndexMap<String, Vec<FieldDetail<'a>>>,
        names: &mut IndexSet<String>,
    ) {
        let schema = self.ctx.schema;
        for sel in &set.selections {
            match sel {
                Selection::Field(f) => {
                    let def = parent.as_deref().and_then(|p| {
                        let t = schema.get(p)?;
                        matches!(t.kind, TypeKind::Object | TypeKind::Interface)
                            .then(|| t.fields.get(&f.name.value).cloned())?
                    });
                    grouped
                        .entry(f.response_key().to_owned())
                        .or_default()
                        .push(FieldDetail {
                            parent_type: parent.clone(),
                            node: f,
                            definition: def,
                            is_simple_leaf: f.arguments.is_empty() && f.selection_set.is_none(),
                        });
                }
                Selection::FragmentSpread(s) => {
                    names.insert(s.name.value.clone());
                }
                Selection::InlineFragment(i) => {
                    let t = match &i.type_condition {
                        Some(tc) => schema.get(&tc.name.value).map(|t| t.name.clone()),
                        None => parent.clone(),
                    };
                    self.collect_fields_impl(t, &i.selection_set, grouped, names);
                }
            }
        }
    }

    fn collect_fragment_fields(
        &mut self,
        fragment: &'a FragmentDefinition,
    ) -> std::rc::Rc<Collected<'a>> {
        let t = self
            .ctx
            .schema
            .get(&fragment.type_condition.name.value)
            .map(|t| t.name.clone());
        self.collect_fields(t, &fragment.selection_set)
    }

    fn find_conflicts_within(
        &mut self,
        parent: Option<String>,
        set: &'a SelectionSet,
    ) -> Result<Vec<Conflict<'a>>, Abort> {
        let mut conflicts = Vec::new();
        let collected = self.collect_fields(parent, set);
        self.collect_conflicts_within(&mut conflicts, &collected)?;
        let n = collected.fragment_names.len();
        if n != 0 && (!collected.grouped.is_empty() || n > 1) {
            for i in 0..n {
                self.conflicts_between_fields_and_fragment(
                    &mut conflicts,
                    false,
                    &collected,
                    &collected.fragment_names[i].clone(),
                )?;
                for j in i + 1..n {
                    let (a, b) = (
                        collected.fragment_names[i].clone(),
                        collected.fragment_names[j].clone(),
                    );
                    self.conflicts_between_fragments(&mut conflicts, false, &a, &b)?;
                }
            }
        }
        Ok(conflicts)
    }

    fn conflicts_between_fields_and_fragment(
        &mut self,
        conflicts: &mut Vec<Conflict<'a>>,
        exclusive: bool,
        collected: &std::rc::Rc<Collected<'a>>,
        fragment_name: &str,
    ) -> VResult {
        self.spend(1)?;
        if collected.grouped.is_empty() {
            return Ok(());
        }
        let key = std::rc::Rc::as_ptr(collected) as usize;
        let compared = self
            .rules
            .overlap
            .compared_fragments
            .entry(key)
            .or_default();
        match compared.get(fragment_name) {
            Some(false) => return Ok(()),
            Some(true) if exclusive => return Ok(()),
            _ => {}
        }
        compared.insert(fragment_name.to_owned(), exclusive);
        let Some(fragment) = self.ctx.fragment(fragment_name) else {
            return Ok(());
        };
        let collected2 = self.collect_fragment_fields(fragment);
        if std::rc::Rc::ptr_eq(collected, &collected2) {
            return Ok(());
        }
        self.collect_conflicts_between(conflicts, exclusive, collected, &collected2)?;
        for name in collected2.fragment_names.clone() {
            self.conflicts_between_fields_and_fragment(conflicts, exclusive, collected, &name)?;
        }
        Ok(())
    }

    fn conflicts_between_fragments(
        &mut self,
        conflicts: &mut Vec<Conflict<'a>>,
        exclusive: bool,
        a: &str,
        b: &str,
    ) -> VResult {
        self.spend(2)?;
        if a == b {
            return Ok(());
        }
        let has = |pairs: &HashMap<(String, String), bool>, x: &str, y: &str| {
            pairs
                .get(&(x.to_owned(), y.to_owned()))
                .is_some_and(|stored| exclusive || *stored == exclusive)
        };
        let pairs = &self.rules.overlap.compared_fragment_pairs;
        if has(pairs, a, b) || has(pairs, b, a) {
            return Ok(());
        }
        self.rules
            .overlap
            .compared_fragment_pairs
            .insert((a.to_owned(), b.to_owned()), exclusive);
        let (Some(f1), Some(f2)) = (self.ctx.fragment(a), self.ctx.fragment(b)) else {
            return Ok(());
        };
        let c1 = self.collect_fragment_fields(f1);
        let c2 = self.collect_fragment_fields(f2);
        self.collect_conflicts_between(conflicts, exclusive, &c1, &c2)?;
        for name2 in c2.fragment_names.clone() {
            self.conflicts_between_fragments(conflicts, exclusive, a, &name2)?;
        }
        for name1 in c1.fragment_names.clone() {
            self.conflicts_between_fragments(conflicts, exclusive, &name1, b)?;
        }
        Ok(())
    }

    fn find_conflicts_between_sub_selection_sets(
        &mut self,
        exclusive: bool,
        parent1: Option<String>,
        set1: &'a SelectionSet,
        parent2: Option<String>,
        set2: &'a SelectionSet,
    ) -> Result<Vec<Conflict<'a>>, Abort> {
        let mut conflicts = Vec::new();
        let c1 = self.collect_fields(parent1, set1);
        let c2 = self.collect_fields(parent2, set2);
        self.collect_conflicts_between(&mut conflicts, exclusive, &c1, &c2)?;
        for name in c2.fragment_names.clone() {
            self.conflicts_between_fields_and_fragment(&mut conflicts, exclusive, &c1, &name)?;
        }
        for name in c1.fragment_names.clone() {
            self.conflicts_between_fields_and_fragment(&mut conflicts, exclusive, &c2, &name)?;
        }
        for n1 in c1.fragment_names.clone() {
            for n2 in c2.fragment_names.clone() {
                self.conflicts_between_fragments(&mut conflicts, exclusive, &n1, &n2)?;
            }
        }
        Ok(conflicts)
    }

    fn collect_conflicts_within(
        &mut self,
        conflicts: &mut Vec<Conflict<'a>>,
        collected: &Collected<'a>,
    ) -> VResult {
        for (response_name, fields) in &collected.grouped {
            if fields.len() > 1 {
                for i in 0..fields.len() {
                    for j in i + 1..fields.len() {
                        if let Some(c) =
                            self.find_conflict(false, response_name, &fields[i], &fields[j])?
                        {
                            conflicts.push(c);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn collect_conflicts_between(
        &mut self,
        conflicts: &mut Vec<Conflict<'a>>,
        exclusive: bool,
        c1: &Collected<'a>,
        c2: &Collected<'a>,
    ) -> VResult {
        if c1.grouped.is_empty() || c2.grouped.is_empty() {
            return Ok(());
        }
        for (response_name, fields1) in &c1.grouped {
            self.spend(1)?;
            if let Some(fields2) = c2.grouped.get(response_name) {
                for f1 in fields1 {
                    for f2 in fields2 {
                        if let Some(c) = self.find_conflict(exclusive, response_name, f1, f2)? {
                            conflicts.push(c);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn find_conflict(
        &mut self,
        parent_exclusive: bool,
        response_name: &str,
        f1: &FieldDetail<'a>,
        f2: &FieldDetail<'a>,
    ) -> Result<Option<Conflict<'a>>, Abort> {
        let schema = self.ctx.schema;
        let is_object = |t: &Option<String>| {
            t.as_deref()
                .and_then(|n| schema.get(n))
                .is_some_and(|t| t.kind == TypeKind::Object)
        };
        let exclusive = parent_exclusive
            || (f1.parent_type != f2.parent_type
                && is_object(&f1.parent_type)
                && is_object(&f2.parent_type));
        self.spend(2)?;
        let type1 = f1.definition.as_ref().map(|d| d.ty.clone());
        let type2 = f2.definition.as_ref().map(|d| d.ty.clone());
        // `def1?.type === def2?.type`: named types are shared objects, wrapped
        // types are one object per field definition
        let same_def = match (&f1.definition, &f2.definition) {
            (Some(a), Some(b)) => match (&a.ty, &b.ty) {
                (TypeRef::Named(x), TypeRef::Named(y)) => x == y,
                _ => f1.parent_type == f2.parent_type && a.name == b.name,
            },
            (None, None) => true,
            _ => false,
        };
        if f1.is_simple_leaf
            && f2.is_simple_leaf
            && same_def
            && f1.node.name.value == f2.node.name.value
        {
            return Ok(None);
        }
        if !exclusive {
            let (n1, n2) = (&f1.node.name.value, &f2.node.name.value);
            let reason = if n1 != n2 {
                Some(format!(
                    "\"{}\" and \"{}\" are different fields",
                    maybe_abbreviate(n1),
                    maybe_abbreviate(n2)
                ))
            } else if self.same_arguments(&f1.node.arguments, &f2.node.arguments)? {
                None
            } else {
                Some("they have differing arguments".to_owned())
            };
            if let Some(reason) = reason {
                return Ok(Some(Conflict {
                    response_name: response_name.to_owned(),
                    reason,
                    fields1: vec![f1.node.pos],
                    fields2: vec![f2.node.pos],
                    _marker: std::marker::PhantomData,
                }));
            }
        }
        if let (Some(t1), Some(t2)) = (&type1, &type2)
            && self.do_types_conflict(t1, t2)?
        {
            return Ok(Some(Conflict {
                response_name: response_name.to_owned(),
                reason: format!("they return conflicting types \"{t1}\" and \"{t2}\""),
                fields1: vec![f1.node.pos],
                fields2: vec![f2.node.pos],
                _marker: std::marker::PhantomData,
            }));
        }
        if let (Some(s1), Some(s2)) = (&f1.node.selection_set, &f2.node.selection_set) {
            let named1 = type1
                .as_ref()
                .map(|t| t.named().to_owned())
                .filter(|n| schema.get(n).is_some());
            let named2 = type2
                .as_ref()
                .map(|t| t.named().to_owned())
                .filter(|n| schema.get(n).is_some());
            let sub =
                self.find_conflicts_between_sub_selection_sets(exclusive, named1, s1, named2, s2)?;
            if !sub.is_empty() {
                let mut message = String::new();
                for c in &sub {
                    if !message.is_empty() {
                        message.push_str(" and ");
                    }
                    message.push_str(&format!(
                        "subfields \"{}\" conflict because {}",
                        maybe_abbreviate(&c.response_name),
                        c.reason
                    ));
                    if message.encode_utf16().count() > MAX_CONFLICT_DETAIL_LENGTH {
                        break;
                    }
                }
                let collect = |first: Pos, side: bool| {
                    let mut nodes = vec![first];
                    for c in &sub {
                        let remaining = MAX_CONFLICT_NODES - nodes.len();
                        let list = if side { &c.fields1 } else { &c.fields2 };
                        let start = list.len().saturating_sub(remaining);
                        nodes.extend_from_slice(&list[start..]);
                        if nodes.len() == MAX_CONFLICT_NODES {
                            break;
                        }
                    }
                    nodes
                };
                return Ok(Some(Conflict {
                    response_name: response_name.to_owned(),
                    reason: maybe_abbreviate(&message),
                    fields1: collect(f1.node.pos, true),
                    fields2: collect(f2.node.pos, false),
                    _marker: std::marker::PhantomData,
                }));
            }
        }
        Ok(None)
    }

    fn same_arguments(&mut self, a: &[Argument], b: &[Argument]) -> Result<bool, Abort> {
        if a.is_empty() {
            return Ok(b.is_empty());
        }
        if a.len() != b.len() {
            return Ok(false);
        }
        let values2: HashMap<&str, &Value> = b
            .iter()
            .map(|x| (x.name.value.as_str(), &x.value))
            .collect();
        for arg in a {
            self.spend(1)?;
            let Some(v2) = values2.get(arg.name.value.as_str()) else {
                return Ok(false);
            };
            if stringify_value(&arg.value) != stringify_value(v2) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn do_types_conflict(&mut self, t1: &TypeRef, t2: &TypeRef) -> Result<bool, Abort> {
        if t1 == t2 {
            return Ok(false);
        }
        self.spend(1)?;
        match (t1, t2) {
            (TypeRef::List(a), TypeRef::List(b)) => self.do_types_conflict(a, b),
            (TypeRef::List(_), _) | (_, TypeRef::List(_)) => Ok(true),
            (TypeRef::NonNull(a), TypeRef::NonNull(b)) => self.do_types_conflict(a, b),
            (TypeRef::NonNull(_), _) | (_, TypeRef::NonNull(_)) => Ok(true),
            _ => {
                let schema = self.ctx.schema;
                let leaf = |t: &TypeRef| schema.named(t).is_some_and(TypeDef::is_leaf);
                if leaf(t1) || leaf(t2) {
                    return Ok(t1 != t2);
                }
                Ok(false)
            }
        }
    }
}

/// `validate(schema, document, [...specifiedRules, ...apolloRules])` with
/// graphql-js 16.15's `specifiedRules`; `no_introspection` appends Apollo's
/// `NoIntrospection` rule.
pub fn validate(schema: &Schema, document: &Document, no_introspection: bool) -> Vec<GqlError> {
    let mut fragments = HashMap::new();
    for def in &document.definitions {
        if let Definition::Fragment(f) = def {
            fragments.insert(f.name.value.as_str(), f);
        }
    }
    let mut validator = Validator {
        ctx: Context {
            schema,
            document,
            fragments,
            errors: Vec::new(),
            fragment_work: MAX_FRAGMENT_WORK,
        },
        ti: TypeInfo::default(),
        rules: RuleState {
            overlap: OverlapState {
                budget: MAX_COMPLEXITY_BUDGET,
                ..OverlapState::default()
            },
            ..RuleState::default()
        },
        skips: Skips::default(),
        in_sdl: false,
        input_value_parents: Vec::new(),
        current_parent_is_inline: false,
        no_introspection,
    };
    if validator.walk(Node::Document(document)).is_err()
        && validator
            .ctx
            .errors
            .last()
            .is_none_or(|e| !e.message.starts_with("Too many validation errors"))
    {
        validator
            .ctx
            .errors
            .push(GqlError::new("Validation aborted."));
    }
    validator.ctx.errors
}
