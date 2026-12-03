//! What a server asks the user in the middle of a call (`elicitation/create`): a form, put to
//! the person as the questions of `AskUserQuestion`, four at a time, or a web page to open in the
//! browser. The person who answers is the one the running call would ask; with nobody, the
//! request is declined.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use futures::future::BoxFuture;
use rmcp::model::{ElicitRequestParams, ElicitResult, ElicitationAction};
use serde_json::{Map, Value};
use tmrw_tools::{
    Answer, Approver, Inquiry, InquiryOption, InquiryQuestion, Question, Reply, Topic,
};

use crate::oauth::Browser;

/// The label of the choice that leaves an optional field out.
const SKIP: &str = "Skip";
const OPEN: &str = "Open in browser";
const DECLINE: &str = "Decline";
/// How many questions one dialog shows, and how many options a question has at most, as
/// `AskUserQuestion`.
const PER_DIALOG: usize = 4;

/// A request of a server, as the `Elicitation` and `ElicitationResult` hooks read it.
#[derive(Debug, Clone)]
pub struct ElicitationRequest {
    pub server: String,
    /// `form` or `url`.
    pub mode: &'static str,
    pub message: String,
    pub url: Option<String>,
    pub id: Option<String>,
    /// `requestedSchema` of a form.
    pub schema: Option<Value>,
}

impl ElicitationRequest {
    fn of(server: &str, request: &ElicitRequestParams) -> Self {
        let mut asked = Self {
            server: server.to_owned(),
            mode: "form",
            message: String::new(),
            url: None,
            id: None,
            schema: None,
        };
        match request {
            ElicitRequestParams::FormElicitationParams {
                message,
                requested_schema,
                ..
            } => {
                asked.message = message.clone();
                asked.schema = serde_json::to_value(requested_schema).ok();
            }
            ElicitRequestParams::UrlElicitationParams {
                message,
                url,
                elicitation_id,
                ..
            } => {
                asked.mode = "url";
                asked.message = message.clone();
                asked.url = Some(url.clone());
                asked.id = Some(elicitation_id.clone()).filter(|id| !id.is_empty());
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }
        asked
    }
}

/// An answer to a request: `accept`, `decline` or `cancel`, and what was filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct ElicitationAnswer {
    pub action: String,
    pub content: Option<Value>,
}

impl ElicitationAnswer {
    fn of(result: &ElicitResult) -> Self {
        let action = match result.action {
            ElicitationAction::Accept => "accept",
            ElicitationAction::Cancel => "cancel",
            _ => "decline",
        };
        Self {
            action: action.into(),
            content: result.content.clone(),
        }
    }

    /// The result sent to the server: an accepted form whose content does not fit `schema` is
    /// declined rather than sent wrong, and only an accepted one carries content.
    fn result(self, schema: Option<&Value>) -> ElicitResult {
        match self.action.as_str() {
            "accept" => match (schema, self.content) {
                (Some(schema), content) => {
                    let content = content.unwrap_or_else(|| Value::Object(Map::new()));
                    match fits(schema, &content) {
                        Ok(()) => result(ElicitationAction::Accept, Some(content)),
                        Err(_) => result(ElicitationAction::Decline, None),
                    }
                }
                (None, _) => result(ElicitationAction::Accept, None),
            },
            "cancel" => result(ElicitationAction::Cancel, None),
            _ => result(ElicitationAction::Decline, None),
        }
    }
}

/// What runs the `Elicitation` and `ElicitationResult` hooks: the host, which holds them.
pub trait ElicitationHooks: Send + Sync {
    /// The answer a hook of `Elicitation` gives in place of the person, if any.
    fn before<'a>(
        &'a self,
        request: &'a ElicitationRequest,
    ) -> BoxFuture<'a, Option<ElicitationAnswer>>;

    /// The answer once the `ElicitationResult` hooks have read, and may have changed, it.
    fn after<'a>(
        &'a self,
        request: &'a ElicitationRequest,
        answer: ElicitationAnswer,
    ) -> BoxFuture<'a, ElicitationAnswer>;
}

