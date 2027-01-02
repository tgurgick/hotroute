//! Session-level rollups: what a whole piece of work cost, how well the
//! provider cache held, and why it went cold when it did. Built from the
//! turn records and what served them; nothing here is stored.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use serde::Serialize;

use crate::capture::{SessionRecord, Signal, Store, Turn, seconds_between};
use crate::config::Config;
use crate::report::{median, money};
use crate::served::{self, Served};

/// Providers do not cache prompts smaller than about this many tokens, so a
/// smaller turn with nothing read from cache is not counted as cold.
pub const CACHEABLE_TOKENS: u64 = 1024;

/// Turns after a session's first on a route that read nothing from cache,
/// by the most likely cause.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Cold {
    /// The model changed from the turn before.
    pub switch: usize,
    /// The gap since the turn before was longer than the cache lifetime.
    pub idle: usize,
    /// The start of the request changed (system prompt, tools or earlier
    /// messages), so there was nothing to match.
    pub prefix: usize,
    /// None of the above: the provider did not cache, or dropped it.
    pub other: usize,
}

impl Cold {
    pub fn total(&self) -> usize {
        self.switch + self.idle + self.prefix + self.other
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Rollup {
    pub session_id: String,
    pub harness: String,
    pub started: String,
    pub last: String,
    pub seconds: i64,
    pub turns: usize,
    pub ok: usize,
    pub errors: usize,
    /// Turns with no record yet of what served them.
    pub pending: usize,
    pub routes: Vec<String>,
    pub models: Vec<String>,
    /// Times the model changed from one turn to the next on the same route.
    pub switches: usize,
    /// Turns where a different choice was set aside to keep the cache warm.
    pub held: usize,
    pub cost: f64,
    pub unpriced: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Share of input tokens read from cache.
    pub cache_rate: Option<f64>,
    pub cold: Cold,
    /// Input tokens on cold turns: paid in full when a warm cache would
    /// have read most of them at a fraction of the price.
    pub cold_tokens: u64,
    /// The largest request sent, in input tokens.
    pub peak_context_tokens: u64,
    pub tool_calls: u64,
    pub tool_errors: u64,
    /// Turns that began with a person speaking rather than a tool result.
    pub user_turns: usize,
    /// `ok` when the latest turn was answered, `error` when it failed,
    /// `open` when nothing has been recorded for it yet.
    pub outcome: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Totals {
    pub sessions: usize,
    pub ok_sessions: usize,
    /// Mean cost of sessions that ended `ok` and were priced throughout.
    pub cost_per_ok_session: Option<f64>,
    pub priced_ok_sessions: usize,
    pub median_turns: Option<f64>,
    pub switches: usize,
    pub held: usize,
    pub cache_rate: Option<f64>,
    pub cold: Cold,
    pub cold_tokens: u64,
    /// Turns that carry no session id, which no rollup can include.
    pub unattributed_turns: usize,
}

fn model_of(turn: &Turn, served: &HashMap<String, Served>) -> String {
    served
        .get(&turn.turn_id)
        .and_then(|s| s.model.clone())
        .unwrap_or_else(|| turn.decision.selected_model.clone())
}

/// Whether `turn` starts with everything `before` sent, so that a cache
/// written for `before` could be read. Unknown without stored content.
fn prefix_kept(before: &Turn, turn: &Turn) -> bool {
    if before.message_refs.is_empty() || turn.message_refs.is_empty() {
        return true;
    }
    before.system_ref == turn.system_ref
        && before.tools_ref == turn.tools_ref
        && turn.message_refs.starts_with(&before.message_refs)
}

pub fn rollups(
    turns: &[Turn],
    served: &HashMap<String, Served>,
    signals: &[Signal],
    sessions: &HashMap<String, SessionRecord>,
    ttl_seconds: u64,
) -> Vec<Rollup> {
    let mut by_session: BTreeMap<&str, Vec<&Turn>> = BTreeMap::new();
    for turn in turns {
        if let Some(id) = turn.session_id.as_deref() {
            by_session.entry(id).or_default().push(turn);
        }
    }
    let mut tools: HashMap<&str, (u64, u64)> = HashMap::new();
    for signal in signals {
        let Some(id) = signal.session_id.as_deref() else { continue };
        let entry = tools.entry(id).or_default();
        match signal.kind.as_str() {
            "tool_error" => {
                entry.0 += signal.count;
                entry.1 += signal.count;
            }
            "tool_ok" => entry.0 += signal.count,
            _ => {}
        }
    }

    let mut out = Vec::new();
    for (id, mut mine) in by_session {
        mine.sort_by(|a, b| (a.seq, &a.ts).cmp(&(b.seq, &b.ts)));
        let (first, last) = (mine[0], mine[mine.len() - 1]);
        let mut r = Rollup {
            session_id: id.to_string(),
            harness: sessions.get(id).map_or("unknown".into(), |s| s.harness.clone()),
            started: first.ts.clone(),
            last: last.ts.clone(),
            seconds: seconds_between(&first.ts, &last.ts).unwrap_or(0),
            turns: mine.len(),
            ..Default::default()
        };
        let (calls, errors) = tools.get(id).copied().unwrap_or_default();
        (r.tool_calls, r.tool_errors) = (calls, errors);
        let mut routes = BTreeSet::new();
        let mut models = BTreeSet::new();
        let mut before: HashMap<&str, &Turn> = HashMap::new();
        // The latest answered turn on each route: what a cache could hold.
        let mut warmed: HashMap<&str, &Turn> = HashMap::new();
        for turn in &mine {
            let route = turn.decision.route.as_str();
            let model = model_of(turn, served);
            routes.insert(route.to_string());
            models.insert(model.clone());
            let previous = before.insert(route, *turn);
            let changed = previous.is_some_and(|p| model_of(p, served) != model);
            r.switches += usize::from(changed);
            r.held += usize::from(turn.decision.pin.as_ref().is_some_and(|p| p["state"] == "held"));
            r.user_turns += usize::from(turn.features.as_ref().is_some_and(|f| f.last_input == "user"));

            let Some(s) = served.get(&turn.turn_id) else {
                r.pending += 1;
                continue;
            };
            if s.status == "ok" {
                r.ok += 1;
            } else {
                r.errors += 1;
            }
            match s.cost_usd {
                Some(cost) => r.cost += cost,
                None if s.status == "ok" => r.unpriced += 1,
                None => {}
            }
            let input = s.input_tokens.unwrap_or(0);
            r.input_tokens += input;
            r.output_tokens += s.output_tokens.unwrap_or(0);
            r.cache_read_tokens += s.cache_read_tokens.unwrap_or(0);
            r.cache_write_tokens += s.cache_write_tokens.unwrap_or(0);
            r.peak_context_tokens = r.peak_context_tokens.max(input);

            if s.status != "ok" {
                continue;
            }
            let cold = s.cache_read_tokens == Some(0) && input >= CACHEABLE_TOKENS;
            if let (true, Some(p)) = (cold, warmed.insert(route, *turn)) {
                let gap = seconds_between(&p.ts, &turn.ts).unwrap_or(0);
                if model_of(p, served) != model {
                    r.cold.switch += 1;
                } else if gap > ttl_seconds as i64 {
                    r.cold.idle += 1;
                } else if !prefix_kept(p, turn) {
                    r.cold.prefix += 1;
                } else {
                    r.cold.other += 1;
                }
                r.cold_tokens += input;
            }
        }
        r.routes = routes.into_iter().collect();
        r.models = models.into_iter().collect();
        r.cache_rate = (r.input_tokens > 0).then(|| r.cache_read_tokens as f64 / r.input_tokens as f64);
        r.outcome = match served.get(&last.turn_id) {
            None => "open",
            Some(s) if s.status == "ok" => "ok",
            Some(_) => "error",
        }
        .into();
        out.push(r);
    }
    out.sort_by(|a, b| a.last.cmp(&b.last));
    out
}

pub fn totals(rollups: &[Rollup], turns: &[Turn]) -> Totals {
    let mut t = Totals {
        sessions: rollups.len(),
        unattributed_turns: turns.iter().filter(|t| t.session_id.is_none()).count(),
        ..Default::default()
    };
    let (mut input, mut read, mut spent) = (0u64, 0u64, 0.0);
    let mut lengths = Vec::new();
    for r in rollups {
        lengths.push(r.turns as f64);
        t.switches += r.switches;
        t.held += r.held;
        t.cold.switch += r.cold.switch;
        t.cold.idle += r.cold.idle;
        t.cold.prefix += r.cold.prefix;
        t.cold.other += r.cold.other;
        t.cold_tokens += r.cold_tokens;
        input += r.input_tokens;
        read += r.cache_read_tokens;
        if r.outcome == "ok" {
            t.ok_sessions += 1;
            if r.unpriced == 0 {
                t.priced_ok_sessions += 1;
                spent += r.cost;
            }
        }
    }
    t.median_turns = median(&mut lengths);
    t.cache_rate = (input > 0).then(|| read as f64 / input as f64);
    t.cost_per_ok_session = (t.priced_ok_sessions > 0).then(|| spent / t.priced_ok_sessions as f64);
    t
}

/// Everything needed for the rollups, read from disk.
pub fn load(config: &Config, store: &Store) -> Result<(Vec<Rollup>, Totals)> {
    // Imported turns are a sample of old sessions, not whole ones.
    let turns: Vec<Turn> = store.read_turns()?.into_iter().filter(|t| t.decision.engine != crate::import::ENGINE).collect();
    let served = served::by_id(store)?;
    let signals: Vec<Signal> = store.read_all("signals")?;
    let sessions: HashMap<String, SessionRecord> =
        std::fs::read_to_string(store.root().join("sessions.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<SessionRecord>(line).ok())
            .map(|s| (s.session_id.clone(), s))
            .collect();
    let rollups = rollups(&turns, &served, &signals, &sessions, config.cache.ttl_seconds);
    let totals = totals(&rollups, &turns);
    Ok((rollups, totals))
}

fn percent(rate: Option<f64>) -> String {
    rate.map_or("no data".into(), |r| format!("{:.0}%", r * 100.0))
}

/// `hotroute sessions`: the latest sessions and what they add up to.
pub fn render(rollups: &[Rollup], totals: &Totals, count: usize) -> String {
    if rollups.is_empty() {
        return "No sessions recorded yet.\n".into();
    }
    let mut out = format!(
        "{} sessions, {} ended ok. Typical length {} turns.\n",
        totals.sessions,
        totals.ok_sessions,
        totals.median_turns.map_or("?".into(), |m| format!("{m:.0}")),
    );
    out.push_str(&match totals.cost_per_ok_session {
        Some(cost) => format!(
            "Cost per session that ended ok: {} (over {} priced sessions).\n",
            money(cost),
            totals.priced_ok_sessions
        ),
        None => "Cost per session that ended ok: no priced session yet.\n".into(),
    });
    out.push_str(&format!(
        "Read from cache: {} of input. Model changes mid-session: {}. Changes set aside by pinning: {}.\n",
        percent(totals.cache_rate),
        totals.switches,
        totals.held
    ));
    let c = &totals.cold;
    out.push_str(&format!(
        "Cold turns: {} ({} after a model change, {} after an idle gap, {} after the request start changed, {} other), {} input tokens paid in full.\n\n",
        c.total(), c.switch, c.idle, c.prefix, c.other, totals.cold_tokens
    ));
    out.push_str(&format!(
        "{:<10} {:<12} {:>5} {:>4} {:>9} {:>6} {:>4} {:>4} {:>5}  {}\n",
        "session", "harness", "turns", "err", "cost", "cache", "chg", "held", "cold", "models"
    ));
    for r in rollups.iter().rev().take(count) {
        let cost = if r.ok == 0 {
            "-".into()
        } else if r.unpriced > 0 {
            format!("{}+", money(r.cost))
        } else {
            money(r.cost)
        };
        out.push_str(&format!(
            "{:<10} {:<12} {:>5} {:>4} {:>9} {:>6} {:>4} {:>4} {:>5}  {}\n",
            r.session_id.chars().take(8).collect::<String>(),
            r.harness,
            r.turns,
            r.errors,
            cost,
            percent(r.cache_rate).replace("no data", "-"),
            r.switches,
            r.held,
            r.cold.total(),
            r.models.join(", "),
        ));
    }
    if totals.unattributed_turns > 0 {
        out.push_str(&format!(
            "\n{} turns carried no session id and are not counted here.\n",
            totals.unattributed_turns
        ));
    }
    out.push_str("\nA `+` after a cost means some turns had no price. Ended ok means the latest turn was answered; it does not judge the work.\n");
    out
}
