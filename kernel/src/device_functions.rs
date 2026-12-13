//! Device Functions that ship with the core.

use alloc::format;
use alloc::string::String;
use alloc::vec;

use crate::function::{Error, Function, Implementation, Registry, Type};
use crate::timer;

pub fn register_all(registry: &mut Registry) {
    registry.register(Function {
        id: String::from("clock#now"),
        instructions: String::from(
            "Returns the time since boot. Takes no arguments. \
             Result: {\"uptimeMs\": integer}.",
        ),
        params: vec![],
        returns: Type::Object,
        enabled: true,
        implementation: Implementation::Device(|args| {
            if args.trim() != "{}" {
                return Err(Error::InvalidArgument("clock#now takes no arguments"));
            }
            let ms = timer::ticks() * 1000 / timer::TICK_HZ;
            Ok(format!("{{\"uptimeMs\":{ms}}}"))
        }),
        uses: 0,
        last_used: 0,
    });
}
