//! `AskUserQuestion`: questions with choices that the model puts to the person, as Claude Code
//! 2.1.330 does. The question travels through the approver of the call, like a permission
//! question; the answer comes back as [`Answer::Replied`].

use std::collections::BTreeMap;
use std::sync::OnceLock;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value;
use tmrw_provider::ToolSpec;

use crate::approval::{Answer, Inquiry, Question, Reply, Topic, ask_user, park_user};
use crate::{Tool, parse_input};

pub(crate) const NAME: &str = "AskUserQuestion";

/// The spec as Claude Code sends it.
const SPEC: &str = include_str!("specs/ask_user_question.json");

/// Asks the person; only a session with a person at the screen registers it, as `claude -p`
/// leaves it out.
#[derive(Default)]
pub struct AskUserQuestion {
    /// The model gets the paragraph of Claude Code for its generation (Opus and Sonnet 5.5).
    reserved: bool,
    /// Nobody answers at once: the questions park in the inbox.
    unattended: bool,
}

/// What the model is told when its questions park: nobody answers at once.
const UNATTENDED: &str = "\n\nNobody is at the screen: the answers arrive later, as a system \
    notification, and nothing waits for them. Mark the option you recommend in every question \
    with \"(Recommended)\" at the end of its label: it is applied for you if nobody answers in \
    time, and a question without a recommendation is never applied. Go on with what does not \
    depend on the answers.";

/// What Claude Code adds to the description for the models of generation 5.5.
const RESERVE: &str = " Reserve this for decisions where the user's answer changes what you do \
    next \u{2014} not for choices with a conventional default or facts you can verify in the \
    codebase yourself. In those cases pick the obvious option, mention it in your response, and \
    proceed.";

/// Claude Code's answer when the person refuses the dialog.
const REFUSED: &str = "The user doesn't want to proceed with this tool use. The tool use was \
    rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP what \
    you are doing and wait for the user to tell you how to proceed.";

/// What the model reads before what the person said instead, when they refuse with words ("Chat
/// about this").
const REFUSED_SAYING: &str = "The user doesn't want to proceed with this tool use. The tool use \
    was rejected (eg. if it was a file edit, the new_string was NOT written to the file). To tell \
    you how to proceed, the user said:\n";

/// What an answer left empty but annotated reads as, in Claude Code.
const NO_OPTION: &str = "(no option selected)";

/// Claude Code's answer to a question with fewer than two options, which nobody is shown.
const SINGLE_OPTION: &str = "This call included a question with fewer than 2 options, so it was \
    rejected and the person never saw it. A question with a single option has no decision in it. \
    Do not retry this call and do not invent a filler second option. Instead, state the one path \
    you were going to offer as the approach you are taking, then continue with the task. If this \
    call also contained questions with 2 to 4 options (each with distinct labels), you may re-ask \
    those questions alone in a new call.";

impl AskUserQuestion {
    pub fn new() -> Self {
        Self::default()
    }

    /// The tool as Claude Code describes it to `model`.
    pub fn for_model(model: &str) -> Self {
        Self {
            reserved: ["opus-5-5", "sonnet-5-5"]
                .iter()
                .any(|generation| model.contains(generation)),
            unattended: false,
        }
    }
}

impl AskUserQuestion {
    /// The questions of this one park in the inbox, and the model is told.
    pub fn unattended(mut self) -> Self {
        self.unattended = true;
        self
    }

    /// Claude Code's description, with the paragraph of the generation after its first sentence.
    fn description(&self, base: &str) -> String {
        let described = match (self.reserved, base.split_once('\n')) {
            (true, Some((first, rest))) => format!("{first}{RESERVE}\n{rest}"),
            _ => base.to_owned(),
        };
        match self.unattended {
            true => described + UNATTENDED,
            false => described,
        }
    }
}

#[derive(Deserialize)]
struct Input {
    questions: Vec<crate::approval::InquiryQuestion>,
}

