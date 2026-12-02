use serde_json::{Map, Value};
use std::fmt;

pub const EXIT_OK: i32 = 0;
pub const EXIT_OTHER: i32 = 1;
pub const EXIT_INPUT: i32 = 2;
pub const EXIT_BUSY: i32 = 3;
pub const EXIT_NOT_INSTALLED: i32 = 4;
pub const EXIT_CONFLICT: i32 = 5;

pub fn is_retryable(code: &str) -> bool {
    match code {
        "BUSY" | "REVISION_CONFLICT" | "STALE_SOURCE" | "TIMEOUT" => true,
        "INVALID_REQUEST"
        | "UNSUPPORTED_VERSION"
        | "INVALID_CONFIG"
        | "NOT_INSTALLED"
        | "DEPENDENCY_MISSING"
        | "UNSUPPORTED_ENVIRONMENT"
        | "NOT_FOUND"
        | "SOURCE_UNAVAILABLE"
        | "RECOVERY_REQUIRED"
        | "OWNERSHIP_CONFLICT"
        | "AUTOMATION_FAILED"
        | "IO_ERROR"
        | "INTERNAL_ERROR"
        | "RENDERER_OWNED" => false,
        _ => true,
    }
}

pub fn exit_code_for(code: &str) -> i32 {
    match code {
        "BUSY" | "REVISION_CONFLICT" => EXIT_BUSY,
        "NOT_INSTALLED" | "DEPENDENCY_MISSING" | "UNSUPPORTED_ENVIRONMENT" => EXIT_NOT_INSTALLED,
        "STALE_SOURCE" | "RECOVERY_REQUIRED" | "OWNERSHIP_CONFLICT" | "AUTOMATION_FAILED" => {
            EXIT_CONFLICT
        }
        "INVALID_REQUEST" | "UNSUPPORTED_VERSION" | "INVALID_CONFIG" => EXIT_INPUT,
        _ => EXIT_OTHER,
    }
}

#[derive(Debug, Clone)]
pub struct ProtocolError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub details: Box<Map<String, Value>>,
    pub request_id: Option<Box<str>>,
    pub operation: Option<Box<str>>,
    pub exit_code: i32,
}

impl ProtocolError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        let retryable = is_retryable(&code);
        let exit_code = exit_code_for(&code);
        Self {
            code,
            message: message.into(),
            retryable,
            details: Box::new(Map::new()),
            request_id: None,
            operation: None,
            exit_code,
        }
    }

    pub fn with_details(mut self, details: Map<String, Value>) -> Self {
        self.details = Box::new(details);
        self
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn with_exit_code(mut self, exit_code: i32) -> Self {
        self.exit_code = exit_code;
        self
    }

    pub fn with_context(mut self, request_id: Option<String>, operation: Option<String>) -> Self {
        if self.request_id.is_none() {
            self.request_id = request_id.map(String::into_boxed_str);
        }
        if self.operation.is_none() {
            self.operation = operation.map(String::into_boxed_str);
        }
        self
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ProtocolError {}

pub type Result<T> = std::result::Result<T, ProtocolError>;
