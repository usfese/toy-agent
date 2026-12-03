use serde_json::Value;

#[derive(Debug, Clone)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub trait Tool {
    fn name(&self) -> &str;
    fn definition(&self) -> ToolDefinition;
    /// Execute without human approval only when the tool can safely do so.
    /// `None` requests the ordinary approval path; `Some` is the completed operation.
    fn try_execute_without_approval(&self, _arguments: &Value) -> Option<anyhow::Result<String>> {
        None
    }
    fn execute(&self, arguments: &Value) -> anyhow::Result<String>;
}
