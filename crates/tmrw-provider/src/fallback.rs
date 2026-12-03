//! `--fallback-model`: the models a request goes to, in order, when the one it names is busy or
//! unavailable, as Claude Code does. A decorator of any adapter: the fallbacks are served by the
//! same provider.

use std::sync::Arc;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};

use crate::{
    Capabilities, Compacted, ContentBlock, Effort, ErrorKind, ModelFallback, Provider,
    ProviderError, Request, StreamEvent, SystemNotice,
};

/// A provider whose requests move on to the next fallback model when the one before is
/// overloaded or fails on the server side before it streams anything. Each request starts on the
/// model it names: the main model is tried again every time.
pub struct FallbackProvider {
    inner: Arc<dyn Provider>,
    models: Arc<[String]>,
}

impl FallbackProvider {
    pub fn new(inner: Arc<dyn Provider>, models: Vec<String>) -> Self {
        Self {
            inner,
            models: models.into(),
        }
    }

    /// Whether the model of a request that failed so should give way to the next one.
    fn gives_way(error: &ProviderError) -> bool {
        matches!(error.kind, ErrorKind::Overloaded | ErrorKind::Server)
    }
}

impl Provider for FallbackProvider {
    /// The events that come before the answer (account moves, declined betas) are kept aside
    /// while the answer of a model is awaited, and given back ahead of the stream that answers,
    /// after a [`StreamEvent::ModelFallback`] when that is a fallback model.
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let inner = self.inner.clone();
        let models = self.models.clone();
        let opened = async move {
            let mut before = Vec::new();
            let mut model = request.model.clone();
            let mut events = inner.stream(request.clone());
            let mut fallbacks = models.iter();
            loop {
                let first = loop {
                    match events.next().await {
                        Some(Ok(event)) if !event.answers() => before.push(Ok(event)),
                        first => break first,
                    }
                };
                let next = match &first {
                    Some(Err(error)) if Self::gives_way(error) => fallbacks.next(),
                    _ => None,
                };
                let Some(fallback) = next else {
                    let answered = first.as_ref().is_some_and(Result::is_ok);
                    let served = (answered && model != request.model).then(|| {
                        Ok(StreamEvent::ModelFallback(ModelFallback {
                            from: request.model.clone(),
                            to: model.clone(),
                            reason: "the models before it were busy or unavailable".into(),
                        }))
                    });
                    return stream::iter(before)
                        .chain(stream::iter(served))
                        .chain(stream::iter(first))
                        .chain(events)
                        .boxed();
                };
                if let Some(Err(error)) = &first {
                    tracing::warn!(%model, %fallback, %error, "falling back to another model");
                }
                model.clone_from(fallback);
                events = inner.stream(Request {
                    model: fallback.clone(),
                    ..request.clone()
                });
            }
        };
        stream::once(opened).flatten().boxed()
    }

    fn capabilities(&self, model: &str) -> Capabilities {
        self.inner.capabilities(model)
    }

    fn effort_update(&self, model: &str, effort: Effort) -> Option<ContentBlock> {
        self.inner.effort_update(model, effort)
    }

    fn effort_notice(&self, model: &str, effort: Effort) -> Option<SystemNotice> {
        self.inner.effort_notice(model, effort)
    }

    fn efforts(&self, model: &str) -> Vec<Effort> {
        self.inner.efforts(model)
    }

    fn fast_mode(&self, model: &str) -> bool {
        self.inner.fast_mode(model)
    }

    fn compact(&self, request: Request) -> BoxFuture<'static, Result<Compacted, ProviderError>> {
        self.inner.compact(request)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::AccountSwitch;

    /// Answers each request with an account move, then the outcome its model is given, and notes
    /// the models asked.
    struct Scripted {
        failing: Vec<(&'static str, ErrorKind)>,
        asked: Mutex<Vec<String>>,
    }

    impl Provider for Scripted {
        fn stream(
            &self,
            request: Request,
        ) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
            self.asked.lock().unwrap().push(request.model.clone());
            let switch = Ok(StreamEvent::AccountSwitch(AccountSwitch {
                provider: "anthropic".into(),
                from: request.model.clone(),
                to: "b".into(),
                reason: "window exhausted".into(),
            }));
            let outcome = match self
                .failing
                .iter()
                .find(|(model, _)| *model == request.model)
            {
                Some((_, kind)) => Err(ProviderError {
                    kind: *kind,
                    message: "no".into(),
                }),
                None => Ok(StreamEvent::TextDelta {
                    text: request.model,
                }),
            };
            stream::iter([switch, outcome]).boxed()
        }
    }

    async fn run(failing: Vec<(&'static str, ErrorKind)>) -> (Vec<String>, Vec<String>) {
        let inner = Arc::new(Scripted {
            failing,
            asked: Mutex::default(),
        });
        let provider = FallbackProvider::new(inner.clone(), vec!["second".into(), "third".into()]);
        let request = Request {
            model: "main".into(),
            ..Request::default()
        };
        let events = provider
            .stream(request)
            .map(|event| match event {
                Ok(StreamEvent::TextDelta { text }) => text,
                Ok(StreamEvent::AccountSwitch(switch)) => format!("switch {}", switch.from),
                Ok(StreamEvent::ModelFallback(fallback)) => {
                    format!("fallback {} to {}", fallback.from, fallback.to)
                }
                Ok(other) => format!("{other:?}"),
                Err(error) => format!("error {:?}", error.kind),
            })
            .collect()
            .await;
        let asked = inner.asked.lock().unwrap().clone();
        (asked, events)
    }

    #[tokio::test]
    async fn a_busy_model_gives_way_and_the_events_before_its_error_are_kept() {
        let (asked, events) = run(vec![
            ("main", ErrorKind::Overloaded),
            ("second", ErrorKind::Server),
        ])
        .await;
        assert_eq!(asked, ["main", "second", "third"]);
        assert_eq!(
            events,
            [
                "switch main",
                "switch second",
                "switch third",
                "fallback main to third",
                "third"
            ]
        );
    }

    #[tokio::test]
    async fn an_answering_model_or_another_error_stays() {
        let (asked, events) = run(Vec::new()).await;
        assert_eq!(asked, ["main"]);
        assert_eq!(events, ["switch main", "main"]);

        let (asked, events) = run(vec![("main", ErrorKind::Auth)]).await;
        assert_eq!(asked, ["main"]);
        assert_eq!(events, ["switch main", "error Auth"]);
    }

    #[tokio::test]
    async fn the_error_of_the_last_fallback_is_the_answer() {
        let (asked, events) = run(vec![
            ("main", ErrorKind::Overloaded),
            ("second", ErrorKind::Overloaded),
            ("third", ErrorKind::Overloaded),
        ])
        .await;
        assert_eq!(asked, ["main", "second", "third"]);
        assert_eq!(events.last().unwrap(), "error Overloaded");
        assert!(!events.iter().any(|event| event.starts_with("fallback")));
    }
}
