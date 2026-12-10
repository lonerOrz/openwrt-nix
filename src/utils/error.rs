use std::fmt;

#[derive(Debug)]
pub enum NuciError {
    Io(std::io::Error),
    Json(serde_json::Error),
    Validation(String),
    Sops(String),
    Deploy(String),
}

impl fmt::Display for NuciError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NuciError::Io(e) => write!(f, "{e}"),
            NuciError::Json(e) => write!(f, "Failed to parse JSON: {e}"),
            NuciError::Validation(msg) => write!(f, "{msg}"),
            NuciError::Sops(msg) => write!(f, "{msg}"),
            NuciError::Deploy(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for NuciError {}

impl NuciError {
    pub(crate) fn io(path: &std::path::Path, e: std::io::Error) -> Self {
        NuciError::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", path.display()),
        ))
    }
}

impl From<std::io::Error> for NuciError {
    fn from(e: std::io::Error) -> Self {
        NuciError::Io(e)
    }
}

impl From<serde_json::Error> for NuciError {
    fn from(e: serde_json::Error) -> Self {
        NuciError::Json(e)
    }
}
