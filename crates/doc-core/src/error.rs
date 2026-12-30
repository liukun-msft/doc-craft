use thiserror::Error;

#[derive(Debug, Error)]
pub enum DocError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("unsupported or unknown document format for '{0}'")]
    UnsupportedFormat(String),

    #[error("ZIP archive error: {0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("security limit exceeded: {0}")]
    SecurityLimit(String),

    #[error("XML parse error: {0}")]
    Xml(String),

    #[error("spreadsheet error: {0}")]
    Spreadsheet(String),

    #[error("PDF error: {0}")]
    Pdf(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("strict verification failed ({errors} error(s)); target file was left untouched")]
    StrictVerifyFailed { errors: usize },
}

pub type Result<T> = std::result::Result<T, DocError>;
