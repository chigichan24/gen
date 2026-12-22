//! Functions: the only unit of capability, shaped like Android AppFunctions.
//!
//! A Function has an id in AppFunctions form (`package#name`), instructions
//! for the model, a parameter schema, a return type, and an enabled flag.
//! Arguments and results travel as JSON text, as in AppFunctions and A2UI.
//!
//! The registry is the index of every Function the system has. A Cell may
//! call a Function only if its grant list (its catalog) names it.

use alloc::string::String;
use alloc::vec::Vec;

use crate::permission::{self, Kind, Policy, Verdict};

/// Schema vocabulary for parameters and results. Not every type is used by
/// a Function yet.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub enum Type {
    String,
    Int,
    Bool,
    Object,
}

#[derive(Clone, Debug)]
#[allow(dead_code)] // read once Cells declare their own Functions
pub struct Param {
    pub name: &'static str,
    pub ty: Type,
    pub required: bool,
    /// The full type as a model reads it (`[{id: int, title: string}]`),
    /// or empty to use `ty`.
    pub schema: String,
    /// What the parameter means, or empty.
    pub description: String,
}

impl Param {
    /// `title: string`, `id?: int`, then the description in parentheses.
    pub fn describe(&self) -> String {
        let ty = if self.schema.is_empty() { type_name(self.ty) } else { self.schema.as_str() };
        let optional = if self.required { "" } else { "?" };
        match self.description.as_str() {
            "" => alloc::format!("{}{optional}: {ty}", self.name),
            d => alloc::format!("{}{optional}: {ty} ({d})", self.name),
        }
    }
}

fn type_name(ty: Type) -> &'static str {
    match ty {
        Type::String => "string",
        Type::Int => "int",
        Type::Bool => "boolean",
        Type::Object => "object",
    }
}

/// Errors map to AppFunctions exception kinds.
#[derive(Debug)]
pub enum Error {
    /// `AppFunctionInvalidArgumentException`
    InvalidArgument(&'static str),
    /// `AppFunctionElementNotFoundException`
    NotFound,
    /// The user has not allowed the Function's package (`ERROR_DENIED`),
    /// or has not been asked yet (kernel/src/permission.rs).
    Denied { package: String },
    /// The Function exists but is disabled.
    Disabled,
    /// The Cell behind the Function failed.
    Cell(String),
    /// An external provider's Function failed with an `AppFunctionException`
    /// code, passed on unchanged (docs/providers.md).
    App { code: u32, message: String },
}

pub type DeviceFn = fn(args: &str) -> Result<String, Error>;

pub enum Implementation {
    /// Ships with the core and wraps hardware.
    Device(DeviceFn),
    /// Generated: native code run as a Cell with its own grants.
    Cell { code: Vec<u8>, grants: Vec<String> },
    /// Generated with a Lean proof that it meets its Function's spec, and
    /// compiled from the proved program (docs/verification.md). It takes
    /// integer arguments by name and calls no other Function.
    ProvedCell {
        code: Vec<u8>,
        params: Vec<String>,
        /// The contract the user accepted (spec object as JSON), or empty
        /// for a spec kept with the system.
        spec: String,
    },
    /// An AppFunction of an existing app, run by an external provider
    /// outside gen (docs/providers.md). Nothing of it lives in gen.
    External {
        /// The Android package that implements it.
        package: String,
    },
}

/// Decode a proved Cell's arguments, in `params` order. Each must be a
/// 64-bit integer: that is what the proof is about.
pub fn proved_args(params: &[String], args: &str) -> Result<Vec<i64>, Error> {
    let value: serde_json::Value =
        serde_json::from_str(args).map_err(|_| Error::InvalidArgument("arguments are not a JSON object"))?;
    params
        .iter()
        .map(|p| value.get(p).and_then(serde_json::Value::as_i64))
        .collect::<Option<Vec<i64>>>()
        .ok_or(Error::InvalidArgument("every parameter must be a 64-bit integer"))
}

pub struct Function {
    pub id: String,
    pub instructions: String,
    pub params: Vec<Param>,
    pub returns: Type,
    pub enabled: bool,
    pub implementation: Implementation,
    /// How many times it has been called, across reboots for Cells.
    pub uses: u64,
    /// The registry clock at its last call: orders Cells for eviction.
    pub last_used: u64,
    /// Where it came from and what it was tested with (kernel/src/registry.rs).
    pub provenance: crate::registry::Provenance,
}

impl Function {
    /// The arguments a caller passes, as a model reads them:
    /// `(title: string, id?: int)`. Arguments are one JSON object with these
    /// keys. Empty for a generated Cell, whose instructions say what it takes.
    pub fn signature(&self) -> String {
        let params: Vec<String> = match &self.implementation {
            Implementation::Cell { .. } => return String::new(),
            Implementation::ProvedCell { params, .. } => params.iter().map(|p| alloc::format!("{p}: int")).collect(),
            Implementation::Device(_) | Implementation::External { .. } => {
                self.params.iter().map(Param::describe).collect()
            }
        };
        alloc::format!("({})", params.join(", "))
    }
}

pub struct Registry {
    functions: Vec<Function>,
    /// What the user allows, per package. Checked on every call.
    pub permissions: Policy<String>,
    /// A logical clock that advances on every call. It survives reboots in
    /// the Store, unlike the timer.
    pub clock: u64,
}

impl Registry {
    pub const fn new() -> Self {
        Registry { functions: Vec::new(), permissions: Policy::new(), clock: 0 }
    }

    pub fn register(&mut self, function: Function) {
        self.functions.retain(|f| f.id != function.id);
        self.functions.push(function);
    }

