pub mod codec;
pub mod crypto;
pub mod email;
pub mod error;
pub mod handler;
pub mod mail;
pub mod memory;
pub mod model;
pub mod passkeys;
pub mod password;
pub mod ports;
pub mod recovery;
pub mod service;
pub mod totp;
pub mod webauthn;

pub use error::{AccountError, Code};
pub use service::{Accounts, Config, Signup, SignupMode};
