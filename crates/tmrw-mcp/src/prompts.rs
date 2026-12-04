//! The prompts of the servers, which the user runs as `/mcp__<server>__<prompt> args`, as in
//! Claude Code: the arguments go to the prompt in the order it declares them.

use rmcp::model::{ContentBlock, GetPromptRequestParams, JsonObject, Prompt, ResourceContents};
use serde_json::Value;

use crate::manager::Roster;
use crate::tool::normalize;

/// A prompt the user can run, as `/` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptCommand {
    /// `mcp__<server>__<prompt>`.
    pub name: String,
    pub description: String,
    /// The names of its arguments, in order.
    pub arguments: Vec<String>,
}

fn command_name(server: &str, prompt: &str) -> String {
    format!("mcp__{}__{prompt}", normalize(server))
}

impl Roster {
    /// The prompts of the connected servers, by name.
    pub fn prompt_commands(&self) -> Vec<PromptCommand> {
        let mut commands = self
            .each()
            .flat_map(|server| {
                server
                    .prompts()
                    .into_iter()
                    .map(move |prompt| PromptCommand {
                        name: command_name(server.name(), &prompt.name),
                        description: prompt.description.clone().unwrap_or_default(),
                        arguments: names(&prompt),
                    })
            })
            .collect::<Vec<_>>();
        commands.sort_by(|a, b| a.name.cmp(&b.name));
        commands
    }

    /// Whether `name` is the command of a prompt.
    pub fn knows_prompt(&self, name: &str) -> bool {
        self.find_prompt(name).is_some()
    }

    /// Runs `/name args`: the prompt the model gets, or why it cannot run (Claude Code's
    /// texts). `None` when `text` names no prompt.
    pub async fn run_prompt(&self, text: &str) -> Option<Result<String, String>> {
        let rest = text.trim_start().strip_prefix('/')?;
        let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let (server, prompt) = self.find_prompt(name)?;
        Some(self.get(&server, &prompt, name, args).await)
    }

    fn find_prompt(&self, name: &str) -> Option<(String, Prompt)> {
        self.each().find_map(|server| {
            server
                .prompts()
                .into_iter()
                .find(|prompt| command_name(server.name(), &prompt.name) == name)
                .map(|prompt| (server.name().to_owned(), prompt))
        })
    }

    async fn get(
        &self,
        server: &str,
        prompt: &Prompt,
        command: &str,
        args: &str,
    ) -> Result<String, String> {
        let given = args.split_whitespace().collect::<Vec<_>>();
        let declared = prompt.arguments.clone().unwrap_or_default();
        let missing = declared
            .iter()
            .enumerate()
            .filter(|(index, argument)| {
                argument.required == Some(true) && given.get(*index).is_none()
            })
            .map(|(_, argument)| argument.name.as_str())
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            let noun = if missing.len() == 1 {
                "argument"
            } else {
                "arguments"
            };
            return Err(format!(
                "Missing required {noun}: {}. Usage: /{command} {}",
                missing.join(", "),
                names(prompt).join(" ")
            ));
        }
        let arguments = declared
            .iter()
            .zip(&given)
            .map(|(argument, value)| (argument.name.clone(), Value::from(*value)))
            .collect::<JsonObject>();
        let failed = |why: String| format!("Error running command '{}': {why}", prompt.name);
        let peer = self
            .server(server)
            .ok_or_else(|| failed("the server is gone".into()))?
            .peer_on_use()
            .await
            .map_err(failed)?;
        let got = peer
            .get_prompt(GetPromptRequestParams::new(&prompt.name).with_arguments(arguments))
            .await
            .map_err(|error| failed(error.to_string()))?;
        let parts = got
            .messages
            .iter()
            .filter_map(|message| text_of(&message.content))
            .collect::<Vec<_>>();
        Ok(parts.join("\n\n"))
    }
}

fn names(prompt: &Prompt) -> Vec<String> {
    prompt
        .arguments
        .iter()
        .flatten()
        .map(|argument| argument.name.clone())
        .collect()
}

/// What the model reads of a message: its text, or the text of the resource it embeds. An image
/// or a sound is named, not sent.
fn text_of(content: &ContentBlock) -> Option<String> {
    match content {
        ContentBlock::Text(text) => Some(text.text.clone()),
        ContentBlock::Resource(embedded) => match &embedded.resource {
            ResourceContents::TextResourceContents { text, .. } => Some(text.clone()),
            other => Some(format!("[binary resource {}]", uri_of(other))),
        },
        ContentBlock::ResourceLink(resource) => Some(format!("[resource {}]", resource.uri)),
        ContentBlock::Image(_) => Some("[image]".into()),
        ContentBlock::Audio(_) => Some("[audio]".into()),
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

fn uri_of(contents: &ResourceContents) -> &str {
    match contents {
        ResourceContents::TextResourceContents { uri, .. }
        | ResourceContents::BlobResourceContents { uri, .. } => uri,
        #[allow(unreachable_patterns)]
        _ => "",
    }
}
