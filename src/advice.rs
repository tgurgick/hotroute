//! What to do next, worked out from your own records.
//!
//! Each piece of advice names what was seen, the numbers behind it and one
//! command the search bar understands. Nothing here changes anything; the
//! page offers the command and you choose.

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// The most pieces of advice shown at once.
const MOST: usize = 5;

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("")
}

fn count(row: &Value, key: &str) -> u64 {
    row[key].as_u64().unwrap_or(0)
}

fn list<'a>(state: &'a Value, key: &str) -> &'a [Value] {
    state[key].as_array().map_or(&[], |v| v.as_slice())
}

/// A model hotroute can call by itself, which a replay and a judge need.
fn callable(model: &Value) -> bool {
    model["callable"].as_bool() == Some(true)
}

fn piece(weight: f64, id: String, title: String, line: String, command: String) -> (f64, Value) {
    (weight, json!({ "id": id, "title": title, "line": line, "command": command }))
}

/// Advice from the page's state, most pressing first.
pub fn advise(state: &Value) -> Vec<Value> {
    let models = list(state, "models");
    let model = |name: &str| models.iter().find(|m| text(m, "name") == name);
    let lessons = list(state, "lessons");
    let recent = list(state, "recent");
    let mut out: Vec<(f64, Value)> = Vec::new();

    // Old chats were imported and nothing has been tried on them yet.
    let imported = &state["imported"];
    if imported["turns"].as_u64().unwrap_or(0) > 0 && imported["replayed"].as_u64() == Some(0) {
        let busiest = imported["tasks"].as_object().and_then(|t| t.iter().filter(|(k, _)| *k != "other").max_by_key(|(_, n)| n.as_u64()).map(|(k, _)| k.clone()));
        let callable = models.iter().find(|m| m["callable"] == true).map(|m| text(m, "name"));
        if let (Some(task), Some(to)) = (busiest, callable) {
            out.push(piece(
                85.0,
                "imported".into(),
                format!("{} past turns are ready to replay", imported["turns"]),
                format!("They came from your old chats. Try your {task} turns on {to} to see if it holds up."),
                format!("replay {task} on {to}"),
            ));
        }
    }

    // A route whose latest turns keep failing on one model.
    let mut latest: BTreeMap<(String, String), Vec<bool>> = BTreeMap::new();
    for turn in recent.iter().rev().filter(|t| text(t, "status") != "pending") {
        let seen = latest.entry((text(turn, "route").to_string(), text(turn, "model").to_string())).or_default();
        if seen.len() < 6 {
            seen.push(text(turn, "status") != "ok");
        }
    }
    for ((route, name), seen) in &latest {
        let failed = seen.iter().filter(|f| **f).count();
        if seen.len() >= 3 && seen[0] && failed * 3 >= seen.len() * 2 {
            let working = recent.iter().rev().find(|t| text(t, "status") == "ok" && text(t, "model") != name).map(|t| text(t, "model"));
            let also = working.map(|w| format!(" {w} is answering.")).unwrap_or_default();
            out.push(piece(
                100.0,
                format!("failing/{route}/{name}"),
                format!("{route} is failing on {name}."),
                format!("{failed} of its last {} turns failed.{also} Open them to see why.", seen.len()),
                format!("{route} {name} failed"),
            ));
        }
    }

    // A replay result that met the bar.
    for l in lessons.iter().filter(|l| text(l, "standing") == "suggest") {
        let (route, task, candidate) = (text(l, "route"), text(l, "task"), text(l, "candidate"));
        let cost = l["cost_ratio"].as_f64().map(|r| format!(" At {:.0}% of the cost.", r * 100.0)).unwrap_or_default();
        out.push(piece(
            90.0,
            format!("proven/{route}/{task}/{candidate}"),
            format!("Send {task} on {route} to {candidate}."),
            format!("{} of {} replays held up.{cost} U undoes it.", count(l, "held"), count(l, "judged")),
            format!("{task} on {route} to {candidate}"),
        ));
    }

    // Replays that cannot run because hotroute has no key for the model.
    let mut blocked: BTreeMap<&str, u64> = BTreeMap::new();
    for l in lessons.iter().filter(|l| count(l, "judged") == 0 && count(l, "unjudged") == 0 && count(l, "failed") >= 2) {
        let candidate = text(l, "candidate");
        if model(candidate).is_some_and(|m| !callable(m)) {
            *blocked.entry(candidate).or_default() += count(l, "failed");
        }
    }
    for (candidate, failed) in blocked {
        out.push(piece(
            80.0,
            format!("no-key/{candidate}"),
            format!("Replays on {candidate} cannot run."),
            format!("{failed} failed. {candidate} is reached through a tool's sign-in, which hotroute cannot use by itself. Give it a key or a cloud account to compare it."),
            format!("edit model {candidate}"),
        ));
    }

    // Cache lost to a change of model in the middle of a session.
    let cold = &state["session_totals"]["cold"];
    if count(cold, "switch") >= 2 {
        let route = list(state, "sessions")
            .iter()
            .filter(|s| count(&s["cold"], "switch") > 0)
            .max_by_key(|s| count(&s["cold"], "switch"))
            .and_then(|s| s["routes"][0].as_str());
        let pinned = |name: &str| list(state, "routes").iter().any(|r| text(r, "name") == name && text(r, "pin") == "session");
        if let Some(route) = route.filter(|r| !pinned(r)) {
            out.push(piece(
                70.0,
                format!("cold-switch/{route}"),
                "Model changes are costing you cache.".into(),
                format!("{} turns read their whole context at full price after a change of model mid-session. Keeping {route} on one model for a session stops that.", count(cold, "switch")),
                format!("pin {route} session"),
            ));
        }
    }

    // Replays compared by shape only, with a model at hand that could judge them.
    let unjudged: u64 = lessons.iter().map(|l| count(l, "unjudged")).sum();
    if unjudged > 0 && state["config"]["judge"].is_null() && state["config"]["jev"]["judge"].as_bool() != Some(true) {
        if let Some(judge) = models.iter().find(|m| callable(m)) {
            out.push(piece(
                50.0,
                "judge".into(),
                "Pick a judge.".into(),
                format!("{unjudged} replays were compared by structure only. A judge model compares the answers themselves."),
                format!("judge {}", text(judge, "name")),
            ));
        }
    }

    // The busiest work on a dearer model, with a cheaper one never tried on it.
    let total = state["totals"]["turns"].as_u64().unwrap_or(0).max(1) as f64;
    for task in list(state, "tasks").iter().filter(|t| count(t, "turns") >= 3) {
        let name = text(task, "name");
        let Some(current) = list(state, "cells").iter().filter(|c| text(c, "task") == name).max_by_key(|c| count(c, "turns")).and_then(|c| model(text(c, "model"))) else {
            continue;
        };
        let Some(now_price) = current["input_price"].as_f64() else { continue };
        let tried = |candidate: &str| lessons.iter().any(|l| text(l, "task") == name && text(l, "candidate") == candidate);
        let cheaper = models
            .iter()
            .filter(|m| callable(m) && text(m, "name") != text(current, "name") && !tried(text(m, "name")))
            .filter_map(|m| m["input_price"].as_f64().filter(|p| *p < now_price).map(|p| (p, m)))
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((price, candidate)) = cheaper {
            let turns = count(task, "turns");
            out.push(piece(
                40.0 + turns as f64 / total * 10.0,
                format!("cheaper/{name}/{}", text(candidate, "name")),
                format!("Try {name} on {}.", text(candidate, "name")),
                format!(
                    "{name} is {turns} of your turns, mostly on {} at ${now_price} per million input tokens. {} is ${price}. A replay shows whether its answers hold up.",
                    text(current, "name"),
                    text(candidate, "name")
                ),
                format!("replay {} {name} on {}", turns.min(20), text(candidate, "name")),
            ));
        }
    }

    // Spend that cannot be counted.
    for m in models.iter().filter(|m| m["priced"].as_bool() == Some(false) && count(m, "turns") > 0) {
        out.push(piece(
            35.0,
            format!("unpriced/{}", text(m, "name")),
            format!("Set a price for {}.", text(m, "name")),
            format!("{} turns ran on it with no price, so spend and every cost comparison leave it out.", count(m, "turns")),
            format!("edit model {}", text(m, "name")),
        ));
    }

    // Nothing hotroute can call, so nothing can be compared.
    if state["totals"]["turns"].as_u64().unwrap_or(0) > 0 && !models.iter().any(callable) {
        out.push(piece(
            30.0,
            "no-callable".into(),
            "No model can be replayed yet.".into(),
            "Every model is reached through a tool's sign-in. A replay needs one hotroute can call by itself: a key or a cloud account.".into(),
            "add model".into(),
        ));
    }

    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.into_iter().take(MOST).map(|(_, v)| v).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Value {
        json!({
            "totals": { "turns": 10 },
            "config": { "judge": null },
            "models": [
                { "name": "big", "callable": false, "input_price": 15.0, "priced": true, "turns": 8 },
                { "name": "small", "callable": true, "input_price": 1.0, "priced": true, "turns": 2 },
            ],
            "tasks": [{ "name": "tests", "turns": 6 }],
            "cells": [{ "task": "tests", "model": "big", "turns": 6 }],
            "routes": [{ "name": "code", "pin": "warm" }],
            "lessons": [],
            "sessions": [],
            "session_totals": { "cold": { "switch": 0 } },
            "recent": [],
        })
    }

    #[test]
    fn a_cheaper_callable_model_is_worth_a_replay() {
        let advice = advise(&state());
        assert_eq!(advice[0]["command"], "replay 6 tests on small");
    }

    #[test]
    fn a_model_without_a_key_is_never_offered_for_replay() {
        let mut s = state();
        s["models"][1]["callable"] = json!(false);
        let advice = advise(&s);
        assert!(advice.iter().all(|a| !a["command"].as_str().unwrap().starts_with("replay")));
        assert!(advice.iter().any(|a| a["id"] == "no-callable"));
    }

    #[test]
    fn a_route_that_keeps_failing_comes_first() {
        let mut s = state();
        s["recent"] = json!([
            { "route": "quick", "model": "small", "status": "ok" },
            { "route": "quick", "model": "big", "status": "error" },
            { "route": "quick", "model": "big", "status": "error" },
            { "route": "quick", "model": "big", "status": "error" },
        ]);
        let advice = advise(&s);
        assert_eq!(advice[0]["id"], "failing/quick/big");
        assert!(advice[0]["line"].as_str().unwrap().contains("small is answering"));
    }
}