impl Tool for AskUserQuestion {
    fn spec(&self) -> ToolSpec {
        static PARSED: OnceLock<Value> = OnceLock::new();
        let spec = PARSED.get_or_init(|| {
            serde_json::from_str(SPEC).expect("specs/ask_user_question.json is JSON")
        });
        ToolSpec {
            defer_loading: false,
            name: NAME.to_owned(),
            description: self.description(spec["description"].as_str().unwrap_or_default()),
            input_schema: spec["input_schema"].clone(),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>(NAME, input)?;
            if input
                .questions
                .iter()
                .any(|question| question.options.len() < 2)
            {
                return Err(SINGLE_OPTION.into());
            }
            let inquiry = Inquiry::new(input.questions)
                .map_err(|why| format!("InputValidationError: {why}"))?;
            let question = Question {
                tool: NAME.to_owned(),
                agent: None,
                topic: Topic::Inquiry(inquiry.clone()),
            };
            if let Some(parked) = park_user(question.clone()).await {
                return parked.map(|id| parked_text(&id));
            }
            match ask_user(question).await {
                None => Err(
                    "No one can answer questions in this session: decide with what \
                     you know, and say what you assumed."
                        .into(),
                ),
                Some(Answer::Replied { replies, notes }) => Ok(result(&inquiry, &replies, &notes)),
                // A mode to work in or an input does not answer questions: a refusal, as the host
                // makes it.
                Some(Answer::Deny {
                    instruction: Some(said),
                }) if !said.trim().is_empty() => Err(format!("{REFUSED_SAYING}{said}")),
                Some(Answer::Deny { .. } | Answer::AllowIn { .. } | Answer::Edited { .. }) => {
                    Err(REFUSED.into())
                }
                Some(Answer::Allow) => Ok("The user did not answer the questions.".into()),
            }
        })
    }
}

/// `request_user_input` of Codex: the same questions as `AskUserQuestion`, keyed by an id, with
/// the answers returned as JSON.
#[derive(Default)]
pub struct RequestUserInput {
    unattended: bool,
}

const REQUEST_NAME: &str = "request_user_input";

impl RequestUserInput {
    pub fn new() -> Self {
        Self::default()
    }

    /// The questions of this one park in the inbox, and the model is told.
    pub fn unattended(mut self) -> Self {
        self.unattended = true;
        self
    }
}

#[derive(Deserialize)]
struct RequestInput {
    questions: Vec<RequestQuestion>,
}

#[derive(Deserialize)]
struct RequestQuestion {
    id: String,
    header: String,
    question: String,
    options: Vec<RequestOption>,
}

#[derive(Deserialize)]
struct RequestOption {
    label: String,
    description: String,
}

