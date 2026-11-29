//! Lana Android companion — the UI side. Holds no device path: every
//! action is an MCP `tools/call` through [`mcp::McpHandle`].

pub mod logic;
pub mod mcp;
