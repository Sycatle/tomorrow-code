//! What a tool call returns to the model: the content blocks as text, within the output limits.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use rmcp::model::{CallToolResult, ContentBlock, ResourceContents};

/// Claude Code's default of `MAX_MCP_OUTPUT_TOKENS`.
pub const DEFAULT_MAX_TOKENS: usize = 25_000;
/// Over this many characters the output goes to a file, whatever its token count.
const FILE_CHARS: usize = 50_000;
const PREVIEW_CHARS: usize = 2_000;
/// No tokenizer here: four characters per token, the usual estimate for English and code.
const CHARS_PER_TOKEN: usize = 4;

/// The result as the text of a `tool_result`, and whether the server flagged it as an error.
pub fn render(result: &CallToolResult) -> (String, bool) {
    let mut parts = result
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text(text) => text.text.clone(),
            ContentBlock::Image(image) => format!(
                "[Image {}, {} bytes of base64 data not shown]",
                image.mime_type,
                image.data.len()
            ),
            ContentBlock::Audio(audio) => format!(
                "[Audio {}, {} bytes of base64 data not shown]",
                audio.mime_type,
                audio.data.len()
            ),
            ContentBlock::Resource(embedded) => match &embedded.resource {
                ResourceContents::TextResourceContents { text, .. } => text.clone(),
                ResourceContents::BlobResourceContents { uri, mime_type, .. } => format!(
                    "[Resource {uri}{} is binary and not shown]",
                    mime_type
                        .as_ref()
                        .map(|mime| format!(" ({mime})"))
                        .unwrap_or_default()
                ),
                _ => "[Resource of a type tmrw does not read]".into(),
            },
            ContentBlock::ResourceLink(link) => {
                format!("[Resource link {}: {}]", link.name, link.uri)
            }
            _ => "[Content of a type tmrw does not read]".into(),
        })
        .collect::<Vec<_>>();
    if parts.is_empty()
        && let Some(structured) = &result.structured_content
    {
        parts.push(structured.to_string());
    }
    let text = match parts.join("\n") {
        text if text.is_empty() => "(No output)".to_string(),
        text => text,
    };
    (text, result.is_error == Some(true))
}

/// Text over `max_tokens` (estimated), or over 50 000 characters, is written in full to a file:
/// the model gets a preview, the path and what to do next.
pub async fn limit(text: String, max_tokens: usize) -> String {
    let chars = text.chars().count();
    let tokens = chars.div_ceil(CHARS_PER_TOKEN);
    if chars <= FILE_CHARS && tokens <= max_tokens {
        return text;
    }
    let advice = "To get less, call the tool again with narrower arguments (filters, a page or \
                  limit parameter, fewer fields)";
    match save(&text).await {
        Ok(path) => format!(
            "{}\n\n[MCP output is {chars} characters (about {tokens} tokens), over the limit of \
             {max_tokens} tokens or {FILE_CHARS} characters: only the first {PREVIEW_CHARS} \
             characters are shown. The full output is saved in {}. Read it with Read (offset and \
             limit) or search it with Grep. {advice}.]",
            text.chars().take(PREVIEW_CHARS).collect::<String>(),
            path.display()
        ),
        Err(error) => format!(
            "{}\n\n[MCP output is {chars} characters (about {tokens} tokens), over the limit of \
             {max_tokens} tokens: it is cut at the limit and the full output could not be saved \
             ({error}). {advice}.]",
            text.chars()
                .take(max_tokens.saturating_mul(CHARS_PER_TOKEN).min(FILE_CHARS))
                .collect::<String>()
        ),
    }
}

async fn save(text: &str) -> std::io::Result<PathBuf> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("tmrw-{}", std::process::id()));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    // The output may hold data the server holds back from other users.
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    let path = dir.join(format!(
        "mcp-output-{}.txt",
        COUNTER.fetch_add(1, Ordering::Relaxed) + 1
    ));
    tokio::fs::write(&path, text).await?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_blocks_become_text_and_errors_are_flagged() {
        let ok = CallToolResult::success(vec![
            ContentBlock::text("first"),
            ContentBlock::image("AAAA", "image/png"),
        ]);
        assert_eq!(
            render(&ok),
            (
                "first\n[Image image/png, 4 bytes of base64 data not shown]".into(),
                false
            )
        );
        let failed = CallToolResult::error(vec![ContentBlock::text("boom")]);
        assert_eq!(render(&failed), ("boom".into(), true));
        assert_eq!(render(&CallToolResult::success(vec![])).0, "(No output)");
    }

    #[tokio::test]
    async fn small_output_is_untouched_and_large_output_goes_to_a_file() {
        assert_eq!(limit("short".into(), DEFAULT_MAX_TOKENS).await, "short");

        // 60 000 characters is 15 000 tokens: under the token limit, over the file limit.
        let large = "x".repeat(60_000);
        let limited = limit(large.clone(), DEFAULT_MAX_TOKENS).await;
        let path = limited
            .split("saved in ")
            .nth(1)
            .and_then(|rest| rest.split(". Read it").next())
            .unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), large);
        assert!(limited.len() < 3_000, "{}", limited.len());
        assert!(limited.contains("narrower arguments"));

        // Over the token limit, even though under the file limit.
        let limited = limit("y".repeat(20_000), 1_000).await;
        assert!(
            limited.contains("over the limit of 1000 tokens"),
            "{limited}"
        );
    }
}
