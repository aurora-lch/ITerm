pub const ITERM_ERROR_GENERIC: i32 = 1;
pub const ITERM_ERROR_TIMEOUT: i32 = 2;
pub const ITERM_ERROR_HOST_KEY: i32 = 3;
pub const ITERM_ERROR_AUTHENTICATION: i32 = 4;

/// User-facing categories shared by clients. Numeric values are part of the Apple C ABI.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshErrorKind {
    Generic = ITERM_ERROR_GENERIC,
    Timeout = ITERM_ERROR_TIMEOUT,
    HostKeyRejected = ITERM_ERROR_HOST_KEY,
    AuthenticationRejected = ITERM_ERROR_AUTHENTICATION,
}
