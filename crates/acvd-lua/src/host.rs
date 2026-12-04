//! Host boundary for Lua scripts.
//!
//! The `context` / `aicontext` / `factory` objects in the retail scripts are Lua tables whose
//! method fields dispatch here. This keeps the VM free of C userdata and lets a recording host
//! capture the exact call sequence.
//!
//! `call` takes `&self` so a host handler (e.g. `AIUtil.CallAIMethod`) can call back into the VM,
//! and that Lua function can in turn call host methods. Host state uses interior mutability.

use crate::{LuaResult, LuaVm, Value};

pub trait Host {
    /// Handles a host call. `args[0]` is the `self` object for `:` method calls.
    fn call(&self, vm: &mut LuaVm, name: &str, args: &[Value]) -> LuaResult<Vec<Value>>;
}

/// A host that rejects every call; useful for tests that only parse bytecode.
pub struct NoHost;

impl Host for NoHost {
    fn call(&self, _vm: &mut LuaVm, name: &str, _args: &[Value]) -> LuaResult<Vec<Value>> {
        Err(crate::LuaError::new(format!(
            "no host handler for `{name}`"
        )))
    }
}
