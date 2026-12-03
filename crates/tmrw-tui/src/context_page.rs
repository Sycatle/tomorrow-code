//! The text of `/context`: how the request divides, and what the prompt cache did (ADR 0018).

use std::fmt;

use tmrw_core::{Action, Autocompact, Candidate, ContextReport, Decision};

/// A [`ContextReport`] as the pager shows it, for the session on `model`: the lifetimes of the
/// cache entries are the ones of its provider.
pub(crate) struct ContextPage<'a> {
    pub(crate) report: &'a ContextReport,
    pub(crate) model: &'a str,
    /// `/context all`: the sections that fold by default show whole.
    pub(crate) all: bool,
}

/// The decisions of the cost model a folded page shows, the latest.
const FOLDED_DECISIONS: usize = 3;

/// A lifetime in seconds: `30 min`, `12 h`.
fn lifetime(secs: u64) -> String {
    if secs >= 3_600 && secs.is_multiple_of(3_600) {
        format!("{} h", secs / 3_600)
    } else {
        format!("{} min", secs / 60)
    }
}

/// `1234567` as `1 234 567`.
fn grouped(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(digit);
    }
    out
}

fn percent(rate: Option<f64>) -> String {
    rate.map_or_else(|| "n/a".into(), |rate| format!("{:.0} %", rate * 100.0))
}

impl fmt::Display for ContextPage<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ContextReport {
            window,
            measured,
            parts,
            cache,
            bounded,
            quality,
            autocompact,
            decisions,
            plugins,
        } = self.report;
        let model = self.model;
        let estimated = parts.total();
        writeln!(f, "Window: {} tokens", grouped(*window))?;
        writeln!(
            f,
            "Autocompact: {}, quality zone from {} tokens",
            match autocompact {
                Autocompact::Off => "off (only the ceiling of the window compacts)",
                _ => "on",
            },
            grouped(*quality)
        )?;
        match measured {
            Some(tokens) => writeln!(
                f,
                "Last call: {} tokens counted by the provider ({:.0} % of the window)",
                grouped(*tokens),
                *tokens as f64 * 100.0 / (*window).max(1) as f64
            )?,
            None => writeln!(f, "Last call: none yet")?,
        }
        writeln!(f)?;
        writeln!(f, "Request now (estimated from its size)")?;
        let rows = [
            ("System prompt", parts.system),
            ("Instructions (CLAUDE.md, AGENTS.md)", parts.instructions),
            ("Tools", parts.tools),
            ("History", parts.history),
            ("Tool outputs", parts.tool_outputs),
        ];
        for (name, tokens) in rows {
            let share = tokens as f64 * 100.0 / estimated.max(1) as f64;
            writeln!(f, "  {name:<38} {:>10}  {share:>3.0} %", grouped(tokens))?;
        }
        writeln!(f, "  {:<38} {:>10}", "Total", grouped(estimated))?;
        if bounded.count == 0 {
            writeln!(f, "  Bounded tool outputs: none cut")?;
        } else {
            writeln!(
                f,
                "  Bounded tool outputs: {} cut, about {} tokens kept out of the context \
                 (whole in the journal, read back with output:<id>)",
                bounded.count,
                grouped(bounded.saved_tokens)
            )?;
        }
        if !plugins.is_empty() {
            writeln!(f, "  Plugins (included above)")?;
            for entry in plugins {
                writeln!(
                    f,
                    "    {:<36} {:>10}",
                    entry.plugin,
                    grouped(entry.tokens)
                )?;
            }
        }
        writeln!(f)?;
        writeln!(f, "Prompt cache ({} call(s))", cache.turns)?;
        writeln!(
            f,
            "  Read from the cache: {} of the input tokens ({} read, {} written, {} uncached)",
            percent(cache.hit_rate()),
            grouped(cache.read),
            grouped(cache.written),
            grouped(cache.input)
        )?;
        if let Some(last) = &cache.last {
            writeln!(
                f,
                "  Last call: {} read, {} written, {} uncached",
                percent(last.hit_rate()),
                grouped(last.written),
                grouped(last.input)
            )?;
            if let Some(ttl) = last.ttl_secs_on(model) {
                writeln!(f, "  Entry written for: {}", lifetime(ttl))?;
            }
        }
        match cache.saved_usd {
            Some(saved) if saved >= 0.0 => writeln!(f, "  Cost avoided: ${saved:.4}")?,
            Some(saved) => writeln!(
                f,
                "  Cost avoided: none yet, the writes cost ${:.4} more than they saved",
                -saved
            )?,
            None => writeln!(f, "  Cost avoided: unknown, no price for this model")?,
        }
        if cache.reprocessed > 0 {
            writeln!(
                f,
                "  Processed again at the full price: {} tokens (calls too short to be cached)",
                grouped(cache.reprocessed)
            )?;
        }
        if cache.misses.is_empty() {
            writeln!(f, "  Misses: none")?;
        } else {
            let misses: Vec<String> = cache
                .misses
                .iter()
                .map(|(cause, count)| format!("{cause} x{count}"))
                .collect();
            writeln!(f, "  Misses: {}", misses.join(", "))?;
        }
        if cache.relays_lost.count > 0 {
            writeln!(
                f,
                "  Relays prepared for nothing: {} ({} tokens), the person came back before the \
                 entry expired",
                cache.relays_lost.count,
                grouped(cache.relays_lost.tokens)
            )?;
        }
        if !decisions.is_empty() {
            writeln!(f)?;
            writeln!(f, "Last decisions on the context")?;
            let shown = match self.all {
                true => decisions.len(),
                false => decisions.len().min(FOLDED_DECISIONS),
            };
            for decision in &decisions[decisions.len() - shown..] {
                writeln!(f, "  {}", decision_line(decision))?;
            }
            if shown < decisions.len() {
                writeln!(f)?;
                writeln!(f, "/context all to expand")?;
            }
        }
        Ok(())
    }
}

