#![allow(clippy::unwrap_used)]

mod common;

use common::ports::TestPorts;

include!("../../kofra-account/tests/suites/passkeys.rs");
