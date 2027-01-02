//! `hotroute report`: what is working for you, what replays showed, and what
//! change is worth trying.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;

use crate::capture::{Signal, Store, Turn};
use crate::judge::Judgment;
use crate::replay::Run;
use crate::served::{self, Served};

/// A change to the route table that the evidence supports.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    /// `route/task/model`, as `hotroute apply` takes it.
    pub id: String,
    pub route: String,
    pub task: String,
    pub model: String,
    pub in_place_of: String,
    pub held: usize,
    pub judged: usize,
    pub cost_ratio: Option<f64>,
    pub confidence: &'static str,
}

#[derive(Default)]
struct InUse {
    turns: usize,
    tool_calls: u64,
    tool_errors: u64,
    costs: Vec<f64>,
    tokens: Vec<u64>,
    durations: Vec<f64>,
}

#[derive(Default)]
pub struct Compared {
    pub runs: usize,
    pub failed: usize,
    pub held: usize,
    pub worse: usize,
    pub unjudged: usize,
    pub candidate_cost: f64,
    pub original_cost: f64,
    pub priced: usize,
    pub worse_reasons: Vec<String>,
    /// `(turn id, run id)` of replays that did worse.
    pub worse_runs: Vec<(String, String)>,
    /// Time taken, for replays where both sides were timed.
    pub candidate_ms: Vec<f64>,
    pub original_ms: Vec<f64>,
}

impl Compared {
    pub fn cost_ratio(&self) -> Option<f64> {
        (self.priced > 0 && self.original_cost > 0.0).then(|| self.candidate_cost / self.original_cost)
    }
}

pub struct Report {
    pub text: String,
    pub suggestions: Vec<Suggestion>,
}

pub fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[values.len() / 2])
}

/// Lower end of a 95% interval for a rate: how low the true rate could
/// plausibly be given this few samples.
fn lower_bound(successes: usize, n: usize) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let (z, n_f, p) = (1.96_f64, n as f64, successes as f64 / n as f64);
    let centre = p + z * z / (2.0 * n_f);
    let margin = z * ((p * (1.0 - p) + z * z / (4.0 * n_f)) / n_f).sqrt();
    (centre - margin) / (1.0 + z * z / n_f)
}

pub fn confidence(held: usize, judged: usize) -> &'static str {
    let low = lower_bound(held, judged);
    if judged >= 20 && low >= 0.8 {
        "high"
    } else if judged >= 10 && low >= 0.6 {
        "moderate"
    } else {
        "low"
    }
}

pub const MIN_JUDGED: usize = 5;

/// Dollars, with enough digits to show a fraction of a cent.
pub fn money(usd: f64) -> String {
    if usd != 0.0 && usd.abs() < 0.01 { format!("${usd:.5}") } else { format!("${usd:.4}") }
}

/// `(route, kind of work, original model, candidate model)`.
pub type ComparedKey = (String, String, String, String);

/// What replays showed for each candidate, counting a turn replayed to the
/// same model more than once only once: the latest.
pub fn compare(
    turns: &[Turn],
    served: &HashMap<String, Served>,
    runs: &[Run],
    judgments: &[Judgment],
) -> BTreeMap<ComparedKey, Compared> {
    let by_turn: HashMap<&str, &Turn> = turns.iter().map(|t| (t.turn_id.as_str(), t)).collect();
    let task_of = |t: &Turn| t.features.as_ref().map_or("other".to_string(), |f| f.task_type.clone());
    let mut deciding: HashMap<&str, &Judgment> = HashMap::new();
    for j in judgments {
        // The model judge, when there is one, outranks the structural check.
        let better = match deciding.get(j.run_id.as_str()) {
            None => true,
            Some(current) => j.judge.starts_with("model:") && !current.judge.starts_with("model:"),
        };
        if better {
            deciding.insert(&j.run_id, j);
        }
    }
    let mut compared: BTreeMap<(String, String, String, String), Compared> = BTreeMap::new();
    // A turn replayed to the same model more than once counts once: the latest.
    let mut latest: BTreeMap<(&str, &str), &Run> = BTreeMap::new();
    for run in runs {
        latest.insert((run.turn_id.as_str(), run.model.as_str()), run);
    }
    for run in latest.into_values() {
        let Some(turn) = by_turn.get(run.turn_id.as_str()) else { continue };
        let original = run.original_model.clone().unwrap_or_else(|| turn.decision.selected_model.clone());
        let row = compared
            .entry((turn.decision.route.clone(), task_of(turn), original, run.model.clone()))
            .or_default();
        row.runs += 1;
        let run_served = served.get(&run.run_id);
        if run_served.is_none_or(|s| s.status != "ok") {
            row.failed += 1;
            continue;
        }
        match deciding.get(run.run_id.as_str()).and_then(|j| j.held_up().map(|h| (h, *j))) {
            Some((true, _)) => row.held += 1,
            Some((false, j)) => {
                row.worse += 1;
                if row.worse_reasons.len() < 2 {
                    row.worse_reasons.push(j.reason.clone());
                }
                row.worse_runs.push((run.turn_id.clone(), run.run_id.clone()));
            }
            None => row.unjudged += 1,
        }
        if let (Some(c), Some(o)) = (
            run_served.and_then(|s| s.cost_usd),
            served.get(&run.turn_id).and_then(|s| s.cost_usd),
        ) {
            row.candidate_cost += c;
            row.original_cost += o;
            row.priced += 1;
        }
        if let (Some(c), Some(o)) = (
            run_served.and_then(|s| s.duration_ms),
            served.get(&run.turn_id).and_then(|s| s.duration_ms),
        ) {
            row.candidate_ms.push(c);
            row.original_ms.push(o);
        }
    }

    compared
}