/// The answer to `request` of `server`: from a hook of `Elicitation`, or asked of `asker`; then
/// read by the hooks of `ElicitationResult`. A form's content is checked against its schema.
pub(crate) async fn elicit(
    server: &str,
    asker: Option<Arc<dyn Approver>>,
    browser: &dyn Browser,
    hooks: Option<&dyn ElicitationHooks>,
    request: ElicitRequestParams,
) -> ElicitResult {
    let asked = ElicitationRequest::of(server, &request);
    let schema = asked.schema.as_ref();
    let by_hook = match hooks {
        Some(hooks) => hooks.before(&asked).await,
        None => None,
    };
    let answered = match by_hook {
        Some(answer) => answer.result(schema),
        None => ask_person(server, asker, browser, request).await,
    };
    let answered = ElicitationAnswer::of(&answered).result(schema);
    match hooks {
        Some(hooks) => hooks
            .after(&asked, ElicitationAnswer::of(&answered))
            .await
            .result(schema),
        None => answered,
    }
}

async fn ask_person(
    server: &str,
    asker: Option<Arc<dyn Approver>>,
    browser: &dyn Browser,
    request: ElicitRequestParams,
) -> ElicitResult {
    let Some(asker) = asker else {
        return result(ElicitationAction::Decline, None);
    };
    match request {
        ElicitRequestParams::FormElicitationParams {
            message,
            requested_schema,
            ..
        } => {
            let schema = serde_json::to_value(&requested_schema).unwrap_or_default();
            form(server, &*asker, &message, &schema).await
        }
        ElicitRequestParams::UrlElicitationParams { message, url, .. } => {
            page(server, &*asker, browser, &message, &url).await
        }
        #[allow(unreachable_patterns)]
        _ => result(ElicitationAction::Decline, None),
    }
}

/// Whether `content` fits the flat schema of a form: the required fields are there, no other
/// field is, and each value has its type, its bounds and one of its choices.
fn fits(schema: &Value, content: &Value) -> Result<(), String> {
    let Some(content) = content.as_object() else {
        return Err("content must be an object".into());
    };
    let empty = Map::new();
    let properties = schema["properties"].as_object().unwrap_or(&empty);
    for name in schema["required"].as_array().into_iter().flatten() {
        if let Some(name) = name.as_str()
            && !content.contains_key(name)
        {
            return Err(format!("missing required field \"{name}\""));
        }
    }
    for (name, value) in content {
        let Some(field) = properties.get(name) else {
            return Err(format!("unknown field \"{name}\""));
        };
        fits_field(field, value).map_err(|why| format!("field \"{name}\": {why}"))?;
    }
    Ok(())
}

/// Whether `text` reads as `YYYY-MM-DD`.
fn is_date(text: &str) -> bool {
    let parts = text.split('-').collect::<Vec<_>>();
    matches!(parts.as_slice(), [year, month, day]
        if year.len() == 4 && month.len() == 2 && day.len() == 2
            && parts.iter().all(|part| part.bytes().all(|b| b.is_ascii_digit()))
            && matches!(month.parse::<u8>(), Ok(1..=12))
            && matches!(day.parse::<u8>(), Ok(1..=31)))
}

