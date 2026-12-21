//! Android AppFunctions compatibility: metadata and execution.
//!
//! Android describes AppFunctions in `app_functions_v2.xml`, which the
//! androidx compiler writes into an APK and the platform indexes. gen works
//! on the same content as JSON with the same element names: a repeated
//! element is an array and every text value is a string. The types below
//! reject unknown fields, so anything Android adds shows up as a failing
//! conformance case instead of being silently dropped.
//!
//! Execution follows `ExecuteAppFunctionRequest` / `ExecuteAppFunctionResponse`:
//! a result is returned under `androidAppfunctionsReturnValue`, and a failure
//! is an `AppFunctionException` error code. See `docs/compatibility.md`.

// Only the conformance harness uses this module so far; the Generator will
// use it to describe Functions to Android agents.
#![cfg_attr(not(feature = "conformance"), allow(dead_code))]

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::function::{self, Implementation, Registry, Type};

/// `ExecuteAppFunctionResponse.PROPERTY_RETURN_VALUE`.
pub const RETURN_VALUE: &str = "androidAppfunctionsReturnValue";

/// The package every gen Function belongs to when seen from Android.
pub const PACKAGE: &str = "gen";

/// `AppFunctionException` error codes (androidx `AppFunctionException`).
pub mod code {
    /// The caller may not run it: here, the user has not allowed the app.
    pub const DENIED: u32 = 1000;
    pub const INVALID_ARGUMENT: u32 = 1001;
    pub const DISABLED: u32 = 1002;
    pub const FUNCTION_NOT_FOUND: u32 = 1003;
    /// The system could not do it (`ERROR_SYSTEM_ERROR`): here, a device
    /// such as the camera is not there or failed.
    pub const SYSTEM_ERROR: u32 = 2000;
    pub const APP_UNKNOWN_ERROR: u32 = 3000;
}

/// `AppFunctionDataTypeMetadata.TYPE_*`.
mod ty {
    pub const BOOLEAN: &str = "1";
    pub const OBJECT: &str = "3";
    pub const INT: &str = "7";
    pub const STRING: &str = "8";
    pub const ARRAY: &str = "10";
    pub const REFERENCE: &str = "11";
    pub const ALL_OF: &str = "12";
    /// Every code the metadata may use: unit, boolean, bytes, object,
    /// double, float, long, int, string, array, reference, allOf,
    /// parcelable, oneOf.
    pub const KNOWN: [&str; 14] =
        ["0", "1", "2", "3", "4", "5", "6", "7", "8", "10", "11", "12", "13", "14"];
}

fn is_empty<T>(v: &[T]) -> bool {
    v.is_empty()
}