impl Tool for RequestUserInput {
    fn spec(&self) -> ToolSpec {
        let option = serde_json::json!({
            "type": "object",
            "properties": {
                "label": {"type": "string", "description": "User-facing label (1-5 words)."},
                "description": {"type": "string", "description": "One short sentence explaining impact/tradeoff if selected."}
            },
            "required": ["label", "description"],
            "additionalProperties": false
        });
        let mut description = "Request user input for one to three short questions and wait for the \
            response. Put the recommended option first and suffix its label with \"(Recommended)\". \
            Do not include an \"Other\" option: the client adds a free-form one."
            .to_owned();
        if self.unattended {
            description.push_str(UNATTENDED);
        }
        ToolSpec {
            defer_loading: false,
            name: REQUEST_NAME.to_owned(),
            description,
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"questions": {
                    "type": "array",
                    "description": "Questions to show the user. Prefer 1 and do not exceed 3.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string", "description": "Stable identifier for mapping answers (snake_case)."},
                            "header": {"type": "string", "description": "Short header label shown in the UI (12 or fewer chars)."},
                            "question": {"type": "string", "description": "Single-sentence prompt shown to the user."},
                            "options": {"type": "array", "description": "Provide 2-3 mutually exclusive choices.", "items": option}
                        },
                        "required": ["id", "header", "question", "options"],
                        "additionalProperties": false
                    }
                }},
                "required": ["questions"],
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<RequestInput>(REQUEST_NAME, input)?;
            if input.questions.len() > 3 {
                return Err("InputValidationError: ask 1 to 3 questions".into());
            }
            let ids = input
                .questions
                .iter()
                .map(|q| (q.question.clone(), q.id.clone()))
                .collect::<BTreeMap<_, _>>();
            let inquiry = Inquiry::new(
                input
                    .questions
                    .into_iter()
                    .map(|q| crate::approval::InquiryQuestion {
                        question: q.question,
                        header: q.header,
                        multi_select: false,
                        options: q
                            .options
                            .into_iter()
                            .map(|o| crate::approval::InquiryOption {
                                label: o.label,
                                description: o.description,
                                preview: None,
                            })
                            .collect(),
                    })
                    .collect(),
            )
            .map_err(|why| format!("InputValidationError: {why}"))?;
            let question = Question {
                tool: NAME.to_owned(),
                agent: None,
                topic: Topic::Inquiry(inquiry.clone()),
            };
            if let Some(parked) = park_user(question.clone()).await {
                return parked.map(|id| parked_text(&id));
            }
            match ask_user(question).await {
                None => Err(
                    "No one can answer questions in this session: decide with what \
                     you know, and say what you assumed."
                        .into(),
                ),
                Some(Answer::Replied { replies, notes }) => {
                    let mut answers = serde_json::Map::new();
                    for (text, id) in &ids {
                        let mut given = match replies.get(text) {
                            Some(Reply::Picked(labels)) => labels.clone(),
                            Some(Reply::Wrote(said)) => vec![format!("user_note: {said}")],
                            None => Vec::new(),
                        };
                        if let Some(note) = notes.get(text).filter(|n| !n.trim().is_empty()) {
                            given.push(format!("user_note: {note}"));
                        }
                        answers.insert(id.clone(), serde_json::json!({ "answers": given }));
                    }
                    Ok(serde_json::json!({ "answers": answers }).to_string())
                }
                Some(Answer::Deny {
                    instruction: Some(said),
                }) if !said.trim().is_empty() => Err(format!("{REFUSED_SAYING}{said}")),
                Some(Answer::Deny { .. } | Answer::AllowIn { .. } | Answer::Edited { .. }) => {
                    Err(REFUSED.into())
                }
                Some(Answer::Allow) => Ok("The user did not answer the questions.".into()),
            }
        })
    }
}

/// What the call returns when the questions went to the inbox: it names the decision, and the
/// answer arrives later.
fn parked_text(id: &str) -> String {
    format!(
        "Nobody can answer now: the questions are parked as decision {id}. The answer arrives \
         later as a system notification. Go on with what does not depend on it, and do not ask \
         again."
    )
}

/// What the model is told when the decision `id` has its answer: the text of the call, had a
/// person answered at once, after a line that says who decided.
pub fn decision_text(inquiry: &Inquiry, answer: &Answer, by_delay: bool) -> String {
    let said = match answer {
        Answer::Replied { replies, notes } => result(inquiry, replies, notes),
        Answer::Deny {
            instruction: Some(said),
        } if !said.trim().is_empty() => format!("{REFUSED_SAYING}{said}"),
        _ => REFUSED.to_owned(),
    };
    match by_delay {
        true => format!("No one answered in time: the recommended options were taken. {said}"),
        false => said,
    }
}