    pub fn remove(&mut self, id: &str) {
        self.functions.retain(|f| f.id != id);
    }

    pub fn get(&self, id: &str) -> Option<&Function> {
        self.functions.iter().find(|f| f.id == id)
    }

    /// Drop the least recently used Cells until at most `keep` remain.
    /// Device Functions are part of the core and never evicted. Returns the
    /// ids that were dropped; they come back through a function fault.
    pub fn evict(&mut self, keep: usize) -> Vec<String> {
        let mut cells: Vec<(u64, String)> = self
            .functions
            .iter()
            .filter(|f| matches!(f.implementation, Implementation::Cell { .. } | Implementation::ProvedCell { .. }))
            .map(|f| (f.last_used, f.id.clone()))
            .collect();
        if cells.len() <= keep {
            return Vec::new();
        }
        cells.sort();
        let excess = cells.len() - keep;
        let dropped: Vec<String> = cells.into_iter().take(excess).map(|(_, id)| id).collect();
        self.functions.retain(|f| !dropped.contains(&f.id));
        dropped
    }

    pub fn iter(&self) -> impl Iterator<Item = &Function> {
        self.functions.iter()
    }

    /// The package a Function belongs to for permissions, and who
    /// implements it. An app's package is its Android package name.
    ///
    /// For an HTTPS call it is the server `args` name, so the user decides
    /// per server; a call that names none reaches none.
    pub fn subject(function: &Function, args: &str) -> (String, Kind) {
        match &function.implementation {
            Implementation::Device(_) if package_of(&function.id) == crate::https::PACKAGE => {
                match crate::https::origin(args) {
                    Some(origin) => (origin, Kind::Network),
                    None => (String::from(crate::https::PACKAGE), Kind::Core),
                }
            }
            Implementation::External { package } => (package.clone(), Kind::App),
            Implementation::Device(_) => {
                let package = package_of(&function.id);
                (String::from(package), permission::device_kind(package))
            }
            Implementation::Cell { .. } | Implementation::ProvedCell { .. } => {
                (String::from(package_of(&function.id)), Kind::Generated)
            }
        }
    }

    /// May `function` run now, as far as the user is concerned?
    pub fn verdict(&self, function: &Function, args: &str) -> (String, Verdict) {
        let (package, kind) = Self::subject(function, args);
        if kind == Kind::Network {
            return self.server_verdict(package);
        }
        let verdict = self.permissions.verdict(&package, kind, package == permission::PERMISSIONS);
        (package, verdict)
    }

    /// May gen connect to the server `origin` (`https://host`) now?
    pub fn server_verdict(&self, origin: String) -> (String, Verdict) {
        // Revoking `https` itself is the switch for the whole network.
        let network = String::from(crate::https::PACKAGE);
        if self.permissions.verdict(&network, Kind::Core, false) == Verdict::Denied {
            return (network, Verdict::Denied);
        }
        let verdict = self.permissions.verdict(&origin, Kind::Network, false);
        (origin, verdict)
    }

    /// The packages whose permission a call to `id` would need and nobody
    /// has asked the user about yet: the Function's own, and, for a Cell,
    /// those of the Functions it was granted (Cells do not nest, so one
    /// level is all a Cell can reach). Which servers a Cell will connect to
    /// shows only when it calls, so those are not among them: it reaches
    /// only servers the user already allowed.
    pub fn to_ask(&self, id: &str, args: &str) -> Vec<String> {
        let mut ask = Vec::new();
        let Some(function) = self.get(id) else { return ask };
        let mut reached: Vec<(&Function, &str)> = alloc::vec![(function, args)];
        if let Implementation::Cell { grants, .. } = &function.implementation {
            reached.extend(grants.iter().filter_map(|g| self.get(g)).map(|f| (f, "{}")));
        }
        for (f, args) in reached {
            if let (package, Verdict::Ask) = self.verdict(f, args) {
                if !ask.contains(&package) {
                    ask.push(package);
                }
            }
        }
        ask
    }

    pub fn call(&mut self, id: &str, args: &str) -> Result<String, Error> {
        self.clock += 1;
        let clock = self.clock;
        let function = self.functions.iter_mut().find(|f| f.id == id).ok_or(Error::NotFound)?;
        function.uses += 1;
        function.last_used = clock;
        let function = self.get(id).ok_or(Error::NotFound)?;
        if !function.enabled {
            return Err(Error::Disabled);
        }
        // The user's permission comes before anything of the package runs,
        // whoever calls: the Generator, a Cell, or an outside caller.
        match self.verdict(function, args) {
            (_, Verdict::Run) => {}
            (package, _) => return Err(Error::Denied { package }),
        }
        match &function.implementation {
            Implementation::Device(f) => f(args),
            Implementation::Cell { code, grants } => crate::cell::run_function(code, grants, args)
                .map_err(|e| Error::Cell(alloc::format!("{e}"))),
            Implementation::ProvedCell { code, params, .. } => {
                let args = proved_args(params, args)?;
                crate::cell::run_proved(code, &args).map_err(|e| Error::Cell(alloc::format!("{e}")))
            }
            Implementation::External { package } => crate::provider::call(package, id, args),
        }
    }
}

/// `package` of `package#name`.
pub fn package_of(id: &str) -> &str {
    id.split_once('#').map_or(id, |(p, _)| p)
}

static mut REGISTRY: Registry = Registry::new();

/// The system-wide registry. Single core, no preemption inside the kernel.
pub fn registry() -> &'static mut Registry {
    // SAFETY: only the boot core runs kernel code, and never re-entrantly
    // while a reference is held across a Cell run.
    unsafe { &mut *(&raw mut REGISTRY) }
}
