#![allow(clippy::unwrap_used)]

use kofra_account::{handler::handle, memory::MemoryPorts as TestPorts};

include!("suites/passkeys.rs");
