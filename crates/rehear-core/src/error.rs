use std::fmt;

/// Errors of the core. Messages are user-facing (pt-BR) where they can reach the UI.
#[derive(Debug)]
pub enum Error {
    /// The buffer holds no audio for the requested window.
    NothingToExport,
    /// An export file could not be created or written.
    CannotCreateFile(String),
    /// The codec failed (encoder / decoder creation or conversion).
    Codec(String),
    /// The requested output format is not available on this platform.
    Unsupported(String),
    Io(std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NothingToExport => f.write_str("Não há áudio no buffer para exportar."),
            Error::CannotCreateFile(d) => write!(f, "Não foi possível criar o arquivo: {d}"),
            Error::Codec(d) => write!(f, "Erro no codec: {d}"),
            Error::Unsupported(d) => write!(f, "Formato não suportado: {d}"),
            Error::Io(e) => write!(f, "Erro de E/S: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
