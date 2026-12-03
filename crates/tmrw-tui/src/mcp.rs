//! What `/mcp` and `@server:resource` act on: the MCP servers of the host.

use futures::future::BoxFuture;

/// The MCP servers of the host, for `/mcp` and the resources a prompt mentions.
pub trait McpServers: Send + Sync {
    /// Runs `/mcp <args>`: the list of the servers, or `reconnect`, `enable` or `disable` of one
    /// server or `all`. The host reports the answer as an update.
    fn command(&self, args: String);

    /// The resource `uri` of `server`, or why it cannot be read; `None` when no server has that
    /// name.
    fn read_resource(
        &self,
        server: String,
        uri: String,
    ) -> BoxFuture<'static, Option<Result<String, String>>>;

    /// The resources the `@` menu offers, `server:uri` with their names, as last listed: the
    /// host lists them again in the background, so the menu never waits.
    fn resources(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

impl std::fmt::Debug for dyn McpServers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("McpServers")
    }
}