/// Where a candidate stands: `same`, `few`, `suggest`, `keep`, `not_cheaper`
/// or `unclear`.
pub fn standing(row: &Compared, original: &str, candidate: &str) -> &'static str {
    let judged = row.held + row.worse;
    if candidate == original {
        return "same";
    }
    if judged < MIN_JUDGED {
        return "few";
    }
    let rate = row.held as f64 / judged as f64;
    let cheaper = row.cost_ratio().is_none_or(|r| r < 0.8);
    if rate >= 0.9 && cheaper {
        "suggest"
    } else if rate < 0.7 {
        "keep"
    } else if !cheaper {
        "not_cheaper"
    } else {
        "unclear"
    }
}

pub fn build(store: &Store) -> Result<Report> {
    let turns: Vec<Turn> = store.read_turns()?;
    let served: HashMap<String, Served> = served::by_id(store)?;
    let signals: Vec<Signal> = store.read_all("signals")?;
    let runs: Vec<Run> = store.read_all("runs")?;
    let judgments: Vec<Judgment> = store.read_all("judgments")?;
    let mut out = String::new();

    if turns.is_empty() {
        out.push_str("No turns recorded yet. Point a harness at the gateway and use it for a while.\n");
        return Ok(Report { text: out, suggestions: Vec::new() });
    }
    let sessions: std::collections::BTreeSet<&str> =
        turns.iter().filter_map(|t| t.session_id.as_deref()).collect();
    out.push_str(&format!(
        "{} turns in {} sessions, {} to {}\n\n",
        turns.len(),
        sessions.len(),
        turns.first().map(|t| &t.ts[..10]).unwrap_or(""),
        turns.last().map(|t| &t.ts[..10]).unwrap_or("")
    ));

    // ---- In use
    let by_turn: HashMap<&str, &Turn> = turns.iter().map(|t| (t.turn_id.as_str(), t)).collect();
    let task_of = |t: &Turn| t.features.as_ref().map_or("other".to_string(), |f| f.task_type.clone());
    let mut in_use: BTreeMap<(String, String), InUse> = BTreeMap::new();
    for turn in &turns {
        let s = served.get(&turn.turn_id);
        let model = s.and_then(|s| s.model.clone()).unwrap_or_else(|| turn.decision.selected_model.clone());
        let row = in_use.entry((task_of(turn), model)).or_default();
        row.turns += 1;
        if let Some(s) = s {
            if let Some(c) = s.cost_usd {
                row.costs.push(c);
            }
            if let (Some(i), Some(o)) = (s.input_tokens, s.output_tokens) {
                row.tokens.push(i + o);
            }
            if let Some(d) = s.duration_ms {
                row.durations.push(d);
            }
        }
    }
    for signal in &signals {
        let Some(turn) = by_turn.get(signal.turn_id.as_str()) else { continue };
        let model = served
            .get(&turn.turn_id)
            .and_then(|s| s.model.clone())
            .unwrap_or_else(|| turn.decision.selected_model.clone());
        let row = in_use.entry((task_of(turn), model)).or_default();
        match signal.kind.as_str() {
            "tool_error" => {
                row.tool_errors += signal.count;
                row.tool_calls += signal.count;
            }
            "tool_ok" => row.tool_calls += signal.count,
            _ => {}
        }
    }
    out.push_str("In use\n");
    out.push_str(&format!(
        "  {:<11} {:<16} {:>5}  {:<22} {:<14} {}\n",
        "work", "model", "turns", "tool calls that failed", "average cost", "median time"
    ));
    for ((task, model), row) in &mut in_use {
        let failed = if row.tool_calls == 0 {
            "none made".to_string()
        } else {
            format!("{} of {} ({:.0}%)", row.tool_errors, row.tool_calls, 100.0 * row.tool_errors as f64 / row.tool_calls as f64)
        };
        let cost = if !row.costs.is_empty() {
            money(row.costs.iter().sum::<f64>() / row.costs.len() as f64)
        } else if !row.tokens.is_empty() {
            format!("{} tokens", row.tokens.iter().sum::<u64>() / row.tokens.len() as u64)
        } else {
            "not recorded".into()
        };
        let time = median(&mut row.durations).map_or("not recorded".into(), |ms| {
            if ms >= 1000.0 { format!("{:.1} s", ms / 1000.0) } else { format!("{ms:.0} ms") }
        });
        out.push_str(&format!("  {task:<11} {model:<16} {:>5}  {failed:<22} {cost:<14} {time}\n", row.turns));
    }

    // ---- Replays
    let compared = compare(&turns, &served, &runs, &judgments);

    let mut suggestions = Vec::new();
    let mut notes = Vec::new();
    if !compared.is_empty() {
        out.push_str("\nReplays\n");
    }
    for ((route, task, original, candidate), row) in &compared {
        let judged = row.held + row.worse;
        let cost_ratio = row.cost_ratio();
        out.push_str(&format!("  {route} / {task}: {candidate} in place of {original}\n"));
        let turns_word = |n: usize| if n == 1 { "turn" } else { "turns" };
        let mut line = format!("    did as well on {} of {judged} judged {}", row.held, turns_word(judged));
        let mut extra = Vec::new();
        if row.unjudged > 0 {
            extra.push(format!("{} could not be ranked", row.unjudged));
        }
        if row.failed > 0 {
            extra.push(format!("{} replays failed", row.failed));
        }
        if !extra.is_empty() {
            line.push_str(&format!(" ({})", extra.join(", ")));
        }
        match cost_ratio {
            Some(r) => line.push_str(&format!("; cost was {:.0}% of {original}'s", r * 100.0)),
            None => line.push_str("; cost not known for both"),
        }
        out.push_str(&line);
        out.push('\n');
        for reason in &row.worse_reasons {
            out.push_str(&format!("    where it did worse: {reason}\n"));
        }

        if candidate == original {
            continue;
        }
        if judged < MIN_JUDGED {
            notes.push(format!(
                "{route} / {task}: only {judged} judged {} for {candidate}, too few to say. Gather more with:\n      hotroute replay --route {route} --task {task} --to {candidate} --last 20",
                turns_word(judged)
            ));
            continue;
        }
        let rate = row.held as f64 / judged as f64;
        let cheaper = cost_ratio.is_none_or(|r| r < 0.8);
        if rate >= 0.9 && cheaper {
            suggestions.push(Suggestion {
                id: format!("{route}/{task}/{candidate}"),
                route: route.clone(),
                task: task.clone(),
                model: candidate.clone(),
                in_place_of: original.clone(),
                held: row.held,
                judged,
                cost_ratio,
                confidence: confidence(row.held, judged),
            });
        } else if rate < 0.7 {
            notes.push(format!(
                "{route} / {task}: keep {original}. {candidate} did worse on {} of {judged} judged turns.",
                row.worse
            ));
        } else if !cheaper {
            notes.push(format!(
                "{route} / {task}: {candidate} did as well on {} of {judged}, but is not meaningfully cheaper.",
                row.held
            ));
        } else {
            notes.push(format!(
                "{route} / {task}: {candidate} did as well on {} of {judged}; not enough to recommend it.",
                row.held
            ));
        }
    }

    out.push_str("\nSuggestions\n");
    if suggestions.is_empty() && notes.is_empty() {
        out.push_str("  None yet. Replay some stored turns to another model to compare, for example:\n");
        out.push_str("      hotroute replay --to <model> --last 20\n");
    }
    for (i, s) in suggestions.iter().enumerate() {
        let cost = match s.cost_ratio {
            Some(r) => format!(", at {:.0}% of the cost", r * 100.0),
            None => " (cost was not recorded, so check that it is cheaper for you)".into(),
        };
        out.push_str(&format!(
            "  {}. For {} work on route `{}`, use {} instead of {}.\n",
            i + 1, s.task, s.route, s.model, s.in_place_of
        ));
        out.push_str(&format!(
            "     Why: it did as well on {} of {} replayed turns{cost}.\n",
            s.held, s.judged
        ));
        out.push_str(&format!(
            "     Confidence: {} ({} turns).{}\n",
            s.confidence,
            s.judged,
            if s.confidence == "low" { " Replay more turns before relying on this." } else { "" }
        ));
        out.push_str(&format!("     Try it:  hotroute apply {}     Undo:  hotroute undo\n", s.id));
    }
    for note in &notes {
        out.push_str(&format!("  - {note}\n"));
    }
    Ok(Report { text: out, suggestions })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidence_needs_both_enough_turns_and_a_high_rate() {
        assert_eq!(confidence(5, 5), "low");
        assert_eq!(confidence(10, 10), "moderate");
        assert_eq!(confidence(20, 20), "high");
        assert_eq!(confidence(19, 20), "moderate");
        assert_eq!(confidence(12, 20), "low");
        assert!(lower_bound(20, 20) > 0.8 && lower_bound(20, 20) < 1.0);
    }
}