fn fits_field(field: &Value, value: &Value) -> Result<(), String> {
    if let Some(listed) = choices(field)
        && !listed.iter().any(|(choice, _)| choice == value)
    {
        return Err("not one of the choices".into());
    }
    let bound = |key: &str| field[key].as_f64();
    match field["type"].as_str() {
        Some("string") => {
            let text = value.as_str().ok_or("expected a string")?;
            let length = text.chars().count() as f64;
            if bound("minLength").is_some_and(|min| length < min)
                || bound("maxLength").is_some_and(|max| length > max)
            {
                return Err("length out of bounds".into());
            }
            let well_formed = match field["format"].as_str() {
                Some("email") => text.split_once('@').is_some_and(|(user, host)| {
                    !user.is_empty() && host.contains('.') && !text.contains(char::is_whitespace)
                }),
                Some("uri") => text.split_once("://").is_some_and(|(scheme, rest)| {
                    !scheme.is_empty() && !rest.is_empty() && !text.contains(char::is_whitespace)
                }),
                Some("date") => is_date(text),
                Some("date-time") => text.split_once('T').is_some_and(|(day, time)| {
                    is_date(day) && time.len() >= 8 && time.as_bytes()[2] == b':'
                }),
                _ => true,
            };
            if !well_formed {
                return Err(format!(
                    "not a valid {}",
                    field["format"].as_str().unwrap_or("")
                ));
            }
        }
        Some(kind @ ("number" | "integer")) => {
            let number = value.as_f64().ok_or("expected a number")?;
            if kind == "integer" && !(value.is_i64() || value.is_u64()) {
                return Err("expected an integer".into());
            }
            if bound("minimum").is_some_and(|min| number < min)
                || bound("maximum").is_some_and(|max| number > max)
            {
                return Err("out of bounds".into());
            }
        }
        Some("boolean") if !value.is_boolean() => return Err("expected a boolean".into()),
        Some("array") => {
            let items = value.as_array().ok_or("expected an array")?;
            if let Some(listed) = choices(&field["items"])
                && !items
                    .iter()
                    .all(|item| listed.iter().any(|(choice, _)| choice == item))
            {
                return Err("not one of the choices".into());
            }
            let count = items.len() as f64;
            if bound("minItems").is_some_and(|min| count < min)
                || bound("maxItems").is_some_and(|max| count > max)
            {
                return Err("number of items out of bounds".into());
            }
        }
        _ => {}
    }
    Ok(())
}

fn result(action: ElicitationAction, content: Option<Value>) -> ElicitResult {
    let mut result = ElicitResult::new(action);
    result.content = content;
    result
}

fn option(label: &str, description: &str) -> InquiryOption {
    InquiryOption {
        label: label.into(),
        description: description.into(),
        preview: None,
    }
}

