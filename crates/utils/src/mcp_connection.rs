//! Connection settings for stdio clients. Instance storage does not consume these.
pub const BACKEND_URL_ENV: &str = "LVK_MCP_BACKEND_URL";
pub const TOKEN_FILE_ENV: &str = "LVK_MCP_TOKEN_FILE";
pub const INTERNAL_TOKEN_FILE: &str = "access-internal.token";

/// Maximum serialized JSON response the stdio bridge accepts from LVK HTTP.
pub const STDIO_RESPONSE_LIMIT: usize = 16 * 1024 * 1024;
