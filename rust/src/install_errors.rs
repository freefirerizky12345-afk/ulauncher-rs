//! Install errors, mirroring `ulauncher/internals/install_errors.py`.
//!
//! The variants only differ by what the UI does with them: a URL error means the
//! input was wrong, a network error means the remote is unreachable, and a plain
//! install error is everything else that went wrong on the way to disk.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// The repository could not be installed (not network-related).
    Install(String),
    /// The remote could not be reached.
    Network(String),
    /// The URL or local path could not be parsed.
    Url(String),
}

impl InstallError {
    pub fn message(&self) -> &str {
        match self {
            InstallError::Install(message)
            | InstallError::Network(message)
            | InstallError::Url(message) => message,
        }
    }

    /// Whether the error is about the input itself rather than the remote or disk.
    pub fn is_url_error(&self) -> bool {
        matches!(self, InstallError::Url(_))
    }
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for InstallError {}

impl From<std::io::Error> for InstallError {
    fn from(error: std::io::Error) -> Self {
        InstallError::Install(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_pass_through() {
        let error = InstallError::Network("boom".to_string());
        assert_eq!(error.to_string(), "boom");
        assert!(!error.is_url_error());
        assert!(InstallError::Url("bad".to_string()).is_url_error());
    }
}
