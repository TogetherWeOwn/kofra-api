use crate::ports::PortError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    InvalidRequest,
    InvalidEmail,
    WeakPassword,
    BreachedPassword,
    InvalidCredentials,
    CodeInvalid,
    SessionInvalid,
    PasskeyInvalid,
    StepRequired,
    SignupClosed,
    InviteInvalid,
    CaptchaFailed,
    TokenInvalid,
    EmailUnverified,
    AlreadyEnabled,
    NotFound,
    WorkspaceLimitReached,
    RateLimited,
    ServiceUnavailable,
    Internal,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::InvalidEmail => "invalid_email",
            Self::WeakPassword => "weak_password",
            Self::BreachedPassword => "breached_password",
            Self::InvalidCredentials => "invalid_credentials",
            Self::CodeInvalid => "code_invalid",
            Self::SessionInvalid => "session_invalid",
            Self::PasskeyInvalid => "passkey_invalid",
            Self::StepRequired => "step_required",
            Self::SignupClosed => "signup_closed",
            Self::InviteInvalid => "invite_invalid",
            Self::CaptchaFailed => "captcha_failed",
            Self::TokenInvalid => "token_invalid",
            Self::EmailUnverified => "email_unverified",
            Self::AlreadyEnabled => "already_enabled",
            Self::NotFound => "not_found",
            Self::WorkspaceLimitReached => "workspace_limit_reached",
            Self::RateLimited => "rate_limited",
            Self::ServiceUnavailable => "service_unavailable",
            Self::Internal => "internal_error",
        }
    }

    pub fn status(self) -> u16 {
        match self {
            Self::InvalidRequest | Self::TokenInvalid | Self::CaptchaFailed => 400,
            Self::InvalidCredentials
            | Self::CodeInvalid
            | Self::SessionInvalid
            | Self::PasskeyInvalid => 401,
            Self::StepRequired
            | Self::SignupClosed
            | Self::InviteInvalid
            | Self::EmailUnverified => 403,
            Self::NotFound => 404,
            Self::AlreadyEnabled | Self::WorkspaceLimitReached => 409,
            Self::InvalidEmail | Self::WeakPassword | Self::BreachedPassword => 422,
            Self::RateLimited => 429,
            Self::Internal => 500,
            Self::ServiceUnavailable => 503,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::InvalidRequest => "Invalid request",
            Self::InvalidEmail => "Invalid email address",
            Self::WeakPassword => "Password too weak",
            Self::BreachedPassword => "Password found in a data breach",
            Self::InvalidCredentials => "Email or password is wrong",
            Self::CodeInvalid => "Code is not valid",
            Self::SessionInvalid => "Not signed in",
            Self::PasskeyInvalid => "Passkey could not be used",
            Self::StepRequired => "Confirm it's you",
            Self::SignupClosed => "Sign-up is closed",
            Self::InviteInvalid => "Invite cannot be used",
            Self::CaptchaFailed => "Sign-up check not passed",
            Self::TokenInvalid => "Link has expired or was used",
            Self::EmailUnverified => "Email address not confirmed",
            Self::AlreadyEnabled => "Already set up",
            Self::NotFound => "Not found",
            Self::WorkspaceLimitReached => "Workspace limit reached",
            Self::RateLimited => "Too many requests",
            Self::ServiceUnavailable => "Service unavailable",
            Self::Internal => "Internal error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountError {
    pub code: Code,
    pub detail: Option<String>,
    pub retry_after: Option<u32>,
}

impl AccountError {
    pub fn new(code: Code) -> Self {
        Self {
            code,
            detail: None,
            retry_after: None,
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn rate_limited(retry_after: u32) -> Self {
        Self {
            code: Code::RateLimited,
            detail: None,
            retry_after: Some(retry_after.max(1)),
        }
    }
}

impl From<Code> for AccountError {
    fn from(code: Code) -> Self {
        Self::new(code)
    }
}

impl From<PortError> for AccountError {
    fn from(e: PortError) -> Self {
        match e {
            PortError::Unavailable { retry_after } => Self {
                code: Code::ServiceUnavailable,
                detail: None,
                retry_after: Some(retry_after.max(1)),
            },
            PortError::Internal => Self::new(Code::Internal),
        }
    }
}

pub type Result<T> = std::result::Result<T, AccountError>;

#[cfg(test)]
mod tests {
    use super::Code;

    // The match makes a new `Code` variant a compile error until it is listed here.
    macro_rules! every_code {
        ($($variant:ident),+ $(,)?) => {{
            let _exhaustive = |code: Code| match code {
                $(Code::$variant)|+ => (),
            };
            [$(Code::$variant),+]
        }};
    }

    #[test]
    fn wire_md_lists_every_code_with_its_status() {
        let codes = every_code!(
            InvalidRequest,
            InvalidEmail,
            WeakPassword,
            BreachedPassword,
            InvalidCredentials,
            CodeInvalid,
            SessionInvalid,
            PasskeyInvalid,
            StepRequired,
            SignupClosed,
            InviteInvalid,
            CaptchaFailed,
            TokenInvalid,
            EmailUnverified,
            AlreadyEnabled,
            NotFound,
            WorkspaceLimitReached,
            RateLimited,
            ServiceUnavailable,
            Internal,
        );
        let rows: Vec<(&str, &str)> = include_str!("../WIRE.md")
            .split("\n## ")
            .find(|section| section.starts_with("Errors\n"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let mut cells = line.strip_prefix("| `")?.split('|');
                Some((
                    cells.next()?.trim().trim_end_matches('`'),
                    cells.next()?.trim(),
                ))
            })
            .collect();
        let mut problems = Vec::new();
        for code in codes {
            if !rows.iter().any(|(name, _)| *name == code.as_str()) {
                problems.push(format!(
                    "WIRE.md has no row for `{}`, which Code answers with {} (crates/kofra-account/src/error.rs). Add the row.",
                    code.as_str(),
                    code.status()
                ));
            }
        }
        for (name, status) in &rows {
            match codes.iter().find(|code| code.as_str() == *name) {
                None => problems.push(format!(
                    "WIRE.md lists `{name}`, which Code never answers (crates/kofra-account/src/error.rs). Delete the row."
                )),
                Some(code) if code.status().to_string() != *status => problems.push(format!(
                    "WIRE.md lists `{name}` as {status}, but Code answers {} (crates/kofra-account/src/error.rs). Fix the row.",
                    code.status()
                )),
                Some(_) => {}
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
