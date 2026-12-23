#![allow(clippy::unwrap_used)]

mod common;

use common::ports::{TestPorts, handle};

include!("../../kofra-account/tests/suites/passkeys.rs");