/// Only a web page is opened: a server cannot have the browser run another kind of address.
fn is_web(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

async fn page(
    server: &str,
    asker: &dyn Approver,
    browser: &dyn Browser,
    message: &str,
    url: &str,
) -> ElicitResult {
    if !is_web(url) {
        return result(ElicitationAction::Decline, None);
    }
    let question = InquiryQuestion {
        question: format!("{message}\n{url}"),
        header: "Open URL".into(),
        options: vec![
            option(OPEN, "Continue in the browser"),
            option(DECLINE, "Do not open the page"),
        ],
        multi_select: false,
    };
    let Ok(inquiry) = Inquiry::form(vec![question.clone()]) else {
        return result(ElicitationAction::Decline, None);
    };
    match ask(server, asker, inquiry).await {
        Some(replies) => match replies.get(&question.question) {
            Some(Reply::Picked(picked)) if picked.iter().any(|label| label == OPEN) => {
                browser.open(url);
                result(ElicitationAction::Accept, None)
            }
            _ => result(ElicitationAction::Decline, None),
        },
        None => result(ElicitationAction::Cancel, None),
    }
}

/// The replies of the person, or `None` when they dismissed the dialog.
async fn ask(
    server: &str,
    asker: &dyn Approver,
    inquiry: Inquiry,
) -> Option<BTreeMap<String, Reply>> {
    let question = Question {
        tool: format!("{server} (MCP)"),
        agent: None,
        topic: Topic::Inquiry(inquiry),
    };
    match asker.ask(question).await {
        Answer::Replied { replies, .. } => Some(replies),
        _ => None,
    }
}

/// One field of a form, flat and primitive as the protocol wants.
struct Field {
    name: String,
    question: String,
    kind: Kind,
    required: bool,
}

enum Kind {
    /// The values and the labels the person picks one of.
    Choice(Vec<(Value, String)>),
    /// The values and the labels the person picks some of: an array.
    Several(Vec<(Value, String)>),
    Boolean,
    Integer,
    Number,
    Text,
}

/// A reply that does not fit the field: the form is declined rather than sent wrong.
struct Unfit;

/// The values and their labels: `enum` (with `enumNames`) or `oneOf`/`anyOf` of `const` and
/// `title`.
fn choices(schema: &Value) -> Option<Vec<(Value, String)>> {
    if let Some(values) = schema["enum"].as_array() {
        let names = schema["enumNames"].as_array();
        return Some(
            values
                .iter()
                .enumerate()
                .map(|(at, value)| {
                    let shown = names
                        .and_then(|names| names.get(at)?.as_str())
                        .map_or_else(|| plain(value), str::to_owned);
                    (value.clone(), shown)
                })
                .collect(),
        );
    }
    let listed = schema["oneOf"]
        .as_array()
        .or_else(|| schema["anyOf"].as_array())?;
    Some(
        listed
            .iter()
            .map(|choice| {
                let value = choice["const"].clone();
                let shown = choice["title"]
                    .as_str()
                    .map_or_else(|| plain(&value), str::to_owned);
                (value, shown)
            })
            .collect(),
    )
}

impl Field {
    fn of(name: &str, schema: &Value, required: bool) -> Self {
        let text = |key: &str| schema[key].as_str().filter(|text| !text.is_empty());
        let label = text("title").unwrap_or(name);
        let mut question = match text("description") {
            Some(description) => format!("{label}: {description}"),
            None => label.to_owned(),
        };
        let kind = match schema["type"].as_str() {
            Some("array") => Kind::Several(choices(&schema["items"]).unwrap_or_default()),
            _ if choices(schema).is_some() => Kind::Choice(choices(schema).unwrap_or_default()),
            Some("boolean") => Kind::Boolean,
            Some("integer") => Kind::Integer,
            Some("number") => Kind::Number,
            _ => Kind::Text,
        };
        // Too many choices to show: the person writes one, from the list.
        if let Kind::Choice(listed) | Kind::Several(listed) = &kind
            && listed.len() > PER_DIALOG
        {
            let labels = listed.iter().map(|(_, label)| label.as_str());
            question.push_str(&format!(
                "\nChoices: {}",
                labels.collect::<Vec<_>>().join(", ")
            ));
        }
        if let Some(default) = schema.get("default") {
            question.push_str(&format!(" (default: {})", plain(default)));
        }
        Self {
            name: name.to_owned(),
            question,
            kind,
            required,
        }
    }

    /// The question the person answers: the choices, Yes and No, or a text to write; an optional
    /// field may be skipped.
    fn question(&self) -> InquiryQuestion {
        let mut options = match &self.kind {
            Kind::Choice(listed) | Kind::Several(listed) if listed.len() <= PER_DIALOG => {
                listed.iter().map(|(_, label)| option(label, "")).collect()
            }
            Kind::Boolean => vec![option("Yes", ""), option("No", "")],
            _ => Vec::new(),
        };
        if !self.required && options.len() < PER_DIALOG {
            options.push(option(SKIP, ""));
        }
        let mut header = self.name.chars().take(12).collect::<String>();
        if header.is_empty() {
            header = "Field".into();
        }
        InquiryQuestion {
            question: self.question.clone(),
            header,
            options,
            multi_select: matches!(self.kind, Kind::Several(_)),
        }
    }

    /// The value of a reply; `Ok(None)` for a field left out.
    fn value(&self, reply: &Reply) -> Result<Option<Value>, Unfit> {
        let given = match reply {
            Reply::Picked(picked) => picked.clone(),
            Reply::Wrote(text) => text.split(',').map(|part| part.trim().to_owned()).collect(),
        };
        if !self.required && given.iter().any(|label| label == SKIP) {
            return Ok(None);
        }
        let one = match given.as_slice() {
            [one] => Some(one.as_str()),
            _ => None,
        };
        let pick = |listed: &[(Value, String)], given: &str| {
            listed
                .iter()
                .find(|(value, label)| label == given || plain(value) == given)
                .map(|(value, _)| value.clone())
        };
        let written = match reply {
            Reply::Wrote(text) => Some(text.trim()),
            Reply::Picked(_) => one,
        };
        let value = match &self.kind {
            Kind::Choice(listed) => one.and_then(|given| pick(listed, given)),
            Kind::Several(listed) => given
                .iter()
                .map(|given| pick(listed, given))
                .collect::<Option<Vec<_>>>()
                .map(Value::Array),
            Kind::Boolean => match one.map(str::to_lowercase).as_deref() {
                Some("yes" | "true" | "y") => Some(Value::Bool(true)),
                Some("no" | "false" | "n") => Some(Value::Bool(false)),
                _ => None,
            },
            Kind::Integer => written
                .and_then(|text| text.parse::<i64>().ok())
                .map(Value::from),
            Kind::Number => written
                .and_then(|text| text.parse::<f64>().ok())
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number),
            Kind::Text => written.map(|text| Value::String(text.to_owned())),
        };
        value.map(Some).ok_or(Unfit)
    }
}

