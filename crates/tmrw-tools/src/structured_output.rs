use futures::future::BoxFuture;
use jsonschema::Validator;
use serde_json::Value;
use tmrw_provider::ToolSpec;

use crate::Tool;

/// What the model reads when its output matches the schema, as in Claude Code.
const ACCEPTED: &str = "Structured output provided successfully";

/// The tool through which the model gives its final answer in the shape of a JSON Schema
/// (`--json-schema`). A call whose input matches the schema ends the turn; one that does not is
/// an error the model reads, so that it can call again.
pub struct StructuredOutput {
    schema: Value,
    validator: Validator,
}

impl StructuredOutput {
    pub const NAME: &str = "StructuredOutput";

    /// # Errors
    /// Why `schema` cannot be used, to follow the name of the option: it is not a valid JSON
    /// Schema, or it does not describe an object, which a tool input always is.
    pub fn new(schema: Value) -> Result<Self, String> {
        let validator = jsonschema::validator_for(&schema)
            .map_err(|error| format!("is not a valid JSON Schema: {error}"))?;
        if schema.get("type").and_then(Value::as_str) != Some("object") {
            return Err(
                "must describe an object, with \"type\": \"object\" at its root: the model gives \
                 the output as the input of a tool, which is always an object"
                    .into(),
            );
        }
        Ok(Self { schema, validator })
    }
}

impl Tool for StructuredOutput {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: Self::NAME.into(),
            description: "Use this tool to return your final response in the requested structured \
                format. You MUST call this tool exactly once at the end of your response to \
                provide the structured output."
                .into(),
            input_schema: self.schema.clone(),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            // Every error, as Claude Code reports them: `path: message`, joined by commas.
            let errors = self
                .validator
                .iter_errors(&input)
                .map(|error| {
                    let path = error.instance_path().as_str();
                    let path = if path.is_empty() { "root" } else { path };
                    format!("{path}: {error}")
                })
                .collect::<Vec<_>>();
            match errors.is_empty() {
                true => Ok(ACCEPTED.to_owned()),
                false => Err(format!(
                    "Output does not match required schema: {}",
                    errors.join(", ")
                )),
            }
        })
    }

    fn ends_turn(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn person() -> StructuredOutput {
        StructuredOutput::new(json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name"],
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_matching_input_is_accepted_and_ends_the_turn() {
        let tool = person();
        assert_eq!(tool.call(json!({ "name": "Bob" })).await.unwrap(), ACCEPTED);
        assert!(tool.ends_turn());
        assert_eq!(tool.spec().input_schema["required"], json!(["name"]));
    }

    #[tokio::test]
    async fn an_input_that_does_not_match_tells_the_model_why() {
        let error = person().call(json!({ "name": 3 })).await.unwrap_err();
        assert!(
            error.starts_with("Output does not match required schema: /name: "),
            "{error}"
        );
    }

    #[tokio::test]
    async fn every_mismatch_is_told() {
        let tool = StructuredOutput::new(json!({
            "type": "object",
            "properties": { "name": { "type": "string" }, "age": { "type": "integer" } },
        }))
        .unwrap();
        let error = tool
            .call(json!({ "name": 3, "age": "x" }))
            .await
            .unwrap_err();
        assert!(
            error.contains("/name: ") && error.contains("/age: ") && error.contains(", /"),
            "{error}"
        );
    }

    #[test]
    fn an_invalid_schema_or_one_that_is_no_object_is_refused() {
        let invalid = StructuredOutput::new(json!({ "type": "nope" }))
            .err()
            .unwrap();
        assert!(
            invalid.starts_with("is not a valid JSON Schema: "),
            "{invalid}"
        );
        let scalar = StructuredOutput::new(json!({ "type": "string" }))
            .err()
            .unwrap();
        assert!(scalar.starts_with("must describe an object"), "{scalar}");
    }
}
