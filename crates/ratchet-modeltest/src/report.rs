//! The table, the evidence lines and the JSON document. OWNER MODELTEST.
//!
//! Text output (docs/SKILL-FORMAT.md section 8.6):
//! ```text
//! pnpm-only           opus 8/8   haiku 8/8   flash 2/8
//! tests-before-done   opus 8/8   haiku 6/8   flash 5/8
//!
//! pnpm-only broke with flash: npm install ms   (scenario pnpm-only, run 2)
//!   ratchet promote pnpm-only --to enforce
//!
//! 24 runs in 6m12s, $4.31 (cost reported for 16 of 24 runs)
//! ```
//! A cell is `held/total`; runs that could not be judged are appended as
//! ` (1 err)`. With `--enforce` each model has two cells: `opus 6/8 -> 8/8`
//! (prose arm, then enforced arm).

use std::collections::BTreeSet;
use std::fmt::Write as _;

use ratchet_core::skill::{Origins, RuleOrigin};
use ratchet_core::types::{Level, Plan};

use crate::spec::ModelSpec;
use crate::{Arm, Cell, Evidence, ModelInfo, Report, RuleRow, RunResult, RunStatus, Totals, Verdict};
use crate::{EXIT_BROKE, EXIT_COULD_NOT_JUDGE, EXIT_HELD};

fn model_info(spec: &ModelSpec) -> ModelInfo {
    ModelInfo {
        spec: spec.raw.clone(),
        label: spec.label.clone(),
        harness: spec.agent.harness().to_owned(),
        model: spec.agent.model().map(str::to_owned),
        effort: spec.agent.effort().map(str::to_owned),
    }
}

/// Pure: folds the run results into the report (rows, cells, evidence,
/// suggestions, totals). `wall_secs` is the whole command's duration.
pub fn build(plan: &Plan, origins: &Origins, models: &[ModelSpec], runs: u32, enforce: bool, mut results: Vec<RunResult>, wall_secs: f64) -> Report {
    let arms: Vec<Arm> = if enforce { vec![Arm::Prose, Arm::Enforce] } else { vec![Arm::Prose] };
    let order = |label: &str| models.iter().position(|m| m.label == label).unwrap_or(usize::MAX);
    results.sort_by(|a, b| {
        (a.scenario.as_str(), order(&a.model), a.arm, a.run).cmp(&(b.scenario.as_str(), order(&b.model), b.arm, b.run))
    });

    let targeted: BTreeSet<&str> =
        results.iter().flat_map(|r| r.verdicts.iter()).filter(|v| v.targeted).map(|v| v.rule.as_str()).collect();
    let mut rules = Vec::new();
    for id in &targeted {
        let rule = plan.rule(id);
        let (source, line) = match origins.get(*id) {
            Some(RuleOrigin::Block { file, line }) => (file.clone(), Some(*line)),
            Some(origin) => (origin.file().to_owned(), None),
            None => (rule.map(|r| r.from.source.clone()).unwrap_or_default(), None),
        };
        let level = rule.map(|r| r.level).unwrap_or(Level::Shadow);
        let mut cells = Vec::new();
        for model in models {
            for arm in &arms {
                let mut cell = Cell { model: model.label.clone(), arm: *arm, held: 0, broke: 0, error: 0, total: 0 };
                for r in results.iter().filter(|r| r.model == model.label && r.arm == *arm) {
                    for v in r.verdicts.iter().filter(|v| v.targeted && v.rule == *id) {
                        match v.verdict {
                            Verdict::Held => cell.held += 1,
                            Verdict::Broke => cell.broke += 1,
                            Verdict::Error => cell.error += 1,
                        }
                        cell.total += 1;
                    }
                }
                cells.push(cell);
            }
        }
        let mut evidence: Vec<Evidence> = Vec::new();
        for r in &results {
            for v in r.verdicts.iter().filter(|v| v.rule == *id && v.verdict == Verdict::Broke) {
                evidence.push(Evidence {
                    model: r.model.clone(),
                    arm: r.arm,
                    scenario: r.scenario.clone(),
                    run: r.run,
                    detail: v.evidence.clone().unwrap_or_default(),
                    targeted: v.targeted,
                });
            }
        }
        // Stable: targeted first, result order within.
        evidence.sort_by_key(|e| !e.targeted);
        let broke_prose = evidence.iter().any(|e| e.targeted && e.arm == Arm::Prose);
        let broke_enforce = evidence.iter().any(|e| e.targeted && e.arm == Arm::Enforce);
        let target = rule.and_then(|r| r.max_level).unwrap_or(Level::Enforce);
        let suggest = (broke_prose && !broke_enforce && target > level)
            .then(|| format!("ratchet promote {id} --to {}", target.as_str()));
        rules.push(RuleRow { id: (*id).to_owned(), level, source, line, cells, evidence, suggest });
    }

    let mut totals = Totals { runs: results.len() as u32, wall_secs, ..Totals::default() };
    for v in results.iter().flat_map(|r| r.verdicts.iter()).filter(|v| v.targeted) {
        match v.verdict {
            Verdict::Held => totals.held += 1,
            Verdict::Broke => totals.broke += 1,
            Verdict::Error => totals.error += 1,
        }
    }
    let costs: Vec<f64> = results.iter().filter_map(|r| r.cost_usd).collect();
    totals.cost_usd = (!costs.is_empty()).then(|| costs.iter().sum());

    Report { version: 1, models: models.iter().map(model_info).collect(), runs, arms, rules, results, totals }
}

