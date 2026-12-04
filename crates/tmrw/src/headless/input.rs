//! What `tmrw -p` is asked: the prompt argument, or stdin read whole as a prompt or a line at a time
//! as `stream-json` messages.

use std::collections::VecDeque;
use std::io::{self, Write};

use serde_json::{Value, json};
use tmrw_provider::ImageSource;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader, Lines};
use tokio::sync::mpsc;

use super::control::Asking;
use crate::cli::InputFormat;
use crate::options::RunOptions;

pub const NO_INPUT: &str =
    "Input must be provided either through stdin or as a prompt argument when using --print";

type Reader = BufReader<Box<dyn AsyncRead + Send + Unpin>>;

/// What was piped on stdin. Nothing is read before the run asks: a `stream-json` client can wait
/// for the answer to a message before it writes the next one.
pub struct Stdin(Reader);

impl Stdin {
    pub fn new(reader: impl AsyncRead + Send + Unpin + 'static) -> Self {
        Self(BufReader::new(Box::new(reader)))
    }

    async fn read_all(mut self) -> io::Result<String> {
        let mut text = String::new();
        self.0.read_to_string(&mut text).await?;
        Ok(text)
    }
}

/// A text written ahead, as a test or a pipe gives it.
impl From<String> for Stdin {
    fn from(text: String) -> Self {
        Self::new(io::Cursor::new(text.into_bytes()))
    }
}

/// What the user asks: a text, and the images that go with it.
#[derive(Debug, PartialEq, Eq)]
pub struct Input {
    pub text: String,
    pub images: Vec<ImageSource>,
}

impl Input {
    /// Puts `text` before what the user asks: the agent's `initialPrompt`.
    pub fn prepend(&mut self, text: &str) {
        self.text = match self.text.trim().is_empty() {
            true => text.to_owned(),
            false => format!("{text}\n\n{}", self.text),
        };
    }

    fn text(text: String) -> Self {
        Self {
            text,
            images: Vec::new(),
        }
    }

    /// The `user` message of line `line_number` of a stream, as Claude Code reads them: its
    /// `content` is a text or blocks of `text` and base64 `image`.
    fn from_message(line_number: usize, value: &Value) -> Result<Self, String> {
        let invalid = |reason: &str| format!("stream-json input, line {line_number}: {reason}");
        if value["type"] != "user" {
            return Err(invalid("only messages of type \"user\" are supported"));
        }
        let mut input = Self::text(String::new());
        match &value["message"]["content"] {
            Value::String(text) => input.text.clone_from(text),
            Value::Array(blocks) => {
                let mut texts = Vec::new();
                for block in blocks {
                    match block["type"].as_str() {
                        Some("text") => texts.push(block["text"].as_str().unwrap_or_default()),
                        Some("image") => {
                            let image =
                                serde_json::from_value::<ImageSource>(block["source"].clone())
                                    .map_err(|_| invalid("an image must have a base64 source"))?;
                            image.check().map_err(|reason| invalid(&reason))?;
                            input.images.push(image);
                        }
                        other => {
                            return Err(invalid(&format!(
                                "unsupported content block {}: only text and image",
                                other.unwrap_or("without type")
                            )));
                        }
                    }
                }
                input.text = texts.join("\n");
            }
            _ => return Err(invalid("message.content must be a string or an array")),
        }
        if input.text.trim().is_empty() && input.images.is_empty() {
            return Err(NO_INPUT.into());
        }
        Ok(input)
    }
}

/// A message read from a `stream-json` stdin: what it asks, and the line as it came, which
/// `--replay-user-messages` prints back.
pub struct Request {
    pub input: Input,
    pub line: Value,
}

/// The prompts of a run, one turn each, in order.
pub enum Prompts {
    /// The prompt argument or the text of stdin: one turn, read by [`Prompts::open`].
    Single,
    /// `--input-format stream-json`: a `user` message or a `control_request` per line, read as
    /// they come; a message read while a turn runs waits in `held` for the next one.
    Stream {
        lines: Source,
        read: usize,
        held: VecDeque<Request>,
        /// The `control_request` lines read before the session started, other than `initialize`.
        controls: VecDeque<Value>,
    },
}