/// What the model reads, in Claude Code's words: the answers as `"question"="answer"`, each
/// followed by the preview of the option picked and the notes of the person, and whether each one
/// is an option offered or something the person wrote.
fn result(
    inquiry: &Inquiry,
    replies: &BTreeMap<String, Reply>,
    notes: &BTreeMap<String, String>,
) -> String {
    let note = |question: &crate::approval::InquiryQuestion| {
        notes
            .get(&question.question)
            .map(|notes| notes.trim())
            .filter(|notes| !notes.is_empty())
    };
    let answered = inquiry
        .questions()
        .iter()
        .filter(|question| replies.contains_key(&question.question) || note(question).is_some())
        .collect::<Vec<_>>();
    if answered.is_empty() {
        return "The user did not answer the questions.".into();
    }
    let listed = answered
        .iter()
        .map(|question| {
            let reply = replies.get(&question.question);
            let mut parts = vec![match reply {
                Some(Reply::Picked(labels)) => {
                    format!("\"{}\"=\"{}\"", question.question, labels.join(", "))
                }
                Some(Reply::Wrote(text)) => format!("\"{}\"=\"{text}\"", question.question),
                None => format!("\"{}\"={NO_OPTION}", question.question),
            }];
            if let Some(preview) = reply.and_then(|reply| preview(question, reply)) {
                parts.push(format!("selected preview:\n{preview}"));
            }
            if let Some(notes) = note(question) {
                parts.push(format!("notes: {notes}"));
            }
            parts.join(" ")
        })
        .collect::<Vec<_>>()
        .join(", ");
    match answered.iter().all(|question| {
        note(question).is_none()
            && !matches!(replies.get(&question.question), Some(Reply::Wrote(_)))
    }) {
        true => format!(
            "Your questions have been answered: {listed}. You can now continue with these \
             answers in mind."
        ),
        false => format!(
            "The user answered: {listed}. Read the answers carefully \u{2014} they may request \
             clarification, changes, or that you not proceed \u{2014} and follow what they \
             actually say."
        ),
    }
}

