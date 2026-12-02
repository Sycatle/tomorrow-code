//! What `/mcp` acts on: the MCP servers of the host.

/// The MCP servers of the host, for `/mcp`.
pub trait McpServers: Send + Sync {
    /// Runs `/mcp <args>`: the list of the servers, or `reconnect`, `enable` or `disable` of one
    /// server or `all`. The host reports the answer as an update.
    fn command(&self, args: String);
}

impl std::fmt::Debug for dyn McpServers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("McpServers")
    }
}