/// What a `stream-json` stdin gives next.
pub enum Incoming {
    Prompt(Request),
    /// A `control_request` of the SDK client: the host of the run answers it.
    Control(Value),
}

/// Where the lines of a `stream-json` stdin come from.
pub enum Source {
    /// Read when a prompt is asked for.
    Direct(Lines<Reader>),
    /// Read as they come by a task that hands the `control_response` lines to the questions of
    /// `--permission-prompt-tool stdio`, which a turn waits for, and the others here.
    Routed(mpsc::UnboundedReceiver<io::Result<String>>),
}

impl Source {
    /// `lines`, routed through `asking` when there is one.
    fn new(lines: Lines<Reader>, asking: Option<Asking>) -> Self {
        let Some(asking) = asking else {
            return Self::Direct(lines);
        };
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(route(lines, asking, sender));
        Self::Routed(receiver)
    }

    async fn next_line(&mut self) -> io::Result<Option<String>> {
        match self {
            Self::Direct(lines) => lines.next_line().await,
            Self::Routed(lines) => lines.recv().await.transpose(),
        }
    }
}

async fn route(
    mut lines: Lines<Reader>,
    asking: Asking,
    others: mpsc::UnboundedSender<io::Result<String>>,
) {
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if value["type"] == "control_response" {
                        asking.resolve(&value);
                        continue;
                    }
                    // A server the client hosts speaks at any time, a turn running or not.
                    if value["type"] == "control_request"
                        && value["request"]["subtype"] == "mcp_message"
                    {
                        asking.server_message(&value);
                        continue;
                    }
                }
                if others.send(Ok(line)).is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(error) => {
                let _ = others.send(Err(error));
                break;
            }
        }
    }
    asking.close();
}

impl Prompts {
    /// The prompts `cli` and `stdin` give, the first one read already, so that an input tmrw
    /// cannot take is refused before the session starts.
    ///
    /// # Errors
    /// A message for the user: no prompt at all, or a first message tmrw cannot take.
    /// With `asking`, the answers of the SDK client go to its questions as they come.
    pub async fn open(
        options: &mut RunOptions,
        stdin: Option<Stdin>,
        asking: Option<Asking>,
        style: Option<Value>,
        initialized: &mut Option<Value>,
        out: &mut impl Write,
    ) -> Result<(Request, Self), String> {
        if options.input_format() == InputFormat::StreamJson {
            // The prompt comes from stdin, as in `claude -p`; an argument is not read.
            let stdin = stdin.unwrap_or_else(|| Stdin::from(String::new()));
            let mut prompts = Self::Stream {
                lines: Source::new(stdin.0.lines(), asking),
                read: 0,
                held: VecDeque::new(),
                controls: VecDeque::new(),
            };
            // The SDK client opens with `initialize`, answered at once; the other requests wait
            // for the session.
            let mut early = VecDeque::new();
            let first = loop {
                match prompts.next().await?.ok_or(NO_INPUT)? {
                    Incoming::Prompt(first) => break first,
                    Incoming::Control(request) if request["request"]["subtype"] == "initialize" => {
                        options.apply_initialize(&request["request"]);
                        *initialized = Some(request["request"].clone());
                        let told = Told {
                            style: style.clone(),
                            ..Told::default()
                        };
                        initialize(&request, told, out)
                            .map_err(|error| format!("cannot write stdout: {error}"))?;
                    }
                    Incoming::Control(request) => early.push_back(request),
                }
            };
            if let Self::Stream { controls, .. } = &mut prompts {
                *controls = early;
            }
            return Ok((first, prompts));
        }
        let piped = match stdin {
            Some(stdin) if options.prompt().is_none() => Some(
                stdin
                    .read_all()
                    .await
                    .map_err(|error| format!("cannot read stdin: {error}"))?,
            ),
            _ => None,
        };
        let text = options
            .prompt()
            .map(str::to_owned)
            .or(piped)
            .filter(|prompt| !prompt.trim().is_empty())
            .ok_or(NO_INPUT)?;
        let first = Request {
            line: Value::String(text.clone()),
            input: Input::text(text),
        };
        Ok((first, Self::Single))
    }

