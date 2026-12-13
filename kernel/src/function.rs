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
}

/// Errors map to AppFunctions exception kinds.
#[derive(Debug)]
pub enum Error {
    /// `AppFunctionInvalidArgumentException`
    InvalidArgument(&'static str),
    /// `AppFunctionElementNotFoundException`
    NotFound,
    /// The Function exists but is disabled.
    Disabled,
    /// The Cell behind the Function failed.
    Cell(String),
}

pub type DeviceFn = fn(args: &str) -> Result<String, Error>;

pub enum Implementation {
    /// Ships with the core and wraps hardware.
    Device(DeviceFn),
    /// Generated: native code run as a Cell with its own grants.
    Cell { code: Vec<u8>, grants: Vec<String> },
}

pub struct Function {
    pub id: String,
    pub instructions: String,
    pub params: Vec<Param>,
    pub returns: Type,
    pub enabled: bool,
    pub implementation: Implementation,
}

pub struct Registry {
    functions: Vec<Function>,
}

impl Registry {
    pub const fn new() -> Self {
        Registry { functions: Vec::new() }
    }

    pub fn register(&mut self, function: Function) {
        self.functions.retain(|f| f.id != function.id);
        self.functions.push(function);
    }

    pub fn get(&self, id: &str) -> Option<&Function> {
        self.functions.iter().find(|f| f.id == id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Function> {
        self.functions.iter()
    }

    pub fn call(&self, id: &str, args: &str) -> Result<String, Error> {
        let function = self.get(id).ok_or(Error::NotFound)?;
        if !function.enabled {
            return Err(Error::Disabled);
        }
        match &function.implementation {
            Implementation::Device(f) => f(args),
            Implementation::Cell { code, grants } => crate::cell::run_function(code, grants, args)
                .map_err(|e| Error::Cell(alloc::format!("{e}"))),
        }
    }
}

static mut REGISTRY: Registry = Registry::new();

/// The system-wide registry. Single core, no preemption inside the kernel.
pub fn registry() -> &'static mut Registry {
    // SAFETY: only the boot core runs kernel code, and never re-entrantly
    // while a reference is held across a Cell run.
    unsafe { &mut *(&raw mut REGISTRY) }
}