/// The root element, `<appfunctions>`.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct Document {
    #[serde(default, skip_serializing_if = "is_empty")]
    pub appfunction: Vec<AppFunction>,
    #[serde(rename = "AppFunctionComponentMetadataDocument", default, skip_serializing_if = "Option::is_none")]
    pub components: Option<Components>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AppFunction {
    pub id: String,
    pub function_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_by_default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub parameters: Vec<Parameter>,
    pub response: Response,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deprecation: Option<Deprecation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavior_hints: Option<BehaviorHints>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_compat_enforcement_enabled: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_level: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Parameter {
    pub id: String,
    pub name: String,
    pub is_required: String,
    pub data_type_metadata: DataType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Response {
    pub id: String,
    pub value_type: DataType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Deprecation {
    pub id: String,
    pub message: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BehaviorHints {
    pub id: String,
    pub is_destructive: String,
    pub is_idempotent: String,
    pub is_open_world: String,
    pub is_read_only: String,
    pub is_self_confirming: String,
}

/// `AppFunctionDataTypeMetadata`, the schema of one value.
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DataType {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub is_nullable: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_type: Option<alloc::boxed::Box<DataType>>,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub properties: Vec<Property>,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub required: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_type_reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_qualified_name: Option<String>,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub enum_values: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub all_of: Vec<DataType>,
}

/// A named property of an object type.
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Property {
    pub id: String,
    pub name: String,
    pub data_type_metadata: DataType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `AppFunctionComponentsMetadata`: data types shared by reference.
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Components {
    pub id: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub data_types: Vec<Property>,
}

impl Document {
    /// Parse and check a document in its JSON form.
    pub fn from_json(value: &Value) -> Result<Document, String> {
        let doc: Document = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        doc.check()?;
        Ok(doc)
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Rules the XML schema cannot express: booleans are `true`/`false`,
    /// type codes are known, and each type has the fields it needs.
    fn check(&self) -> Result<(), String> {
        for f in &self.appfunction {
            let at = |what: &str| format!("{}: {what}", f.id);
            for b in [&f.enabled_by_default, &f.is_compat_enforcement_enabled].into_iter().flatten() {
                check_bool(b).map_err(|e| at(&e))?;
            }
            for p in &f.parameters {
                check_bool(&p.is_required).map_err(|e| at(&e))?;
                p.data_type_metadata.check().map_err(|e| at(&format!("parameter {}: {e}", p.name)))?;
            }
            f.response.value_type.check().map_err(|e| at(&format!("response: {e}")))?;
            if let Some(h) = &f.behavior_hints {
                for b in [&h.is_destructive, &h.is_idempotent, &h.is_open_world, &h.is_read_only, &h.is_self_confirming] {
                    check_bool(b).map_err(|e| at(&e))?;
                }
            }
        }
        if let Some(c) = &self.components {
            for t in &c.data_types {
                t.data_type_metadata.check().map_err(|e| format!("component {}: {e}", t.name))?;
            }
        }
        Ok(())
    }
}

impl DataType {
    fn check(&self) -> Result<(), String> {
        check_bool(&self.is_nullable)?;
        if !ty::KNOWN.contains(&self.kind.as_str()) {
            return Err(format!("unknown type code {}", self.kind));
        }
        match self.kind.as_str() {
            ty::ARRAY if self.item_type.is_none() => return Err(String::from("array without itemType")),
            ty::REFERENCE if self.data_type_reference.is_none() => {
                return Err(String::from("reference without dataTypeReference"));
            }
            ty::ALL_OF if self.all_of.is_empty() => return Err(String::from("allOf without members")),
            _ => {}
        }
        if let Some(item) = &self.item_type {
            item.check()?;
        }
        for p in &self.properties {
            p.data_type_metadata.check()?;
        }
        for t in &self.all_of {
            t.check()?;
        }
        Ok(())
    }

    fn primitive(kind: &str) -> DataType {
        DataType {
            id: String::from("unused"),
            kind: String::from(kind),
            is_nullable: String::from("false"),
            description: None,
            item_type: None,
            properties: Vec::new(),
            required: Vec::new(),
            data_type_reference: None,
            object_qualified_name: None,
            enum_values: Vec::new(),
            format: None,
            all_of: Vec::new(),
        }
    }
}

fn check_bool(s: &str) -> Result<(), String> {
    match s {
        "true" | "false" => Ok(()),
        other => Err(format!("{other:?} is not a boolean")),
    }
}

fn type_code(t: Type) -> &'static str {
    match t {
        Type::String => ty::STRING,
        Type::Int => ty::INT,
        Type::Bool => ty::BOOLEAN,
        Type::Object => ty::OBJECT,
    }
}

/// The closest gen type for a type code (`AppFunctionDataTypeMetadata`).
/// gen's types are coarse: whole numbers are Int, and anything that is not
/// a scalar it knows is passed through as an Object.
pub fn gen_type(code: &str) -> Type {
    match code {
        ty::BOOLEAN => Type::Bool,
        ty::INT | "6" => Type::Int,
        ty::STRING => Type::String,
        _ => Type::Object,
    }
}

/// A short text for a data type, as a model reads it: `string`, `int`,
/// `[{id: int, title: string}]`, `string (one of "a", "b")`. Optional
/// properties end in `?`. References are resolved in `components`.
pub fn type_text(dt: &DataType, components: Option<&Components>) -> String {
    type_text_at(dt, components, 0)
}

fn type_text_at(dt: &DataType, components: Option<&Components>, depth: usize) -> String {
    // Deep or recursive types are cut off; the model sees their name.
    const MAX_DEPTH: usize = 4;
    let named = || String::from(dt.object_qualified_name.as_deref().unwrap_or("object"));
    let base = match dt.kind.as_str() {
        "0" => String::from("nothing"),
        ty::BOOLEAN => String::from("boolean"),
        "2" => String::from("bytes"),
        "4" | "5" => String::from("number"),
        "6" | ty::INT => String::from("int"),
        ty::STRING => String::from("string"),
        ty::ARRAY => match &dt.item_type {
            Some(item) => format!("[{}]", type_text_at(item, components, depth + 1)),
            None => String::from("[any]"),
        },
        ty::REFERENCE => {
            let target = dt.data_type_reference.as_deref().unwrap_or("");
            let found = components.and_then(|c| c.data_types.iter().find(|p| p.name == target));
            match found {
                Some(p) if depth < MAX_DEPTH => type_text_at(&p.data_type_metadata, components, depth + 1),
                _ => String::from(if target.is_empty() { "object" } else { target }),
            }
        }
        ty::OBJECT | ty::ALL_OF if depth >= MAX_DEPTH => named(),
        ty::OBJECT | ty::ALL_OF => {
            let mut fields = Vec::new();
            let mut add = |props: &[Property], required: &[String]| {
                for p in props {
                    let optional = if required.contains(&p.name) { "" } else { "?" };
                    fields.push(format!("{}{optional}: {}", p.name, type_text_at(&p.data_type_metadata, components, depth + 1)));
                }
            };
            add(&dt.properties, &dt.required);
            for part in &dt.all_of {
                let part = match (part.kind.as_str(), components) {
                    (ty::REFERENCE, Some(c)) => c
                        .data_types
                        .iter()
                        .find(|p| Some(p.name.as_str()) == part.data_type_reference.as_deref())
                        .map(|p| &p.data_type_metadata)
                        .unwrap_or(part),
                    _ => part,
                };
                add(&part.properties, &part.required);
            }
            if fields.is_empty() { named() } else { format!("{{{}}}", fields.join(", ")) }
        }
        _ => String::from("any"),
    };
    if dt.enum_values.is_empty() {
        return base;
    }
    let quote = |v: &String| if dt.kind == ty::STRING { format!("\"{v}\"") } else { v.clone() };
    format!("{base} (one of {})", dt.enum_values.iter().map(quote).collect::<Vec<_>>().join(", "))
}

/// gen's index of AppFunctions metadata, like the platform's AppSearch
/// index. It holds declarations imported from Android; gen's own Functions
/// are described from the registry when asked.
pub struct Index {
    imported: Vec<AppFunction>,
}

impl Index {
    pub const fn new() -> Self {
        Index { imported: Vec::new() }
    }

    /// Add the declarations of a document. Their implementations come later,
    /// through a function fault.
    pub fn import(&mut self, doc: &Document) {
        for f in &doc.appfunction {
            self.imported.retain(|g| g.id != f.id);
            self.imported.push(f.clone());
        }
    }

    pub fn get(&self, id: &str) -> Option<&AppFunction> {
        self.imported.iter().find(|f| f.id == id)
    }
}

/// Describe the registry's Functions as an AppFunctions document.
/// Functions of external providers are not gen's, so they are left out.
pub fn export(registry: &Registry) -> Document {
    let appfunction = registry
        .iter()
        .filter(|f| !matches!(f.implementation, Implementation::External { .. }))
        .map(|f| AppFunction {
            id: f.id.clone(),
            function_id: f.id.clone(),
            enabled_by_default: Some(String::from(if f.enabled { "true" } else { "false" })),
            description: Some(f.instructions.clone()),
            parameters: f
                .params
                .iter()
                .map(|p| Parameter {
                    id: String::from("unused"),
                    name: String::from(p.name),
                    is_required: String::from(if p.required { "true" } else { "false" }),
                    data_type_metadata: DataType::primitive(type_code(p.ty)),
                    description: None,
                })
                .collect(),
            response: Response {
                id: String::from("unused"),
                value_type: DataType::primitive(type_code(f.returns)),
                description: None,
            },
            schema_category: None,
            schema_name: None,
            schema_version: None,
            deprecation: None,
            behavior_hints: None,
            is_compat_enforcement_enabled: None,
            scope: None,
            access_level: None,
        })
        .collect();
    Document { appfunction, components: None }
}

/// Execute a request shaped like `ExecuteAppFunctionRequest`:
/// `{"targetPackageName", "functionIdentifier", "parameters"}`. Returns the
/// response document, or an `AppFunctionException` as
/// `{"errorCode", "errorMessage"}`.
pub fn execute(index: &Index, registry: &mut Registry, request: &Value) -> Value {
    let package = request["targetPackageName"].as_str().unwrap_or("");
    let id = request["functionIdentifier"].as_str().unwrap_or("");
    // gen's own Functions belong to the package `gen`; an external
    // provider's belong to their app's package (docs/providers.md).
    let owner = registry.get(id).map(|f| match &f.implementation {
        Implementation::External { package } => package.as_str(),
        _ => PACKAGE,
    });
    if owner.unwrap_or(PACKAGE) != package {
        return exception(code::FUNCTION_NOT_FOUND, &format!("no package {package}"));
    }
    if let Some(declared) = index.get(id) {
        if declared.enabled_by_default.as_deref() == Some("false") {
            return exception(code::DISABLED, &format!("{id} is disabled"));
        }
    }
    let args = request.get("parameters").cloned().unwrap_or(json!({}));
    if !args.is_object() {
        return exception(code::INVALID_ARGUMENT, "parameters must be an object");
    }
    match registry.call(id, &args.to_string()) {
        Ok(result) => {
            let value = serde_json::from_str(&result).unwrap_or(Value::String(result));
            json!({ RETURN_VALUE: value })
        }
        Err(function::Error::NotFound) => exception(code::FUNCTION_NOT_FOUND, &format!("{id} does not exist")),
        Err(function::Error::Disabled) => exception(code::DISABLED, &format!("{id} is disabled")),
        Err(function::Error::InvalidArgument(why)) => exception(code::INVALID_ARGUMENT, why),
        Err(function::Error::Cell(why)) => exception(code::APP_UNKNOWN_ERROR, &why),
        Err(function::Error::App { code, message }) => exception(code, &message),
        Err(function::Error::Denied { package }) => {
            exception(code::DENIED, &format!("the user has not allowed {package}"))
        }
    }
}

fn exception(code: u32, message: &str) -> Value {
    json!({ "errorCode": code, "errorMessage": message })
}

static mut INDEX: Index = Index::new();

/// The system-wide AppFunctions index. Single core, as for the registry.
pub fn index() -> &'static mut Index {
    // SAFETY: only the boot core runs kernel code, never re-entrantly.
    unsafe { &mut *(&raw mut INDEX) }
}