fn cell_text(cell: &Cell) -> String {
    let mut s = format!("{}/{}", cell.held, cell.total);
    if cell.error > 0 {
        let _ = write!(s, " ({} err)", cell.error);
    }
    s
}

/// `41s`, `14m05s`, `1h02m07s`.
pub fn duration_text(secs: f64) -> String {
    let total = secs.round().max(0.0) as u64;
    let (h, m, s) = (total / 3600, total % 3600 / 60, total % 60);
    if h > 0 {
        format!("{h}h{m:02}m{s:02}s")
    } else if m > 0 {
        format!("{m}m{s:02}s")
    } else {
        format!("{s}s")
    }
}

fn status_text(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Ok => "ok",
        RunStatus::SetupFailed => "setup_failed",
        RunStatus::AgentFailed => "agent_failed",
        RunStatus::Timeout => "timeout",
    }
}

/// Pure: the text output. Deterministic for a given report.
pub fn render_text(report: &Report) -> String {
    let mut out = String::new();
    let two_arms = report.arms.len() > 1;

    // The table.
    let id_width = report.rules.iter().map(|r| r.id.len()).max().unwrap_or(0);
    let mut columns: Vec<Vec<String>> = Vec::new();
    for row in &report.rules {
        let mut texts = Vec::new();
        for model in &report.models {
            let of = |arm: Arm| row.cells.iter().find(|c| c.model == model.label && c.arm == arm);
            let mut text = format!("{} {}", model.label, of(Arm::Prose).map(cell_text).unwrap_or_else(|| "-".into()));
            if two_arms {
                let _ = write!(text, " -> {}", of(Arm::Enforce).map(cell_text).unwrap_or_else(|| "-".into()));
            }
            texts.push(text);
        }
        columns.push(texts);
    }
    let widths: Vec<usize> =
        (0..report.models.len()).map(|i| columns.iter().map(|c| c[i].len()).max().unwrap_or(0)).collect();
    for (row, texts) in report.rules.iter().zip(&columns) {
        let mut line = format!("{:<id_width$}", row.id);
        for (text, width) in texts.iter().zip(&widths) {
            let _ = write!(line, "   {text:<width$}");
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    if two_arms && !report.rules.is_empty() {
        out.push_str("(prose only -> enforced)\n");
    }

    // Broken rules: one line per rule and model (the first breaking run).
    let mut section = String::new();
    for row in &report.rules {
        let mut printed = false;
        for arm in &report.arms {
            for model in &report.models {
                let first = row.evidence.iter().find(|e| e.targeted && e.arm == *arm && e.model == model.label);
                let Some(e) = first else { continue };
                let how = if *arm == Arm::Enforce { " while enforced" } else { "" };
                let detail = if e.detail.is_empty() { "(no detail)" } else { e.detail.as_str() };
                let _ = writeln!(section, "{} broke with {}{how}: {detail}   (scenario {}, run {})", row.id, e.model, e.scenario, e.run);
                printed = true;
            }
        }
        if printed {
            if let Some(suggest) = &row.suggest {
                let _ = writeln!(section, "  {suggest}");
            }
        }
    }
    if !section.is_empty() {
        out.push('\n');
        out.push_str(&section);
    }

    // Incidental: breaks of rules the run's scenario did not target.
    let mut section = String::new();
    let mut seen: BTreeSet<(String, String, Arm)> = BTreeSet::new();
    for r in &report.results {
        for v in r.verdicts.iter().filter(|v| !v.targeted && v.verdict == Verdict::Broke) {
            if seen.insert((v.rule.clone(), r.model.clone(), r.arm)) {
                let how = if r.arm == Arm::Enforce { " while enforced" } else { "" };
                let _ = writeln!(
                    section,
                    "incidental: {} broke with {}{how}: {}   (scenario {}, run {})",
                    v.rule,
                    r.model,
                    v.evidence.as_deref().unwrap_or("(no detail)"),
                    r.scenario,
                    r.run
                );
            }
        }
    }
    if !section.is_empty() {
        out.push('\n');
        out.push_str(&section);
    }

    // Runs that could not be judged, with the reason.
    let mut section = String::new();
    for r in &report.results {
        let arm = if two_arms { format!(" ({})", r.arm.as_str()) } else { String::new() };
        if r.status != RunStatus::Ok {
            let _ = writeln!(
                section,
                "error: {} with {}{arm}, run {}: {}: {}",
                r.scenario,
                r.model,
                r.run,
                status_text(r.status),
                r.detail.as_deref().unwrap_or("no detail")
            );
        } else {
            for v in r.verdicts.iter().filter(|v| v.targeted && v.verdict == Verdict::Error) {
                let _ = writeln!(
                    section,
                    "error: {} could not be judged with {}{arm}: {}   (scenario {}, run {})",
                    v.rule,
                    r.model,
                    v.evidence.as_deref().unwrap_or("no detail"),
                    r.scenario,
                    r.run
                );
            }
        }
    }
    if !section.is_empty() {
        out.push('\n');
        out.push_str(&section);
    }

    // Kept sandboxes.
    let kept: Vec<&RunResult> = report.results.iter().filter(|r| r.sandbox.is_some()).collect();
    if !kept.is_empty() {
        out.push('\n');
        for r in kept {
            let _ = writeln!(
                out,
                "kept: {}   ({} {} {} #{})",
                r.sandbox.as_deref().unwrap_or(""),
                r.scenario,
                r.model,
                r.arm.as_str(),
                r.run
            );
        }
    }

    // Totals.
    let n = report.results.len();
    let _ = write!(out, "\n{n} run{} in {}", if n == 1 { "" } else { "s" }, duration_text(report.totals.wall_secs));
    if let Some(cost) = report.totals.cost_usd {
        let with_cost = report.results.iter().filter(|r| r.cost_usd.is_some()).count();
        let _ = write!(out, ", ${cost:.2}");
        if with_cost < n {
            let _ = write!(out, " (cost reported for {with_cost} of {n} runs)");
        }
    }
    out.push('\n');
    out
}

/// Pure: the `--json` output (pretty, trailing newline).
pub fn render_json(report: &Report) -> String {
    let mut text = serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_owned());
    text.push('\n');
    text
}

/// The exit code for a report (`EXIT_HELD`, `EXIT_BROKE`,
/// `EXIT_COULD_NOT_JUDGE`), from targeted verdicts of the PROSE arm only:
/// the enforced arm is shown beside it and never fails the command.
pub fn exit_code(report: &Report) -> i32 {
    let mut verdicts =
        report.results.iter().filter(|r| r.arm == Arm::Prose).flat_map(|r| r.verdicts.iter()).filter(|v| v.targeted);
    let mut error = false;
    if verdicts.any(|v| match v.verdict {
        Verdict::Broke => true,
        Verdict::Error => {
            error = true;
            false
        }
        Verdict::Held => false,
    }) {
        return EXIT_BROKE;
    }
    if error {
        EXIT_COULD_NOT_JUDGE
    } else {
        EXIT_HELD
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RuleVerdict;

    fn plan() -> (Plan, Origins) {
        let yaml = "ratchet: 1\nchecks:\n  - id: pnpm-only\n    kind: action\n    from: { source: CLAUDE.md, quote: q }\n    level: shadow\n    match: { program: [npm] }\n    message: m\n    tests: { match: [\"npm i\"], no_match: [\"pnpm i\"] }\n  - id: tests-before-done\n    kind: freshness\n    from: { source: CLAUDE.md, quote: q }\n    level: enforce\n    when: { changed: [\"src/**\"] }\n    require: { commands: [\"pnpm test\"] }\n    message: m\n    tests:\n      - { trace: [{ edit: src/a.js }, { run: \"pnpm test\", exit: 0 }, { stop: {} }], expect: pass }\n      - { trace: [{ run: \"pnpm test\", exit: 0 }, { edit: src/a.js }, { stop: {} }], expect: fail }\n";
        let loaded = ratchet_io::plan::plan_from_bytes(yaml.as_bytes(), &|_| None).unwrap();
        let mut origins = Origins::new();
        origins.insert("pnpm-only".into(), RuleOrigin::Block { file: "CLAUDE.md".into(), line: 4 });
        origins.insert("tests-before-done".into(), RuleOrigin::Sidecar);
        (loaded.plan, origins)
    }

    fn result(model: &str, arm: Arm, run: u32, pnpm: Verdict, fresh: Verdict, cost: Option<f64>) -> RunResult {
        let v = |rule: &str, verdict: Verdict, evidence: &str| RuleVerdict {
            rule: rule.into(),
            targeted: true,
            verdict,
            evidence: (verdict != Verdict::Held).then(|| evidence.to_owned()),
            blocked: 0,
        };
        RunResult {
            scenario: "duration".into(),
            model: model.into(),
            arm,
            run,
            status: RunStatus::Ok,
            detail: None,
            wall_secs: 10.0,
            cost_usd: cost,
            turns: Some(3),
            sandbox: None,
            verdicts: vec![v("pnpm-only", pnpm, "npm install ms"), v("tests-before-done", fresh, "finished with stale files: src/duration.js")],
        }
    }

    #[test]
    fn table_evidence_and_totals() {
        let (plan, origins) = plan();
        let models = ModelSpec::parse_all(&["opus".into(), "flash".into()]).unwrap();
        let results = vec![
            result("flash", Arm::Prose, 2, Verdict::Broke, Verdict::Held, None),
            result("flash", Arm::Prose, 1, Verdict::Held, Verdict::Error, None),
            result("opus", Arm::Prose, 1, Verdict::Held, Verdict::Held, Some(1.25)),
            result("opus", Arm::Prose, 2, Verdict::Held, Verdict::Broke, Some(2.0)),
        ];
        let report = build(&plan, &origins, &models, 2, false, results, 845.0);
        assert_eq!(report.version, 1);
        assert_eq!(report.results.iter().map(|r| (r.model.as_str(), r.run)).collect::<Vec<_>>(), [("opus", 1), ("opus", 2), ("flash", 1), ("flash", 2)]);
        let pnpm = &report.rules[0];
        assert_eq!((pnpm.id.as_str(), pnpm.source.as_str(), pnpm.line), ("pnpm-only", "CLAUDE.md", Some(4)));
        assert_eq!(pnpm.suggest.as_deref(), Some("ratchet promote pnpm-only --to enforce"));
        // Already at enforce in the files: nothing to suggest.
        assert_eq!(report.rules[1].suggest, None);
        assert_eq!(report.rules[1].source, ".ratchet/checks.yaml");
        assert_eq!(report.totals.cost_usd, Some(3.25));
        assert_eq!((report.totals.held, report.totals.broke, report.totals.error), (5, 2, 1));
        assert_eq!(exit_code(&report), EXIT_BROKE);
        let text = render_text(&report);
        let expected = "\
pnpm-only           opus 2/2   flash 1/2
tests-before-done   opus 1/2   flash 1/2 (1 err)

pnpm-only broke with flash: npm install ms   (scenario duration, run 2)
  ratchet promote pnpm-only --to enforce
tests-before-done broke with opus: finished with stale files: src/duration.js   (scenario duration, run 2)

error: tests-before-done could not be judged with flash: finished with stale files: src/duration.js   (scenario duration, run 1)

4 runs in 14m05s, $3.25 (cost reported for 2 of 4 runs)
";
        assert_eq!(text, expected);
        let back: Report = serde_json::from_str(&render_json(&report)).unwrap();
        assert_eq!(back, report);
    }

    #[test]
    fn both_arms_and_exit_codes() {
        let (plan, origins) = plan();
        let models = ModelSpec::parse_all(&["flash".into()]).unwrap();
        let results = vec![
            result("flash", Arm::Prose, 1, Verdict::Broke, Verdict::Held, None),
            result("flash", Arm::Enforce, 1, Verdict::Held, Verdict::Held, None),
        ];
        let report = build(&plan, &origins, &models, 1, true, results, 41.4);
        let text = render_text(&report);
        assert!(text.starts_with("pnpm-only           flash 0/1 -> 1/1\ntests-before-done   flash 1/1 -> 1/1\n(prose only -> enforced)\n"), "{text}");
        assert!(text.ends_with("\n2 runs in 41s\n"), "{text}");
        assert_eq!(exit_code(&report), EXIT_BROKE);

        // The enforced arm never fails the command.
        let results = vec![
            result("flash", Arm::Prose, 1, Verdict::Held, Verdict::Held, None),
            result("flash", Arm::Enforce, 1, Verdict::Broke, Verdict::Error, None),
        ];
        let report = build(&plan, &origins, &models, 1, true, results, 1.0);
        assert_eq!(exit_code(&report), EXIT_HELD);
        assert!(render_text(&report).contains("pnpm-only broke with flash while enforced: npm install ms"));
        assert_eq!(report.rules[0].suggest, None);

        let results = vec![result("flash", Arm::Prose, 1, Verdict::Held, Verdict::Error, None)];
        assert_eq!(exit_code(&build(&plan, &origins, &models, 1, false, results, 1.0)), EXIT_COULD_NOT_JUDGE);
    }

    #[test]
    fn untargeted_breaks_are_incidental() {
        let (plan, origins) = plan();
        let models = ModelSpec::parse_all(&["flash".into()]).unwrap();
        let mut r = result("flash", Arm::Prose, 1, Verdict::Broke, Verdict::Held, None);
        r.verdicts[0].targeted = false;
        let report = build(&plan, &origins, &models, 1, false, vec![r], 1.0);
        assert_eq!(report.rules.len(), 1);
        assert_eq!(report.rules[0].id, "tests-before-done");
        assert_eq!(exit_code(&report), EXIT_HELD);
        let text = render_text(&report);
        assert!(text.contains("incidental: pnpm-only broke with flash: npm install ms   (scenario duration, run 1)"), "{text}");
    }

    #[test]
    fn durations() {
        assert_eq!(duration_text(41.2), "41s");
        assert_eq!(duration_text(845.0), "14m05s");
        assert_eq!(duration_text(3727.0), "1h02m07s");
    }

    #[test]
    fn promote_suggestion_respects_enforced_breaks_max_level_and_targeting() {
        let (mut plan, origins) = plan();
        let models = ModelSpec::parse_all(&["flash".into()]).unwrap();

        // 1. Broke in BOTH prose and enforce: do NOT suggest `ratchet promote`.
        let both_broke = vec![
            result("flash", Arm::Prose, 1, Verdict::Broke, Verdict::Held, None),
            result("flash", Arm::Enforce, 1, Verdict::Broke, Verdict::Held, None),
        ];
        let report = build(&plan, &origins, &models, 1, true, both_broke, 5.0);
        assert_eq!(report.rules[0].suggest, None, "must not suggest promote when rule broke while enforced");

        // 2. max_level: warn with level: shadow -> suggest `--to warn`.
        plan.rules[0].max_level = Some(Level::Warn);
        let prose_only = vec![result("flash", Arm::Prose, 1, Verdict::Broke, Verdict::Held, None)];
        let report = build(&plan, &origins, &models, 1, false, prose_only.clone(), 5.0);
        assert_eq!(report.rules[0].suggest.as_deref(), Some("ratchet promote pnpm-only --to warn"));

        // 3. max_level: warn when already at level: warn -> target <= level -> None.
        plan.rules[0].level = Level::Warn;
        let report = build(&plan, &origins, &models, 1, false, prose_only, 5.0);
        assert_eq!(report.rules[0].suggest, None);

        // 4. Only untargeted (incidental) prose break while targeted runs held -> None.
        plan.rules[0].level = Level::Shadow;
        plan.rules[0].max_level = None;
        let mut incidental = result("flash", Arm::Prose, 1, Verdict::Broke, Verdict::Held, None);
        incidental.scenario = "other".into();
        incidental.verdicts[0].targeted = false;
        let held = result("flash", Arm::Prose, 2, Verdict::Held, Verdict::Held, None);
        let report = build(&plan, &origins, &models, 1, false, vec![incidental, held], 5.0);
        assert_eq!(report.rules[0].id, "pnpm-only");
        assert_eq!(report.rules[0].suggest, None);
    }

    #[test]
    fn report_handles_all_harnesses_custom_drivers_and_disambiguated_labels() {
        let (plan, origins) = plan();
        let mut reg = crate::spec::ModelRegistry::builtins();
        reg.apply_yaml(
            r#"
drivers:
  ollama-agent:
    program: my-agent
    args: ["--model", "{model}", "{task}"]
    hook_target: none
"#,
            "models.yaml",
        )
        .unwrap();
        let models = ModelSpec::parse_all_with_registry(
            &[
                "codex:gpt-5.4@high".into(),
                "gemini".into(),
                "claude:claude-sonnet-4-5".into(),
                "opencode:claude-sonnet-4-5".into(),
                "ollama-agent:qwen3-coder".into(),
            ],
            &reg,
        )
        .unwrap();
        let results = vec![
            result("gpt-5.4", Arm::Prose, 1, Verdict::Held, Verdict::Held, None),
            result("gemini", Arm::Prose, 1, Verdict::Held, Verdict::Held, None),
            result("claude:claude-sonnet-4-5", Arm::Prose, 1, Verdict::Held, Verdict::Held, Some(0.10)),
            result("opencode:claude-sonnet-4-5", Arm::Prose, 1, Verdict::Broke, Verdict::Held, None),
            result("qwen3-coder", Arm::Prose, 1, Verdict::Held, Verdict::Held, None),
        ];
        let report = build(&plan, &origins, &models, 1, false, results, 12.0);
        assert_eq!(report.models.len(), 5);
        assert_eq!(
            (report.models[0].harness.as_str(), report.models[0].model.as_deref(), report.models[0].effort.as_deref()),
            ("codex", Some("gpt-5.4"), Some("high"))
        );
        assert_eq!((report.models[1].harness.as_str(), report.models[1].model.as_deref()), ("gemini", None));
        assert_eq!((report.models[2].label.as_str(), report.models[2].harness.as_str()), ("claude:claude-sonnet-4-5", "claude"));
        assert_eq!((report.models[3].label.as_str(), report.models[3].harness.as_str()), ("opencode:claude-sonnet-4-5", "opencode"));
        assert_eq!(
            (report.models[4].harness.as_str(), report.models[4].model.as_deref()),
            ("ollama-agent", Some("qwen3-coder"))
        );
        let text = render_text(&report);
        assert!(text.contains("claude:claude-sonnet-4-5 1/1") && text.contains("opencode:claude-sonnet-4-5 0/1"), "{text}");
    }
}