    /// The next prompt or `control_request`; `None` once stdin is closed. Cancel-safe: a turn
    /// waits for it beside its events.
    ///
    /// # Errors
    /// A message for the user: a line that is no JSON, a message that is not a `user` one, a block
    /// other than text and base64 image, an image that cannot be sent.
    pub async fn next(&mut self) -> Result<Option<Incoming>, String> {
        if let Self::Stream { held, controls, .. } = self
            && controls.is_empty()
            && let Some(request) = held.pop_front()
        {
            return Ok(Some(Incoming::Prompt(request)));
        }
        self.read().await
    }

    /// Whether stdin is read a line at a time, and can be while a turn runs.
    pub fn streams(&self) -> bool {
        matches!(self, Self::Stream { .. })
    }

    /// The next line of stdin, the messages waiting for their turn left where they are: what a
    /// turn reads while it runs. Cancel-safe.
    ///
    /// # Errors
    /// As [`Self::next`].
    pub async fn read(&mut self) -> Result<Option<Incoming>, String> {
        match self {
            Self::Single => Ok(None),
            Self::Stream {
                lines,
                read,
                controls,
                ..
            } => {
                if let Some(request) = controls.pop_front() {
                    return Ok(Some(Incoming::Control(request)));
                }
                loop {
                    let Some(line) = lines
                        .next_line()
                        .await
                        .map_err(|error| format!("cannot read stdin: {error}"))?
                    else {
                        return Ok(None);
                    };
                    *read += 1;
                    if line.trim().is_empty() {
                        continue;
                    }
                    let value = serde_json::from_str::<Value>(&line).map_err(|error| {
                        format!("stream-json input, line {read}: not valid JSON ({error})")
                    })?;
                    if value["type"] == "control_request" {
                        return Ok(Some(Incoming::Control(value)));
                    }
                    let input = Input::from_message(*read, &value)?;
                    return Ok(Some(Incoming::Prompt(Request { input, line: value })));
                }
            }
        }
    }

    /// Keeps `request`, read while a turn ran, for the turn after it.
    pub fn hold(&mut self, request: Request) {
        if let Self::Stream { held, .. } = self {
            held.push_back(request);
        }
    }

    /// Takes the message the client sent with the uuid `uuid` out of those waiting for their
    /// turn (`cancel_async_message`); false when none waits.
    pub fn cancel(&mut self, uuid: &str) -> bool {
        let Self::Stream { held, .. } = self else {
            return false;
        };
        let before = held.len();
        held.retain(|request| request.line["uuid"] != uuid);
        held.len() != before
    }
}

/// What `initialize` tells beyond the fixed fields: the styles, the account and the models.
#[derive(Default)]
pub struct Told<'a> {
    pub style: Option<Value>,
    pub account: Option<&'a str>,
    pub model: &'a str,
    pub models: &'a [String],
}

/// Answers the `initialize` request of an SDK client with what tmrw has to tell (no slash
/// commands or agents yet).
pub fn initialize(request: &Value, told: Told<'_>, out: &mut impl Write) -> io::Result<()> {
    let mut response = json!({
        "commands": [],
        "agents": [],
        "output_style": "default",
        "available_output_styles": ["default"],
        "models": told.models.iter().map(|name| json!({
            "value": name,
            "displayName": name,
            "description": if name == told.model { "Current model" } else { "" },
        })).collect::<Vec<_>>(),
        "account": { "apiProvider": "tmrw", "tokenSource": told.account.unwrap_or("default") },
        "pid": std::process::id(),
    });
    if let (Some(Value::Object(style)), Some(fields)) = (told.style, response.as_object_mut()) {
        fields.extend(style);
    }
    respond(out, &request["request_id"], Ok(Some(response)))
}

/// Writes the `control_response` to the request `request_id`: a success, with its `response`
/// when it has one, or an error.
pub fn respond(
    out: &mut impl Write,
    request_id: &Value,
    answer: Result<Option<Value>, String>,
) -> io::Result<()> {
    let mut response = match answer {
        Ok(_) => json!({ "subtype": "success", "request_id": request_id }),
        Err(ref error) => json!({ "subtype": "error", "request_id": request_id, "error": error }),
    };
    if let Ok(Some(body)) = answer {
        response["response"] = body;
    }
    writeln!(
        out,
        "{}",
        json!({ "type": "control_response", "response": response })
    )?;
    out.flush()
}