/// A value as the person reads it: a string without its quotes.
fn plain(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

async fn form(server: &str, asker: &dyn Approver, message: &str, schema: &Value) -> ElicitResult {
    let required = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let properties = schema["properties"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut fields = properties
        .iter()
        .map(|(name, field)| Field::of(name, field, required.contains(&name.as_str())))
        .collect::<Vec<_>>();
    if fields.is_empty() {
        // Nothing to fill: a confirmation.
        fields.push(Field {
            name: String::new(),
            question: String::new(),
            kind: Kind::Boolean,
            required: true,
        });
    }
    // The message heads the first question; the texts key the answers, so each is made unique.
    let mut seen = HashSet::new();
    for (at, field) in fields.iter_mut().enumerate() {
        if at == 0 {
            field.question = match field.question.is_empty() {
                true => message.to_owned(),
                false => format!("{message}\n\n{}", field.question),
            };
        }
        if !seen.insert(field.question.clone()) {
            field.question = format!("{} ({})", field.question, field.name);
            seen.insert(field.question.clone());
        }
    }
    let Some(content) = ask_fields(server, asker, &fields).await else {
        return result(ElicitationAction::Cancel, None);
    };
    let Ok(content) = content else {
        return result(ElicitationAction::Decline, None);
    };
    if properties.is_empty() {
        return match content.get("") {
            Some(Value::Bool(true)) => {
                result(ElicitationAction::Accept, Some(Value::Object(Map::new())))
            }
            _ => result(ElicitationAction::Decline, None),
        };
    }
    let complete = fields
        .iter()
        .all(|field| !field.required || content.contains_key(&field.name));
    match complete {
        true => result(ElicitationAction::Accept, Some(Value::Object(content))),
        false => result(ElicitationAction::Decline, None),
    }
}

/// The values the person gave, dialog after dialog: `None` when they dismissed one, `Err` when a
/// reply does not fit its field.
async fn ask_fields(
    server: &str,
    asker: &dyn Approver,
    fields: &[Field],
) -> Option<Result<Map<String, Value>, Unfit>> {
    let mut content = Map::new();
    for batch in fields.chunks(PER_DIALOG) {
        let questions = batch.iter().map(Field::question).collect::<Vec<_>>();
        let Ok(inquiry) = Inquiry::form(questions) else {
            return Some(Err(Unfit));
        };
        let replies = ask(server, asker, inquiry).await?;
        for field in batch {
            let Some(reply) = replies.get(&field.question) else {
                continue;
            };
            match field.value(reply) {
                Ok(Some(value)) => {
                    content.insert(field.name.clone(), value);
                }
                Ok(None) => {}
                Err(unfit) => return Some(Err(unfit)),
            }
        }
    }
    Some(Ok(content))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_long_list_is_written_from_the_choices_and_several_picks_make_an_array() {
        let colors = json!({ "type": "string", "enum": ["a", "b", "c", "d", "e"] });
        let field = Field::of("color", &colors, true);
        assert!(
            field.question.ends_with("\nChoices: a, b, c, d, e"),
            "{}",
            field.question
        );
        assert!(field.question().options.is_empty());
        assert!(matches!(field.value(&Reply::Wrote("e".into())), Ok(Some(value)) if value == "e"));
        assert!(field.value(&Reply::Wrote("z".into())).is_err());

        let tags = json!({ "type": "array", "items": { "enum": ["x", "y"] } });
        let field = Field::of("tags", &tags, false);
        let asked = field.question();
        assert!(asked.multi_select);
        assert_eq!(asked.options.len(), 3);
        let picked = field.value(&Reply::Picked(vec!["x".into(), "y".into()]));
        assert!(matches!(picked, Ok(Some(value)) if value == json!(["x", "y"])));
        assert!(matches!(
            field.value(&Reply::Picked(vec![SKIP.into()])),
            Ok(None)
        ));
        assert!(!is_web("file:///etc/passwd") && is_web("https://example.test"));
    }
}