/// One decision of the cost model in a line: what it did, why, at what size, and when it pays.
fn decision_line(decision: &Decision) -> String {
    let inputs = &decision.inputs;
    let mut line = format!(
        "{} ({}) at {} tokens{}",
        decision.action.as_str(),
        decision.reason.as_str(),
        grouped(inputs.prompt),
        if inputs.cold { ", cache expired" } else { "" }
    );
    if let Some(relay) = decision.relay {
        line.push_str(&format!(
            ", {:.0} % odds of a return after the expiry",
            relay.p_return * 100.0
        ));
        if let Some(chosen) = decision
            .option(decision.action)
            .filter(|_| decision.action != Action::Continue)
        {
            line.push_str(&format!(
                ", saves {} tokens",
                grouped(chosen.net.max(0.0) as u64)
            ));
        }
    } else if let Some(turns) = decision
        .option(decision.action)
        .filter(|_| decision.action != Action::Continue)
        .and_then(Candidate::pays_back_after)
    {
        line.push_str(&format!(", pays back after {turns:.0} turn(s)"));
    }
    line
}

#[cfg(test)]
mod tests {
    use tmrw_core::{BoundedOutputs, CacheSummary, ContextParts, CostInputs, Reason, RelaysLost};
    use tmrw_provider::{CacheTurn, MissCause};

    use super::*;

    fn report() -> ContextReport {
        ContextReport {
            window: 200_000,
            measured: Some(50_000),
            parts: ContextParts {
                system: 1_000,
                instructions: 500,
                tools: 7_500,
                history: 1_000,
                tool_outputs: 0,
            },
            cache: CacheSummary {
                turns: 4,
                misses: vec![(MissCause::FirstTurn, 1), (MissCause::TtlExpired, 1)],
                read: 90_000,
                written: 10_000,
                input: 2_000,
                last: Some(CacheTurn {
                    read: 45_000,
                    written: 4_000,
                    written_1h: 0,
                    input: 1_000,
                    miss: None,
                    idle_secs: None,
                    reprocessed: 0,
                }),
                saved_usd: Some(0.2431),
                reprocessed: 0,
                relays_lost: RelaysLost::default(),
            },
            bounded: BoundedOutputs {
                count: 3,
                saved_tokens: 12_500,
            },
            quality: 125_000,
            autocompact: Autocompact::On,
            plugins: Vec::new(),
            decisions: vec![Decision {
                action: Action::Mask,
                reason: Reason::Cost,
                inputs: CostInputs {
                    prompt: 90_000,
                    tail: 20_000,
                    freed: 15_000,
                    summary: 8_000,
                    kept: 10_000,
                    turns: 8,
                    cold: true,
                    quality: 125_000,
                    hard: 160_000,
                },
                options: vec![
                    Candidate {
                        action: Action::Continue,
                        cost: 0.0,
                        gain: 0.0,
                        net: 0.0,
                    },
                    Candidate {
                        action: Action::Mask,
                        cost: 50.0,
                        gain: 10.0,
                        net: 17.5,
                    },
                ],
                relay: None,
            }],
        }
    }