/// The preview of the one option picked, when it has one: Claude Code's
/// `annotations[question].preview`.
fn preview<'a>(question: &'a crate::approval::InquiryQuestion, reply: &Reply) -> Option<&'a str> {
    let Reply::Picked(labels) = reply else {
        return None;
    };
    let [label] = labels.as_slice() else {
        return None;
    };
    question
        .options
        .iter()
        .find(|option| &option.label == label)?
        .preview
        .as_deref()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::approval::{APPROVER, Approver};

    /// Answers every question with `answer`, and keeps what it was asked.
    struct Person {
        answer: Answer,
        asked: Mutex<Vec<Question>>,
    }

    impl Approver for Person {
        fn ask(&self, question: Question) -> BoxFuture<'static, Answer> {
            self.asked.lock().unwrap().push(question);
            let answer = self.answer.clone();
            Box::pin(async move { answer })
        }
    }

    fn input() -> Value {
        json!({ "questions": [
            {
                "question": "Which library?", "header": "Library", "multiSelect": false,
                "options": [
                    { "label": "chrono (Recommended)", "description": "Mature", "preview": "chrono::DateTime" },
                    { "label": "time", "description": "Smaller" }
                ]
            },
            {
                "question": "Which targets?", "header": "Targets", "multiSelect": true,
                "options": [
                    { "label": "Linux", "description": "-" },
                    { "label": "macOS", "description": "-" }
                ]
            }
        ]})
    }

    async fn ask(answer: Answer) -> (Result<String, String>, Vec<Question>) {
        let person = Arc::new(Person {
            answer,
            asked: Mutex::default(),
        });
        let result = APPROVER
            .scope(person.clone(), AskUserQuestion::new().call(input()))
            .await;
        let asked = std::mem::take(&mut *person.asked.lock().unwrap());
        (result, asked)
    }

    fn replies(pairs: &[(&str, Reply)]) -> Answer {
        Answer::Replied {
            replies: pairs
                .iter()
                .map(|(question, reply)| ((*question).to_owned(), reply.clone()))
                .collect(),
            notes: BTreeMap::new(),
        }
    }

    fn picked(labels: &[&str]) -> Reply {
        Reply::Picked(labels.iter().map(|label| (*label).to_owned()).collect())
    }

    #[tokio::test]
    async fn the_person_gets_the_questions_and_the_model_their_answers() {
        let (result, asked) = ask(replies(&[
            ("Which library?", picked(&["time"])),
            ("Which targets?", picked(&["Linux", "macOS"])),
        ]))
        .await;
        assert_eq!(
            result.unwrap(),
            "Your questions have been answered: \"Which library?\"=\"time\", \"Which \
             targets?\"=\"Linux, macOS\". You can now continue with these answers in mind."
        );
        let Topic::Inquiry(inquiry) = &asked[0].topic else {
            panic!("{:?}", asked[0].topic)
        };
        assert_eq!(inquiry.questions().len(), 2);
        assert!(inquiry.questions()[1].multi_select);
        assert_eq!(asked[0].tool, "AskUserQuestion");
    }

    #[tokio::test]
    async fn the_notes_and_the_preview_picked_go_with_the_answer_in_claude_codes_words() {
        let Answer::Replied { replies, .. } = replies(&[
            ("Which library?", picked(&["chrono (Recommended)"])),
            ("Which targets?", picked(&["Linux"])),
        ]) else {
            unreachable!()
        };
        let notes = BTreeMap::from([("Which targets?".to_owned(), "and the CI".to_owned())]);
        let (result, _) = ask(Answer::Replied { replies, notes }).await;
        assert_eq!(
            result.unwrap(),
            "The user answered: \"Which library?\"=\"chrono (Recommended)\" selected \
             preview:\nchrono::DateTime, \"Which targets?\"=\"Linux\" notes: and the CI. Read \
             the answers carefully \u{2014} they may request clarification, changes, or that you \
             not proceed \u{2014} and follow what they actually say."
        );
    }

    #[tokio::test]
    async fn a_note_without_an_answer_reads_no_option_selected() {
        let notes = BTreeMap::from([("Which targets?".to_owned(), "ask the CI".to_owned())]);
        let answer = Answer::Replied {
            replies: BTreeMap::new(),
            notes,
        };
        let (result, _) = ask(answer).await;
        assert!(result.unwrap().starts_with(
            "The user answered: \"Which targets?\"=(no option selected) notes: ask the CI."
        ));
    }

    #[tokio::test]
    async fn an_answer_of_their_own_is_to_be_read_carefully_and_none_is_said() {
        let (result, _) = ask(replies(&[(
            "Which library?",
            Reply::Wrote("neither, use std".into()),
        )]))
        .await;
        assert!(
            result
                .unwrap()
                .starts_with("The user answered: \"Which library?\"=\"neither, use std\". Read")
        );
        let (result, _) = ask(Answer::Deny { instruction: None }).await;
        assert!(result.unwrap_err().contains("STOP what you are doing"));
        let (result, _) = ask(Answer::Allow).await;
        assert_eq!(result.unwrap(), "The user did not answer the questions.");
    }

    #[tokio::test]
    async fn without_a_person_the_model_decides_and_bad_questions_are_refused() {
        let result = AskUserQuestion::new().call(input()).await;
        assert!(result.unwrap_err().starts_with("No one can answer"));
        let one_option = json!({ "questions": [{
            "question": "Q?", "header": "H", "multiSelect": false,
            "options": [{ "label": "a", "description": "-" }]
        }]});
        let error = AskUserQuestion::new().call(one_option).await.unwrap_err();
        assert!(
            error.contains("do not invent a filler second option"),
            "{error}"
        );
        let twice = json!({ "questions": [
            { "question": "Q?", "header": "H", "multiSelect": false,
              "options": [{ "label": "a", "description": "-" }, { "label": "a", "description": "-" }] }
        ]});
        let error = AskUserQuestion::new().call(twice).await.unwrap_err();
        assert!(
            error.starts_with("InputValidationError: Question texts must be unique"),
            "{error}"
        );
    }

    #[test]
    fn the_models_of_generation_5_5_get_claude_codes_paragraph() {
        let plain = AskUserQuestion::for_model("claude-sonnet-4-5")
            .spec()
            .description;
        let reserved = AskUserQuestion::for_model("claude-opus-5-5")
            .spec()
            .description;
        assert!(!plain.contains("Reserve this for decisions"));
        assert!(reserved.contains("genuinely the user's to make: one you cannot resolve from the request, the code, or sensible defaults. Reserve this for decisions"));
    }

    #[test]
    fn the_spec_is_claude_codes() {
        let spec = AskUserQuestion::new().spec();
        assert_eq!(spec.input_schema["required"], json!(["questions"]));
        assert!(
            spec.description
                .starts_with("Use this tool only when you are blocked")
        );
    }
}
