//! Endpoint fixtures shared by Rust tests. Live listeners request an OS-assigned port.
#![allow(dead_code)]
pub const TEST_HTTP_URL: &str = "http://127.0.0.1:18417";
pub const TEST_BIND_ADDRESS: &str = "127.0.0.1:0";

pub fn test_http_url() -> String {
    TEST_HTTP_URL.to_owned()
}

pub fn test_ws_url() -> String {
    format!("{}/ws", TEST_HTTP_URL.replacen("http:", "ws:", 1))
}