    fn page_of(report: &ContextReport) -> String {
        ContextPage {
            report,
            model: "claude-sonnet-4-5",
            all: false,
        }
        .to_string()
    }

    #[test]
    fn the_lifetime_of_the_entry_is_the_one_of_the_provider_of_the_model() {
        let mut report = report();
        let write = |report: &mut ContextReport, written_1h| {
            if let Some(last) = report.cache.last.as_mut() {
                last.written_1h = written_1h;
            }
        };
        let page = |report: &ContextReport, model| {
            ContextPage {
                report,
                model,
                all: false,
            }
            .to_string()
        };

        assert!(page(&report, "gpt-6-luna").contains("Entry written for: 30 min"));
        write(&mut report, 4_000);
        assert!(page(&report, "gpt-6-luna").contains("Entry written for: 12 h"));
        assert!(page(&report, "claude-sonnet-4-5").contains("Entry written for: 1 h"));
        assert!(!page(&report, "gemini-2.5-pro").contains("Entry written for"));
    }

    #[test]
    fn the_page_gives_the_parts_the_rate_and_the_cost_avoided() {
        let page = page_of(&report());

        assert!(page.contains("Window: 200 000 tokens"), "{page}");
        assert!(page.contains("50 000 tokens counted"), "{page}");
        assert!(page.contains("7 500") && page.contains("75 %"), "{page}");
        assert!(page.contains("Total") && page.contains("10 000"), "{page}");
        assert!(page.contains("88 % of the input tokens"), "{page}");
        assert!(page.contains("Last call: 90 % read"), "{page}");
        assert!(page.contains("Entry written for: 5 min"), "{page}");
        assert!(
            page.contains("Bounded tool outputs: 3 cut, about 12 500 tokens"),
            "{page}"
        );
        assert!(page.contains("Cost avoided: $0.2431"), "{page}");
        assert!(page.contains("first_turn x1, ttl_expired x1"), "{page}");
        assert!(
            page.contains("Autocompact: on, quality zone from 125 000 tokens"),
            "{page}"
        );
        assert!(
            page.contains("mask (cost) at 90 000 tokens, cache expired, pays back after 5 turn(s)"),
            "{page}"
        );
    }

    #[test]
    fn autocompact_off_says_that_only_the_ceiling_compacts() {
        let page = page_of(&ContextReport {
            autocompact: Autocompact::Off,
            ..ContextReport::default()
        });

        assert!(
            page.contains("Autocompact: off (only the ceiling"),
            "{page}"
        );
        assert!(!page.contains("Last decisions"), "{page}");
    }

    #[test]
    fn a_session_without_a_call_says_so_instead_of_a_rate() {
        let page = page_of(&ContextReport {
            window: 1_000,
            ..ContextReport::default()
        });

        assert!(page.contains("Last call: none yet"), "{page}");
        assert!(page.contains("Read from the cache: n/a"), "{page}");
        assert!(page.contains("unknown, no price"), "{page}");
        assert!(page.contains("Misses: none"), "{page}");
        assert!(page.contains("Bounded tool outputs: none cut"), "{page}");
    }

    #[test]
    fn writes_not_yet_repaid_are_not_shown_as_a_saving() {
        let mut report = report();
        report.cache.saved_usd = Some(-0.01);

        let page = page_of(&report);

        assert!(
            page.contains("none yet, the writes cost $0.0100 more"),
            "{page}"
        );
    }
}
