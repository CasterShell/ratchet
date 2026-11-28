//! Loading the plan from disk. OWNER FORMAT (was Owner C).
//!
//! The loaded plan = the rules of `.ratchet/checks.yaml` (when the file
//! exists) + the rule blocks of the guidance files (`crate::skills`), with
//! ids unique across both. Contract: docs/SKILL-FORMAT.md sections 5 and 6.
//!
//! Three loaders, one combiner (`combine`):
//! - `load_plan`: the working tree, strict (CLI). Refreshes the plan cache.
//! - `load_session_plan`: the working tree, lenient (hooks). Served from
//!   the plan cache; markdown and YAML are parsed only when an input
//!   changed.
//! - `load_plan_at`: a commit, strict (CI). Never touches the cache.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Instant, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use ratchet_core::skill::{self as skill_types, BlockKind, Code, Origins, Pos, RuleOrigin, Scenario};
use ratchet_core::types::{Fixtures, Level, Plan, Rule, MAX_CHECKS_BYTES, SCHEMA_VERSION};
use ratchet_syntax::checks::{self, Diagnostic};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::skills::{self, SkillSet};
use crate::{git, paths, state};

/// Guidance files larger than this are not searched for quotes.
const MAX_SOURCE_BYTES: u64 = 1024 * 1024;

/// A loaded plan with its non-fatal diagnostics.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    /// checks.yaml rules in file order, then block rules in (file, line)
    /// order. `source_hash` covers every contributing file (section 5).
    pub plan: Plan,
    pub warnings: Vec<Diagnostic>,
    /// Where each rule of `plan` is defined. Every rule id has an entry.
    pub origins: Origins,
    /// The scenario blocks of the guidance files, in (file, line) order,
    /// names unique.
    pub scenarios: Vec<Scenario>,
}

fn sidecar_origins(plan: &Plan) -> Origins {
    plan.rules.iter().map(|r| (r.id.clone(), RuleOrigin::Sidecar)).collect()
}

/// Reads the checks file, at most one byte past the size limit (so the
/// parser can report "too large" without the whole file in memory).
fn read_checks(root: &Path) -> Result<Option<Vec<u8>>> {
    let path = paths::checks_path(root);
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CHECKS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(Some(bytes))
}

/// True for a repo-relative path that stays inside the repo.
fn inside_repo(rel: &str) -> bool {
    !rel.is_empty() && Path::new(rel).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Reads a rule's source file under `root`. Paths that leave the repo are
/// refused.
fn read_source(root: &Path, rel: &str) -> Option<String> {
    if !inside_repo(rel) {
        return None;
    }
    let path = root.join(rel);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SOURCE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn parse(bytes: &[u8]) -> Result<checks::Parsed> {
    checks::parse_checks(bytes).map_err(|errors| {
        let list: Vec<String> = errors.iter().map(|d| d.to_string()).collect();
        anyhow!("{} is invalid: {}", paths::CHECKS_FILE, list.join("; "))
    })
}

fn sha_hex(bytes: &[u8]) -> String {
    paths::hex(&Sha256::digest(bytes))
}

// ---------------------------------------------------------------------------
// Combining checks.yaml rules with block rules
// ---------------------------------------------------------------------------

/// The plan of one tree, before the strict or lenient policy is applied.
struct Combined {
    plan: Plan,
    origins: Origins,
    scenarios: Vec<Scenario>,
    /// E001 of blocks that did not compile, E002 of later definitions of an
    /// id, E001 of scenarios that target an unknown rule. Sorted.
    problems: Vec<skill_types::Diagnostic>,
}

fn rule_block_count(set: &SkillSet) -> usize {
    set.files.iter().flat_map(|f| &f.blocks).filter(|b| b.kind == BlockKind::Rule).count()
}

/// True when the diagnostic points into a scenario block.
fn in_scenario_block(set: &SkillSet, d: &skill_types::Diagnostic) -> bool {
    set.files.iter().filter(|f| f.path == d.file).flat_map(|f| &f.blocks).any(|b| {
        b.kind == BlockKind::Scenario && b.open_line <= d.line && d.line <= b.close_line
    })
}

/// `Plan::source_hash`: the checks.yaml hash alone when no guidance file
/// has a rule block (so existing hook stamps stay valid); otherwise a hash
/// over the checks.yaml hash and each such file.
fn source_hash(sidecar_hash: Option<&str>, set: &SkillSet, hashes: &BTreeMap<String, String>) -> String {
    let with_blocks: Vec<&str> = set
        .files
        .iter()
        .filter(|f| f.blocks.iter().any(|b| b.kind == BlockKind::Rule))
        .map(|f| f.path.as_str())
        .collect();
    if with_blocks.is_empty() {
        return sidecar_hash.unwrap_or_default().to_owned();
    }
    let mut hasher = Sha256::new();
    match sidecar_hash {
        Some(hash) => hasher.update(hash.as_bytes()),
        None => hasher.update([b'0'; 64]),
    }
    let mut sorted = with_blocks;
    sorted.sort_unstable();
    for path in sorted {
        hasher.update(path.as_bytes());
        hasher.update([0u8]);
        hasher.update(hashes.get(path).map(String::as_bytes).unwrap_or_default());
    }
    paths::hex(&hasher.finalize())
}

/// Gives every scenario a name of its own: a taken name gets `-2`, `-3`,
/// ... in (file, line) order.
fn unique_names(scenarios: &mut [Scenario]) {
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for scenario in scenarios {
        if !taken.insert(scenario.name.clone()) {
            let mut n = 2usize;
            let name = loop {
                let candidate = format!("{}-{n}", scenario.name);
                if !taken.contains(&candidate) {
                    break candidate;
                }
                n += 1;
            };
            taken.insert(name.clone());
            scenario.name = name;
        }
    }
}

/// `sidecar` is the parsed checks.yaml (rules in file order) when there is
/// one. The first definition of an id wins: checks.yaml, then blocks in
/// (file, line) order.
fn combine(sidecar: Option<Plan>, set: &SkillSet, hashes: &BTreeMap<String, String>) -> Combined {
    let sidecar_hash = sidecar.as_ref().map(|p| p.source_hash.clone());
    let version = sidecar.as_ref().map(|p| p.version).unwrap_or(SCHEMA_VERSION);
    let mut rules: Vec<Rule> = sidecar.map(|p| p.rules).unwrap_or_default();
    let mut origins: Origins = rules.iter().map(|r| (r.id.clone(), RuleOrigin::Sidecar)).collect();
    let mut problems = set.diagnostics.clone();
    for block in &set.rules {
        let RuleOrigin::Block { file, line } = &block.origin else { continue };
        if let Some(first) = origins.get(&block.rule.id) {
            let whereabouts = match first {
                RuleOrigin::Sidecar => format!("in {}", paths::CHECKS_FILE),
                RuleOrigin::Block { file, line } => format!("at {file}:{line}"),
            };
            problems.push(
                skill_types::Diagnostic::new(
                    Code::E002,
                    file,
                    Pos::new(*line, 1),
                    format!("rule `{}` is already defined {whereabouts}", block.rule.id),
                )
                .with_hint("give one of the two its own `id:`")
                .with_rule(&block.rule.id),
            );
            continue;
        }
        origins.insert(block.rule.id.clone(), block.origin.clone());
        rules.push(block.rule.clone());
    }
    let mut scenarios = set.scenarios.clone();
    unique_names(&mut scenarios);
    problems.extend(ratchet_syntax::skill::unknown_scenario_rules(&scenarios, &|id| origins.contains_key(id)));
    problems.sort();
    let source_hash = source_hash(sidecar_hash.as_deref(), set, hashes);
    Combined { plan: Plan { version, rules, source_hash }, origins, scenarios, problems }
}

/// Fills `from.line` of block rules that carry their own `from` (a `kind:`
/// block with `from:`); every other block rule already has its block line.
fn fill_block_quote_lines(plan: &mut Plan, origins: &Origins, read_source: &dyn Fn(&str) -> Option<String>) {
    let mut cache: BTreeMap<String, Option<String>> = BTreeMap::new();
    for rule in &mut plan.rules {
        if rule.from.line.is_some() || !matches!(origins.get(&rule.id), Some(RuleOrigin::Block { .. })) {
            continue;
        }
        let text = cache.entry(rule.from.source.clone()).or_insert_with(|| read_source(&rule.from.source));
        if let Some(at) = text.as_ref().and_then(|t| t.find(&rule.from.quote).map(|at| (t, at))).map(|(t, at)| t[..at].matches('\n').count() + 1) {
            rule.from.line = u32::try_from(at).ok();
        }
    }
}

/// The strict policy (CLI, CI): any problem is an error.
fn strict(
    checks_bytes: Option<&[u8]>,
    set: &SkillSet,
    hashes: &BTreeMap<String, String>,
    read_source: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<Loaded>> {
    if checks_bytes.is_none() && rule_block_count(set) == 0 {
        return Ok(None);
    }
    let (sidecar, warnings) = match checks_bytes {
        Some(bytes) => {
            let parsed = parse(bytes)?;
            let mut plan = parsed.plan;
            let mut warnings = parsed.warnings;
            warnings.extend(checks::verify_quotes(&mut plan, read_source));
            (Some(plan), warnings)
        }
        None => (None, Vec::new()),
    };
    let mut combined = combine(sidecar, set, hashes);
    if !combined.problems.is_empty() {
        let list: Vec<String> = combined.problems.iter().map(|d| d.headline()).collect();
        bail!("{}", list.join("; "));
    }
    fill_block_quote_lines(&mut combined.plan, &combined.origins, read_source);
    Ok(Some(Loaded { plan: combined.plan, warnings, origins: combined.origins, scenarios: combined.scenarios }))
}

/// The lenient policy (hooks): a rule that does not validate is skipped
/// and reported; the rest work.
fn lenient(
    checks_bytes: Option<&[u8]>,
    set: &SkillSet,
    hashes: &BTreeMap<String, String>,
    read_source: &dyn Fn(&str) -> Option<String>,
) -> CachedPlan {
    if checks_bytes.is_none() && rule_block_count(set) == 0 {
        return CachedPlan::Missing;
    }
    let mut skipped: Vec<String> = Vec::new();
    let sidecar = match checks_bytes {
        None => None,
        Some(bytes) => match checks::parse_checks_lenient(bytes) {
            Ok((parsed, left_out)) => {
                skipped.extend(left_out.iter().map(|d| d.to_string()));
                Some(parsed.plan)
            }
            Err(errors) => {
                let list: Vec<String> = errors.iter().take(3).map(|d| d.to_string()).collect();
                return CachedPlan::Invalid { why: list.join("; ") };
            }
        },
    };
    let Combined { mut plan, origins, problems, .. } = combine(sidecar, set, hashes);
    // A scenario is not the hooks' business: only rule problems are told.
    skipped.extend(
        problems.iter().filter(|d| !in_scenario_block(set, d)).map(|d| format!("{}:{}: {}", d.file, d.line, d.message)),
    );
    // Only rules that can speak need `from.line`; each source is read once.
    let speaking: BTreeSet<String> = plan
        .rules
        .iter()
        .filter(|r| r.level != Level::Shadow && r.from.line.is_none())
        .map(|r| r.from.source.clone())
        .collect();
    if !speaking.is_empty() {
        let cache: RefCell<BTreeMap<String, Option<String>>> = RefCell::new(BTreeMap::new());
        let reader = |rel: &str| -> Option<String> {
            if !speaking.contains(rel) {
                return None;
            }
            cache.borrow_mut().entry(rel.to_owned()).or_insert_with(|| read_source(rel)).clone()
        };
        // Block rules keep the line of their block.
        let block_lines: BTreeMap<String, u32> =
            plan.rules.iter().filter_map(|r| r.from.line.map(|l| (r.id.clone(), l))).collect();
        let _ = checks::verify_quotes(&mut plan, &reader);
        for rule in &mut plan.rules {
            if let Some(line) = block_lines.get(&rule.id) {
                rule.from.line = Some(*line);
            }
        }
    }
    CachedPlan::Ready { plan, skipped, origins }
}

// ---------------------------------------------------------------------------
// The working tree
// ---------------------------------------------------------------------------

/// What the working tree holds: the inputs with their stamps (taken BEFORE
/// each file is read), the checks file, the guidance files.
struct Gathered {
    inputs: RefCell<BTreeMap<String, InputStamp>>,
    checks: Option<Vec<u8>>,
    set: SkillSet,
    /// Path -> SHA-256 of each guidance file read.
    hashes: BTreeMap<String, String>,
}

fn gather(root: &Path) -> Result<Gathered> {
    // 1-pass race-safe stamping: checks.yaml is stamped before read_checks,
    // each watched directory is stamped before read_dir, and each discovered
    // file is stamped before load_skill_set reads its contents.
    let checks_stamp = stamp(root, paths::CHECKS_FILE);
    let (found, mut inputs) = skills::discover_with_stamps(root)?;
    inputs.insert(paths::CHECKS_FILE.to_owned(), checks_stamp);
    let checks = read_checks(root)?;
    let hashes: RefCell<BTreeMap<String, String>> = RefCell::new(BTreeMap::new());
    let set = skills::load_skill_set(&found.files, &|rel| {
        let text = skills::read_guidance(root, rel)?;
        hashes.borrow_mut().insert(rel.to_owned(), sha_hex(text.as_bytes()));
        Some(text)
    });
    Ok(Gathered { inputs: RefCell::new(inputs), checks, set, hashes: hashes.into_inner() })
}

/// Strips `Rule::tests` fixtures (`Fixtures::None`) from a cached plan so
/// `plan.cache.json` stays lean on the hook hot path. Non-cache loaders
/// (`load_plan`, `load_plan_at`, `load_sidecar`) retain full fixtures.
fn strip_fixtures(plan: &mut Plan) {
    for rule in &mut plan.rules {
        rule.tests = Fixtures::None;
    }
}

impl Gathered {
    /// Reads a `from.source`, recording its stamp first.
    fn read_source(&self, root: &Path, rel: &str) -> Option<String> {
        if inside_repo(rel) {
            self.inputs.borrow_mut().entry(rel.to_owned()).or_insert_with(|| stamp(root, rel));
        }
        read_source(root, rel)
    }

    fn into_cache(self, mut result: CachedPlan) -> PlanCache {
        if let CachedPlan::Ready { ref mut plan, .. } = result {
            strip_fixtures(plan);
        }
        let inputs = self.inputs.into_inner().into_iter().map(|(path, stamp)| CacheInput { path, stamp }).collect();
        PlanCache { v: PLAN_CACHE_VERSION, binary: binary_id().to_owned(), inputs, result }
    }
}

/// The strict loader of the CLI: `<root>/.ratchet/checks.yaml` (when it
/// exists) plus the rule blocks and scenarios of the guidance files, with
/// quote lines filled (reading sources under `root`). `Ok(None)` when
/// there is no checks file AND no rule block. An invalid checks file, a
/// block that does not compile (E001), a duplicate id (E002) or a scenario
/// that targets an unknown rule is one `anyhow` error listing the problems
/// as `file:line:col: error[E001]: message`. Overrides are NOT applied.
///
/// On success the plan cache is refreshed when this repository already has
/// a state directory, so the next hook call does not have to compile.
pub fn load_plan(root: &Path) -> Result<Option<Loaded>> {
    let gathered = gather(root)?;
    let loaded = strict(gathered.checks.as_deref(), &gathered.set, &gathered.hashes, &|rel| gathered.read_source(root, rel))?;
    let state_dir = paths::state_dir(root);
    if state_dir.is_dir() {
        let result = match &loaded {
            Some(l) => CachedPlan::Ready { plan: l.plan.clone(), skipped: Vec::new(), origins: l.origins.clone() },
            None => CachedPlan::Missing,
        };
        // Best effort: a cache that cannot be written is rebuilt by a hook.
        let _ = write_cache(&state_dir, &gathered.into_cache(result));
    }
    Ok(loaded)
}

/// The rules of `.ratchet/checks.yaml` alone, strict, without the rule
/// blocks: for `ratchet lint`, which reports block problems itself and so
/// cannot use `load_plan` (it fails on them). `Ok(None)` without the file.
pub fn load_sidecar(root: &Path) -> Result<Option<Loaded>> {
    let Some(bytes) = read_checks(root)? else { return Ok(None) };
    plan_from_bytes(&bytes, &|rel| read_source(root, rel)).map(Some)
}

/// What a hook finds in the working tree.
#[derive(Debug, Clone)]
pub enum SessionPlan {
    /// No checks file and no rule block: nothing to do.
    Missing,
    /// The checks file cannot be used at all (not YAML, no `ratchet: 1`,
    /// ...). A state of the user's configuration, not an internal error: it
    /// never counts toward the circuit breaker.
    Invalid(String),
    /// The usable rules, plus one `<id or file:line>: problem` line per
    /// rule that did not validate and was left out.
    Ready { plan: Plan, skipped: Vec<String> },
}

/// The lenient loader of the hooks. HOT PATH: PreToolUse p50 <= 5 ms.
///
/// Served from the plan cache (`read_cache`: one small JSON file and one
/// `stat` per recorded input). Only when an input changed, or there is no
/// cache, is anything parsed (`build_cache`), and the result is written
/// back for the next call when the state directory exists; a cache that
/// cannot be written is not an error.
///
/// A check or block that does not validate is skipped and the rest keep
/// working; a later definition of an id is skipped (checks.yaml before
/// blocks, then (file, line) order). `ratchet wrong` overrides and
/// `force_level` from `state_dir` are applied after the cache: they are
/// per machine and change without any input changing. `Err` only when the
/// checks file exists and cannot be read.
pub fn load_session_plan(root: &Path, state_dir: &Path) -> Result<SessionPlan> {
    let cached = match read_cache(root, state_dir) {
        Some(cache) => cache,
        None => {
            let cache = build_cache(root)?;
            // A hook that has nothing to say creates no state: the cache
            // is written only into a state directory that exists (`ratchet
            // sync` makes it, see `warm_cache`). Best effort.
            if state_dir.is_dir() {
                let _ = write_cache(state_dir, &cache);
            }
            cache
        }
    };
    let (plan, skipped) = match cached.result {
        CachedPlan::Missing => return Ok(SessionPlan::Missing),
        CachedPlan::Invalid { why } => return Ok(SessionPlan::Invalid(why)),
        CachedPlan::Ready { plan, skipped, .. } => (plan, skipped),
    };
    let overrides = state::load_overrides(state_dir);
    let mut plan = plan.with_overrides(&overrides.wrong);
    // The model-test sandbox switch (docs/SKILL-FORMAT.md section 8.3):
    // it is how `ratchet test --models` observes without blocking.
    if let Some(level) = overrides.force_level {
        plan = plan.with_forced_level(level);
    }
    Ok(SessionPlan::Ready { plan, skipped })
}

/// Parses rules from bytes read elsewhere (the base commit in CI), filling
/// quote lines through `read_source`. checks.yaml only.
pub fn plan_from_bytes(bytes: &[u8], read_source: &dyn Fn(&str) -> Option<String>) -> Result<Loaded> {
    let parsed = parse(bytes)?;
    let mut plan = parsed.plan;
    let mut warnings = parsed.warnings;
    warnings.extend(checks::verify_quotes(&mut plan, read_source));
    let origins = sidecar_origins(&plan);
    Ok(Loaded { plan, warnings, origins, scenarios: Vec::new() })
}

/// The plan as of commit `rev`, for `ratchet check --ci`: `checks.yaml` at
/// that commit plus the rule blocks of the guidance files at that commit
/// (`skills::discover_at`, read with `git cat-file`). `Ok(None)` when the
/// commit has neither. Strict like `load_plan`. `read_source` fills quote
/// lines of checks.yaml rules.
///
/// The no-weaken check compares `load_plan_at(base)` with
/// `load_plan_at(head)` through `ratchet_syntax::weaken::weakenings`, so a
/// block rule that is removed, lowered or narrowed at the head is reported
/// exactly like a checks.yaml rule: nothing else in the CI command needs to
/// know where a rule lives.
pub fn load_plan_at(
    root: &Path,
    rev: &str,
    read_source: &dyn Fn(&str) -> Option<String>,
    deadline: Instant,
) -> Result<Option<Loaded>> {
    let checks_bytes = git::show_file(root, rev, paths::CHECKS_FILE, deadline)?;
    let files = skills::discover_at(root, rev, deadline)?;
    let hashes: RefCell<BTreeMap<String, String>> = RefCell::new(BTreeMap::new());
    let failed: RefCell<Option<anyhow::Error>> = RefCell::new(None);
    let set = skills::load_skill_set(&files, &|rel| match git::show_file(root, rev, rel, deadline) {
        Ok(bytes) => {
            let bytes = bytes?;
            hashes.borrow_mut().insert(rel.to_owned(), sha_hex(&bytes));
            String::from_utf8(bytes).ok()
        }
        Err(e) => {
            failed.borrow_mut().get_or_insert(e);
            None
        }
    });
    // A file that could not be read is not "a file without rules".
    if let Some(e) = failed.into_inner() {
        return Err(e.context(format!("reading the guidance files of {rev}")));
    }
    strict(checks_bytes.as_deref(), &set, &hashes.into_inner(), read_source)
}

/// Sets the level of rule `id` in the file that defines it and returns
/// that file's repo-relative path (for the message of `promote` /
/// `demote`). A checks.yaml rule is edited with `checks::set_level`; a
/// block rule with `ratchet_syntax::skill::set_block_level` at its
/// `RuleOrigin::Block` line. `reason` is recorded next to the level
/// (`reason:`), which is what lets the no-weaken check pass. The file is
/// replaced atomically; nothing else in it changes.
pub fn set_rule_level(root: &Path, id: &str, level: Level, reason: Option<&str>) -> Result<String> {
    // Where the rule lives. A plan that does not load (some other rule is
    // broken) still lets a checks.yaml rule be edited, as before.
    let origin = match load_plan(root) {
        Ok(Some(loaded)) => loaded.origins.get(id).cloned(),
        Ok(None) => None,
        Err(e) if !paths::checks_path(root).exists() => return Err(e),
        Err(_) => None,
    };
    match origin {
        Some(RuleOrigin::Block { file, line }) => {
            let path = root.join(&file);
            let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
            let updated =
                ratchet_syntax::skill::set_block_level(&text, line, level, reason).map_err(|d| anyhow!("{d} ({file}:{line})"))?;
            if updated != text {
                state::write_atomic(&path, updated.as_bytes()).with_context(|| format!("cannot write {}", path.display()))?;
            }
            Ok(file)
        }
        Some(RuleOrigin::Sidecar) | None => {
            let path = paths::checks_path(root);
            if origin.is_none() && !path.exists() {
                bail!("no check named `{id}`");
            }
            let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
            let updated = checks::set_level(&text, id, level, reason).map_err(|d| anyhow!("{d}"))?;
            state::write_atomic(&path, updated.as_bytes()).with_context(|| format!("cannot write {}", path.display()))?;
            Ok(paths::CHECKS_FILE.to_owned())
        }
    }
}

// ---------------------------------------------------------------------------
// The plan cache (docs/SKILL-FORMAT.md section 6)
// ---------------------------------------------------------------------------

/// File name of the compiled plan inside the state directory.
pub const PLAN_CACHE_FILE: &str = "plan.cache.json";
/// Bumped whenever `PlanCache` or the meaning of a field changes; a cache
/// with another number is ignored and rebuilt.
pub const PLAN_CACHE_VERSION: u32 = 1;

/// What a cached input looked like when the cache was built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum InputStamp {
    /// A regular file: checks.yaml, a guidance file, a `from.source`.
    /// `mtime_ns` is nanoseconds since the Unix epoch.
    File { mtime_ns: u64, size: u64 },
    /// A directory that discovery listed (a `SKILL.md` appearing or
    /// disappearing changes its mtime).
    Dir { mtime_ns: u64 },
    /// The path did not exist. Its appearing invalidates the cache.
    Absent,
}

/// One input of the compiled plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheInput {
    /// Repo-relative path.
    pub path: String,
    #[serde(flatten)]
    pub stamp: InputStamp,
}

/// What the hooks need, compiled once. Overrides are not part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum CachedPlan {
    /// No checks file and no rule block.
    Missing,
    /// checks.yaml cannot be used at all.
    Invalid { why: String },
    /// The usable rules (quote lines already filled) and one line per
    /// skipped rule or block.
    Ready { plan: Plan, skipped: Vec<String>, origins: Origins },
}

/// `<state_dir>/plan.cache.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanCache {
    /// `PLAN_CACHE_VERSION`.
    pub v: u32,
    /// Identifies the binary that wrote it (`binary_id`); another binary
    /// rebuilds.
    pub binary: String,
    /// Sorted by path. Covers: `.ratchet/checks.yaml`; every entry of
    /// `Discovery::{files, dirs, absent, skipped}`; every `from.source`
    /// that was read for a quote line.
    pub inputs: Vec<CacheInput>,
    pub result: CachedPlan,
}

/// `<state_dir>/plan.cache.json`.
pub fn cache_path(state_dir: &Path) -> PathBuf {
    state_dir.join(PLAN_CACHE_FILE)
}

fn mtime_ns(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Converts existing metadata into an `InputStamp` without an extra `stat`.
pub(crate) fn stamp_from_meta(meta: &std::fs::Metadata) -> InputStamp {
    if meta.is_file() {
        InputStamp::File { mtime_ns: mtime_ns(meta), size: meta.len() }
    } else if meta.is_dir() {
        InputStamp::Dir { mtime_ns: mtime_ns(meta) }
    } else {
        InputStamp::Absent
    }
}

/// One `stat`. A path that is neither a file nor a directory is `Absent`.
pub(crate) fn stamp(root: &Path, rel: &str) -> InputStamp {
    match std::fs::metadata(root.join(rel)) {
        Ok(meta) => stamp_from_meta(&meta),
        _ => InputStamp::Absent,
    }
}

/// The package version plus the size and mtime of the running executable:
/// a rebuilt binary of the same version must not trust a cache compiled by
/// the old one.
fn binary_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let version = env!("CARGO_PKG_VERSION");
        match std::env::current_exe().and_then(std::fs::metadata) {
            Ok(meta) => format!("{version}+{}.{}", meta.len(), mtime_ns(&meta)),
            Err(_) => version.to_owned(),
        }
    })
}

/// Reads the cache and returns it when it is usable AND fresh: version and
/// binary match and every input still has its recorded stamp (one `stat`
/// each; no file is opened besides the cache). `None` otherwise, including
/// a missing or corrupt cache file. Never an error: this is the hot path.
pub fn read_cache(root: &Path, state_dir: &Path) -> Option<PlanCache> {
    let bytes = std::fs::read(cache_path(state_dir)).ok()?;
    let cache: PlanCache = serde_json::from_slice(&bytes).ok()?;
    if cache.v != PLAN_CACHE_VERSION || cache.binary != binary_id() || cache.inputs.is_empty() {
        return None;
    }
    cache.inputs.iter().all(|input| inside_repo(&input.path) && stamp(root, &input.path) == input.stamp).then_some(cache)
}

/// Compiles the plan from the working tree with the lenient rules of
/// `load_session_plan` and records the stamps of every input, taken BEFORE
/// the files are read (a write during the build then leaves a stale stamp
/// and the next call rebuilds). Does not write.
pub fn build_cache(root: &Path) -> Result<PlanCache> {
    let gathered = gather(root)?;
    let result = lenient(gathered.checks.as_deref(), &gathered.set, &gathered.hashes, &|rel| gathered.read_source(root, rel));
    Ok(gathered.into_cache(result))
}

/// Compiles the plan of the working tree and writes the cache, creating
/// the state directory. Called by `ratchet sync` (every command that
/// installs hooks), so hooks find a warm cache from their first call.
pub fn warm_cache(root: &Path, state_dir: &Path) -> Result<()> {
    write_cache(state_dir, &build_cache(root)?)
}

/// Writes the cache atomically (`state::write_atomic`), creating the state
/// directory when needed.
pub fn write_cache(state_dir: &Path, cache: &PlanCache) -> Result<()> {
    let bytes = serde_json::to_vec(cache)?;
    state::write_atomic(&cache_path(state_dir), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::CHECKS_FILE;
    use crate::testutil::{temp_dir, write};

    #[test]
    fn missing_checks_file_is_none() {
        let root = temp_dir("plan-missing");
        assert!(load_plan(&root).unwrap().is_none());
        assert!(matches!(load_session_plan(&root, &root.join("state")).unwrap(), SessionPlan::Missing));
    }

    /// Review finding: one bad check (or a broken file) is a config state,
    /// not an internal error, and the valid checks keep working.
    #[test]
    fn invalid_checks_are_a_config_state() {
        let root = temp_dir("plan-invalid");
        let good = "  - id: pnpm-only\n    kind: action\n    from: { source: A.md, quote: q }\n    level: shadow\n    match: { program: [npm] }\n    message: m\n";
        let bad = "  - id: broken\n    kind: action\n    from: { source: A.md, quote: q }\n    level: shadow\n    match: { program: [yarn] }\n    message: m\n    bogus_key: 1\n";
        write(&root, CHECKS_FILE, &format!("ratchet: 1\nchecks:\n{good}{bad}"));
        match load_session_plan(&root, &root.join("state")).unwrap() {
            SessionPlan::Ready { plan, skipped } => {
                assert_eq!(plan.rules.len(), 1);
                assert_eq!(plan.rules[0].id, "pnpm-only");
                assert_eq!(skipped.len(), 1);
                assert!(skipped[0].starts_with("broken: unknown key `bogus_key`"), "{skipped:?}");
            }
            other => panic!("{other:?}"),
        }
        // The strict loader (CLI, CI) still rejects the file.
        assert!(load_plan(&root).is_err());

        write(&root, CHECKS_FILE, &format!("ratchet: 1\nchecks:\n{good}  - id: ["));
        match load_session_plan(&root, &root.join("state")).unwrap() {
            SessionPlan::Invalid(why) => assert!(why.contains("invalid YAML"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    /// The model-test switch: `force_level` in a state directory's
    /// overrides wins over the files and over `wrong`.
    #[test]
    fn force_level_overrides_every_rule() {
        let root = temp_dir("plan-force");
        let rule = |id: &str, level: &str| {
            format!("  - id: {id}\n    kind: action\n    from: {{ source: A.md, quote: q }}\n    level: {level}\n    match: {{ program: [{id}] }}\n    message: m\n    tests: {{ match: [\"{id} x\"], no_match: [\"echo\"] }}\n")
        };
        write(&root, CHECKS_FILE, &format!("ratchet: 1\nchecks:\n{}{}", rule("npm", "enforce"), rule("yarn", "shadow")));
        let state_dir = root.join("state");
        let levels = |state_dir: &Path| match load_session_plan(&root, state_dir).unwrap() {
            SessionPlan::Ready { plan, .. } => plan.rules.iter().map(|r| r.level).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        assert_eq!(levels(&state_dir), [Level::Enforce, Level::Shadow]);
        for forced in [Level::Shadow, Level::Enforce] {
            let overrides = ratchet_core::types::Overrides {
                wrong: ["npm".to_string()].into(),
                force_level: Some(forced),
                ..Default::default()
            };
            state::save_overrides(&state_dir, &overrides).unwrap();
            assert_eq!(levels(&state_dir), [forced, forced]);
        }
        // The strict loader (CLI, CI) never sees it.
        let loaded = load_plan(&root).unwrap().unwrap();
        assert_eq!(loaded.plan.rules[0].level, Level::Enforce);
        assert_eq!(loaded.origins.get("yarn"), Some(&RuleOrigin::Sidecar));
    }

    const PNPM: &str = "# Rules\n\n## pnpm-only\nNever use npm.\n\n```rule\nwhen: run\nlevel: enforce\ndeny: npm *, yarn *\nok: pnpm add ms\nbad: npm install ms\n```\n";
    const SIDECAR: &str = "ratchet: 1\nchecks:\n  - id: no-verify\n    kind: action\n    from: { source: CLAUDE.md, quote: \"Never use npm.\" }\n    level: warn\n    match: { program: [git], flags: [\"--no-verify\"] }\n    message: m\n    tests: { match: [\"git commit --no-verify\"], no_match: [\"git commit\"] }\n";

    fn ready(root: &Path, state_dir: &Path) -> (Plan, Vec<String>) {
        match load_session_plan(root, state_dir).unwrap() {
            SessionPlan::Ready { plan, skipped } => (plan, skipped),
            other => panic!("{other:?}"),
        }
    }

    fn ids(plan: &Plan) -> Vec<&str> {
        plan.rules.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn block_rules_load_without_a_checks_file() {
        let root = temp_dir("plan-blocks-only");
        write(&root, "CLAUDE.md", PNPM);
        write(&root, ".claude/skills/release/SKILL.md", "---\nname: release\n---\n# tag-first\nAlways tag.\n\n```rule\nwhen: finish\nrequire: make test\n```\n\n```scenario\ntask: Release it.\n```\n");
        let loaded = load_plan(&root).unwrap().unwrap();
        assert_eq!(ids(&loaded.plan), ["tag-first", "pnpm-only"], "files in path order");
        assert_eq!(loaded.plan.version, 1);
        assert_eq!(loaded.origins.get("pnpm-only"), Some(&RuleOrigin::Block { file: "CLAUDE.md".into(), line: 6 }));
        assert_eq!(
            loaded.origins.get("tag-first"),
            Some(&RuleOrigin::Block { file: ".claude/skills/release/SKILL.md".into(), line: 7 })
        );
        let pnpm = loaded.plan.rule("pnpm-only").unwrap();
        assert_eq!((pnpm.from.source.as_str(), pnpm.from.quote.as_str(), pnpm.from.line), ("CLAUDE.md", "Never use npm.", Some(6)));
        assert_eq!(pnpm.level, Level::Enforce);
        assert!(loaded.warnings.is_empty());
        assert_eq!(loaded.scenarios.len(), 1);
        assert_eq!((loaded.scenarios[0].name.as_str(), loaded.scenarios[0].rules.join(",")), ("tag-first", "tag-first".to_string()));
        assert_eq!(loaded.plan.source_hash.len(), 64);

        let (plan, skipped) = ready(&root, &root.join("state"));
        // Hook cache strips `Rule::tests` fixtures (`Fixtures::None`); everything else matches.
        let mut expected_hook_rules = loaded.plan.rules.clone();
        for r in &mut expected_hook_rules {
            r.tests = Fixtures::None;
        }
        assert_eq!(plan.rules, expected_hook_rules);
        assert_ne!(loaded.plan.rule("pnpm-only").unwrap().tests, Fixtures::None, "non-cache load keeps fixtures");
        assert_eq!(plan.source_hash, loaded.plan.source_hash);
        assert!(skipped.is_empty());
    }

    #[test]
    fn checks_file_rules_come_first_and_the_hash_is_stable_without_blocks() {
        let root = temp_dir("plan-both");
        write(&root, CHECKS_FILE, SIDECAR);
        write(&root, "CLAUDE.md", "Never use npm.\n");
        let alone = load_plan(&root).unwrap().unwrap();
        assert_eq!(alone.plan.source_hash, checks::hash_checks(SIDECAR.as_bytes()), "no block: the checks.yaml hash, as before");
        assert_eq!(alone.plan.rules[0].from.line, Some(1));

        write(&root, "CLAUDE.md", PNPM);
        let both = load_plan(&root).unwrap().unwrap();
        assert_eq!(ids(&both.plan), ["no-verify", "pnpm-only"]);
        assert_eq!(both.origins.get("no-verify"), Some(&RuleOrigin::Sidecar));
        assert_ne!(both.plan.source_hash, alone.plan.source_hash);
        assert_eq!(both.plan.rules[0].from.line, Some(4), "the quote line of a checks.yaml rule");
        // Prose in a file with a rule block is part of the hash; a file without is not.
        write(&root, "CLAUDE.md", &format!("{PNPM}\nMore prose.\n"));
        let edited = load_plan(&root).unwrap().unwrap();
        assert_ne!(edited.plan.source_hash, both.plan.source_hash);
        write(&root, "AGENTS.md", "No blocks here.\n");
        assert_eq!(load_plan(&root).unwrap().unwrap().plan.source_hash, edited.plan.source_hash);
    }

    #[test]
    fn broken_blocks_and_duplicate_ids_fail_closed_in_the_cli_and_open_in_hooks() {
        let root = temp_dir("plan-broken");
        write(&root, CHECKS_FILE, &SIDECAR.replace("id: no-verify", "id: pnpm-only"));
        write(&root, "AGENTS.md", &format!("{PNPM}\n## broken\n\n```rule\nwhen: run\ndenny: npm\n```\n\n## fine\n```rule\nwhen: write\ndeny: dist/**\n```\n"));
        write(&root, "CLAUDE.md", "# fine\n```rule\nwhen: write\ndeny: build/**\n```\n\n```scenario\ntask:\n```\n");

        let error = format!("{:#}", load_plan(&root).unwrap_err());
        assert!(error.contains("AGENTS.md:6:1: error[E002]: rule `pnpm-only` is already defined in .ratchet/checks.yaml"), "{error}");
        assert!(error.contains("AGENTS.md:18:1: error[E001]: unknown key `denny` in a `when: run` rule"), "{error}");
        assert!(error.contains("CLAUDE.md:2:1: error[E002]: rule `fine` is already defined at AGENTS.md:22"), "{error}");
        assert!(error.contains("CLAUDE.md:8:1: error[E001]: key `task` has no value"), "{error}");

        let (plan, skipped) = ready(&root, &root.join("state"));
        assert_eq!(ids(&plan), ["pnpm-only", "fine"]);
        assert_eq!(plan.rules[0].kind, ratchet_core::types::Kind::Action);
        assert_eq!(plan.rules[0].level, Level::Warn, "checks.yaml wins over the block");
        assert_eq!(plan.rules[1].from.source, "AGENTS.md", "then (file, line) order");
        assert_eq!(skipped.len(), 3, "{skipped:?}");
        assert!(skipped[0].starts_with("AGENTS.md:6: rule `pnpm-only` is already defined"), "{skipped:?}");
        assert!(skipped[1].starts_with("AGENTS.md:18: unknown key `denny`"), "{skipped:?}");
        assert!(skipped[2].starts_with("CLAUDE.md:2: rule `fine` is already defined at AGENTS.md:22"), "{skipped:?}");
        // The label before the first `: ` is what the hook counts.
        assert_eq!(skipped[1].split(": ").next(), Some("AGENTS.md:18"));

        // Only broken blocks and no checks file: still not "missing".
        let only = temp_dir("plan-only-broken");
        write(&only, "CLAUDE.md", "# x\n```rule\nwhen: nope\n```\n");
        assert!(load_plan(&only).is_err());
        let (plan, skipped) = ready(&only, &only.join("state"));
        assert!(plan.rules.is_empty());
        assert_eq!(skipped.len(), 1);
    }

    #[test]
    fn scenarios_get_unique_names_and_must_target_known_rules() {
        let root = temp_dir("plan-scenarios");
        let scenario = "```scenario\nrule: pnpm-only\ntask: t\n```\n";
        write(&root, "CLAUDE.md", &format!("{PNPM}\n{scenario}\n{scenario}\n```scenario\nname: pnpm-only-2\ntask: t\n```\n"));
        write(&root, "AGENTS.md", &format!("# other\n{scenario}"));
        let loaded = load_plan(&root).unwrap().unwrap();
        let names: Vec<&str> = loaded.scenarios.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["pnpm-only", "pnpm-only-2", "pnpm-only-3", "pnpm-only-2-2"]);
        assert_eq!(loaded.scenarios[0].source, "AGENTS.md");

        write(&root, "AGENTS.md", "# other\n```scenario\nrule: gone\ntask: t\n```\n");
        let error = format!("{:#}", load_plan(&root).unwrap_err());
        assert!(error.contains("AGENTS.md:2:1: error[E001]: scenario `gone` targets `gone`, which is not a rule"), "{error}");
        // Hooks do not care about scenarios.
        let (plan, skipped) = ready(&root, &root.join("state"));
        assert_eq!(ids(&plan), ["pnpm-only"]);
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn kind_blocks_with_their_own_from_get_a_quote_line() {
        let root = temp_dir("plan-kind-from");
        write(&root, "docs/rules.md", "intro\n\nUse pnpm.\n");
        write(&root, "CLAUDE.md", "# h\n```rule\nid: own\nkind: action\nlevel: warn\nfrom: { source: docs/rules.md, quote: \"Use pnpm.\" }\nmatch: { program: [npm] }\nmessage: m\ntests: { match: [npm], no_match: [pnpm] }\n```\n");
        let loaded = load_plan(&root).unwrap().unwrap();
        assert_eq!(loaded.plan.rules[0].from.line, Some(3));
        let state_dir = root.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        assert_eq!(ready(&root, &state_dir).0.rules[0].from.line, Some(3));
        // The quoted file is an input of the cache.
        let cache = read_cache(&root, &state_dir).unwrap();
        assert!(cache.inputs.iter().any(|i| i.path == "docs/rules.md"));
        write(&root, "docs/rules.md", "Use pnpm.\n");
        assert_eq!(ready(&root, &state_dir).0.rules[0].from.line, Some(1));
    }

    // ---- the plan cache ---------------------------------------------------

    #[test]
    fn the_cache_serves_hooks_until_an_input_changes() {
        let root = temp_dir("plan-cache");
        let state_dir = root.join("state");
        write(&root, "CLAUDE.md", PNPM);
        assert!(read_cache(&root, &state_dir).is_none());
        // A hook creates no state directory: without one, nothing is cached.
        assert_eq!(ids(&ready(&root, &state_dir).0), ["pnpm-only"]);
        assert!(!state_dir.exists());
        std::fs::create_dir_all(&state_dir).unwrap();
        let (first, _) = ready(&root, &state_dir);
        assert_eq!(ids(&first), ["pnpm-only"]);
        let cache = read_cache(&root, &state_dir).expect("written by the first hook");
        let paths: Vec<&str> = cache.inputs.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                ".agents/rules",
                ".agents/skills",
                ".claude/rules",
                ".claude/skills",
                ".cursor/rules",
                ".cursorrules",
                ".github/copilot-instructions.md",
                ".github/instructions",
                ".ratchet/checks.yaml",
                "AGENTS.md",
                "CLAUDE.md",
                "GEMINI.md",
                "skills",
            ]
        );
        let claude_input = cache.inputs.iter().find(|i| i.path == "CLAUDE.md").unwrap();
        assert!(matches!(claude_input.stamp, InputStamp::File { size, .. } if size == PNPM.len() as u64));
        assert_eq!(cache.inputs[0].stamp, InputStamp::Absent);
        // Lean cache strips `Rule::tests` fixtures (`Fixtures::None`).
        if let CachedPlan::Ready { ref plan, .. } = cache.result {
            assert!(plan.rules.iter().all(|r| r.tests == Fixtures::None));
        } else {
            panic!("expected Ready cache");
        }

        // Proof that a fresh cache is what is served: plant a marker in it.
        let mut planted = cache.clone();
        let CachedPlan::Ready { plan, .. } = &mut planted.result else { panic!() };
        plan.rules[0].message = "from the cache".into();
        write_cache(&state_dir, &planted).unwrap();
        assert_eq!(ready(&root, &state_dir).0.rules[0].message, "from the cache");

        // An edited guidance file: rebuilt, and the marker is gone.
        write(&root, "CLAUDE.md", &PNPM.replace("level: enforce", "level: warn"));
        let (plan, _) = ready(&root, &state_dir);
        assert_eq!((plan.rules[0].level, plan.rules[0].message.as_str()), (Level::Warn, "Never use npm."));

        // A skill that appears, in a directory that did not exist.
        write(&root, "skills/a/SKILL.md", "# from-skill\n```rule\nwhen: write\ndeny: x/**\n```\n");
        assert_eq!(ids(&ready(&root, &state_dir).0), ["pnpm-only", "from-skill"]);
        // A second one in a new subdirectory of a listed directory, and its removal.
        write(&root, "skills/b/SKILL.md", "# second-skill\n```rule\nwhen: write\ndeny: y/**\n```\n");
        assert_eq!(ids(&ready(&root, &state_dir).0), ["pnpm-only", "from-skill", "second-skill"]);
        std::fs::remove_file(root.join("skills/a/SKILL.md")).unwrap();
        assert_eq!(ids(&ready(&root, &state_dir).0), ["pnpm-only", "second-skill"]);

        // checks.yaml appears, breaks, and goes.
        write(&root, CHECKS_FILE, SIDECAR);
        assert_eq!(ids(&ready(&root, &state_dir).0), ["no-verify", "pnpm-only", "second-skill"]);
        write(&root, CHECKS_FILE, "ratchet: 1\nchecks:\n  - id: [");
        assert!(matches!(load_session_plan(&root, &state_dir).unwrap(), SessionPlan::Invalid(_)));
        assert!(matches!(read_cache(&root, &state_dir).unwrap().result, CachedPlan::Invalid { .. }), "an invalid file is cached too");
        std::fs::remove_file(root.join(CHECKS_FILE)).unwrap();
        assert_eq!(ids(&ready(&root, &state_dir).0), ["pnpm-only", "second-skill"]);

        // Everything goes: missing, and the stale cache is replaced.
        std::fs::remove_file(root.join("CLAUDE.md")).unwrap();
        std::fs::remove_dir_all(root.join("skills")).unwrap();
        assert!(matches!(load_session_plan(&root, &state_dir).unwrap(), SessionPlan::Missing));
        assert!(matches!(read_cache(&root, &state_dir).unwrap().result, CachedPlan::Missing));
    }

    #[test]
    fn unusable_caches_are_rebuilt() {
        let root = temp_dir("plan-cache-bad");
        let state_dir = root.join("state");
        write(&root, "CLAUDE.md", PNPM);
        let good = build_cache(&root).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        let rebuilt = |what: &str| {
            assert!(read_cache(&root, &state_dir).is_none(), "{what}");
            assert_eq!(ids(&ready(&root, &state_dir).0), ["pnpm-only"], "{what}");
            assert_eq!(read_cache(&root, &state_dir).as_ref(), Some(&good), "{what}");
        };
        rebuilt("no cache");
        std::fs::remove_dir_all(&state_dir).unwrap();
        warm_cache(&root, &state_dir).unwrap();
        assert_eq!(read_cache(&root, &state_dir).as_ref(), Some(&good), "warm_cache creates the directory");
        std::fs::write(cache_path(&state_dir), b"{ not json").unwrap();
        rebuilt("corrupt");
        std::fs::write(cache_path(&state_dir), b"").unwrap();
        rebuilt("empty");
        write_cache(&state_dir, &PlanCache { v: PLAN_CACHE_VERSION + 1, ..good.clone() }).unwrap();
        rebuilt("another format");
        write_cache(&state_dir, &PlanCache { binary: "0.0.0-other".into(), ..good.clone() }).unwrap();
        rebuilt("another binary");
        write_cache(&state_dir, &PlanCache { inputs: Vec::new(), ..good.clone() }).unwrap();
        rebuilt("no inputs");
        let mut outside = good.clone();
        outside.inputs.push(CacheInput { path: "../x".into(), stamp: InputStamp::Absent });
        write_cache(&state_dir, &outside).unwrap();
        rebuilt("an input outside the repo");
        // A repository without rules gets no state directory.
        let empty = temp_dir("plan-cache-none");
        assert!(matches!(load_session_plan(&empty, &empty.join("state")).unwrap(), SessionPlan::Missing));
        assert!(!empty.join("state").exists());
    }

    #[test]
    fn overrides_apply_after_the_cache() {
        let root = temp_dir("plan-cache-overrides");
        let state_dir = root.join("state");
        write(&root, "CLAUDE.md", PNPM);
        std::fs::create_dir_all(&state_dir).unwrap();
        assert_eq!(ready(&root, &state_dir).0.rules[0].level, Level::Enforce);
        let before = std::fs::read(cache_path(&state_dir)).unwrap();
        let mut overrides = ratchet_core::types::Overrides { wrong: ["pnpm-only".to_string()].into(), ..Default::default() };
        state::save_overrides(&state_dir, &overrides).unwrap();
        assert_eq!(ready(&root, &state_dir).0.rules[0].level, Level::Shadow);
        overrides.force_level = Some(Level::Warn);
        state::save_overrides(&state_dir, &overrides).unwrap();
        assert_eq!(ready(&root, &state_dir).0.rules[0].level, Level::Warn);
        assert_eq!(std::fs::read(cache_path(&state_dir)).unwrap(), before, "the cache holds the levels of the files");
    }

    #[test]
    fn the_cli_loader_refreshes_an_existing_cache() {
        let root = temp_dir("plan-cache-cli");
        // `load_plan` uses the real state directory of the root; give it one
        // inside the temp dir.
        let state_dir = paths::state_dir(&root);
        if !state_dir.starts_with(std::env::temp_dir()) && std::env::var_os("RATCHET_STATE_DIR").is_none() {
            // Never write into a developer's own state directory from a test.
            write(&root, "CLAUDE.md", PNPM);
            assert!(load_plan(&root).unwrap().is_some());
            assert!(!state_dir.exists(), "no state directory is created by the CLI loader");
            return;
        }
        write(&root, "CLAUDE.md", PNPM);
        std::fs::create_dir_all(&state_dir).unwrap();
        let loaded = load_plan(&root).unwrap().unwrap();
        let cache = read_cache(&root, &state_dir).expect("fresh after a CLI load");
        let CachedPlan::Ready { plan, skipped, origins } = cache.result else { panic!() };
        let mut expected = loaded.plan.clone();
        strip_fixtures(&mut expected);
        assert_eq!(plan, expected);
        assert_ne!(loaded.plan.rules[0].tests, Fixtures::None);
        assert!(skipped.is_empty());
        assert_eq!(origins, loaded.origins);
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    // ---- level edits ------------------------------------------------------

    #[test]
    fn set_rule_level_edits_the_defining_file_only() {
        let root = temp_dir("plan-set-level");
        let claude = format!("intro\r\n\r\n{}\r\ntail without newline", PNPM.replace('\n', "\r\n"));
        write(&root, "CLAUDE.md", &claude);
        write(&root, CHECKS_FILE, SIDECAR);

        // A block rule: only its `level:` value changes.
        assert_eq!(set_rule_level(&root, "pnpm-only", Level::Warn, Some("too noisy")).unwrap(), "CLAUDE.md");
        let edited = std::fs::read_to_string(root.join("CLAUDE.md")).unwrap();
        assert_eq!(edited, claude.replace("level: enforce\r\n", "level: warn\r\nreason: too noisy\r\n"));
        assert_eq!(std::fs::read_to_string(root.join(CHECKS_FILE)).unwrap(), SIDECAR);
        let rule = load_plan(&root).unwrap().unwrap().plan.rule("pnpm-only").cloned().unwrap();
        assert_eq!((rule.level, rule.demote_reason.as_deref()), (Level::Warn, Some("too noisy")));
        // And back: byte-identical.
        assert_eq!(set_rule_level(&root, "pnpm-only", Level::Enforce, None).unwrap(), "CLAUDE.md");
        assert_eq!(std::fs::read_to_string(root.join("CLAUDE.md")).unwrap(), claude);

        // A checks.yaml rule: as before.
        assert_eq!(set_rule_level(&root, "no-verify", Level::Enforce, None).unwrap(), CHECKS_FILE);
        assert_eq!(std::fs::read_to_string(root.join(CHECKS_FILE)).unwrap(), SIDECAR.replace("level: warn", "level: enforce"));
        assert_eq!(std::fs::read_to_string(root.join("CLAUDE.md")).unwrap(), claude);

        // Refusals leave the file alone.
        write(&root, "AGENTS.md", "# bare\n```rule\nwhen: run\ndeny: yarn\n```\n");
        let error = format!("{:#}", set_rule_level(&root, "bare", Level::Warn, None).unwrap_err());
        assert!(error.contains("needs at least one `ok:` and one `bad:` example"), "{error}");
        assert!(error.contains("AGENTS.md:2"), "{error}");
        assert_eq!(std::fs::read_to_string(root.join("AGENTS.md")).unwrap(), "# bare\n```rule\nwhen: run\ndeny: yarn\n```\n");
        assert!(set_rule_level(&root, "nope", Level::Warn, None).is_err());
        let blocks_only = temp_dir("plan-set-level-none");
        write(&blocks_only, "CLAUDE.md", PNPM);
        assert_eq!(format!("{:#}", set_rule_level(&blocks_only, "nope", Level::Warn, None).unwrap_err()), "no check named `nope`");
    }

    // ---- a commit's plan and the no-weaken check --------------------------

    fn commit(root: &Path, message: &str) {
        crate::testutil::git(root, &["add", "-A"]);
        crate::testutil::git(root, &["commit", "-q", "--allow-empty", "-m", message]);
    }

    fn plan_at(root: &Path, rev: &str) -> Option<Plan> {
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        load_plan_at(root, rev, &|_| None, deadline).unwrap().map(|l| l.plan)
    }

    /// What the no-weaken check of `ratchet check --ci` reports between
    /// `HEAD~1` and `HEAD`.
    fn weakened(root: &Path) -> Vec<(String, String, bool)> {
        let base = plan_at(root, "HEAD~1").expect("a base plan");
        let head = plan_at(root, "HEAD");
        ratchet_syntax::weaken::weakenings(&base, head.as_ref())
            .into_iter()
            .map(|w| (w.rule_id, w.what, w.declared))
            .collect()
    }

    #[test]
    fn no_weaken_covers_block_rules() {
        let root = temp_dir("plan-weaken");
        crate::testutil::git(&root, &["init", "-q"]);
        let skill = "# lockfile\nNever edit the lockfile.\n\n```rule\nwhen: write\nlevel: enforce\ndeny: **/pnpm-lock.yaml, **/yarn.lock\nok: package.json\nbad: a/pnpm-lock.yaml\nbad: yarn.lock\n```\n";
        write(&root, "CLAUDE.md", PNPM);
        write(&root, ".claude/skills/deps/SKILL.md", skill);
        commit(&root, "base");
        let base = plan_at(&root, "HEAD").unwrap();
        assert_eq!(ids(&base), ["lockfile", "pnpm-only"]);
        assert_eq!(base.source_hash, load_plan(&root).unwrap().unwrap().plan.source_hash, "a commit and its checkout agree");

        // The working tree is not what is read.
        write(&root, "CLAUDE.md", "nothing\n");
        assert_eq!(ids(&plan_at(&root, "HEAD").unwrap()), ["lockfile", "pnpm-only"]);

        // 1. The block is removed (the prose stays).
        write(&root, "CLAUDE.md", "# Rules\n\n## pnpm-only\nNever use npm.\n");
        commit(&root, "remove the block");
        assert_eq!(weakened(&root), [("pnpm-only".to_string(), "rule deleted".to_string(), false)]);

        // 2. The level is lowered by hand, then with a reason.
        write(&root, "CLAUDE.md", PNPM);
        commit(&root, "restore");
        write(&root, "CLAUDE.md", &PNPM.replace("level: enforce", "level: warn"));
        commit(&root, "lower");
        assert_eq!(weakened(&root), [("pnpm-only".to_string(), "level lowered enforce -> warn".to_string(), false)]);
        write(&root, "CLAUDE.md", PNPM);
        commit(&root, "restore");
        set_rule_level(&root, "pnpm-only", Level::Shadow, Some("flaky in CI")).unwrap();
        commit(&root, "demote");
        assert_eq!(weakened(&root), [("pnpm-only".to_string(), "level lowered enforce -> shadow".to_string(), true)]);
        // A missing `level:` line is `shadow`: also a lowering.
        write(&root, "CLAUDE.md", PNPM);
        commit(&root, "restore");
        write(&root, "CLAUDE.md", &PNPM.replace("level: enforce\n", ""));
        commit(&root, "drop the level line");
        assert_eq!(weakened(&root), [("pnpm-only".to_string(), "level lowered enforce -> shadow".to_string(), false)]);

        // 3. The deny list is loosened: a program, a write glob, an example.
        write(&root, "CLAUDE.md", PNPM);
        commit(&root, "restore");
        write(&root, "CLAUDE.md", &PNPM.replace("deny: npm *, yarn *", "deny: npm *"));
        write(&root, ".claude/skills/deps/SKILL.md", &skill.replace(", **/yarn.lock", "").replace("bad: yarn.lock\n", ""));
        commit(&root, "loosen");
        assert_eq!(
            weakened(&root),
            [
                ("lockfile".to_string(), "fixture removed".to_string(), false),
                ("lockfile".to_string(), "scope narrowed".to_string(), false),
                ("pnpm-only".to_string(), "scope narrowed".to_string(), false)
            ]
        );
        // A narrower deny item (a subcommand appears) is a narrowing too.
        write(&root, "CLAUDE.md", PNPM);
        write(&root, ".claude/skills/deps/SKILL.md", skill);
        commit(&root, "restore");
        write(&root, "CLAUDE.md", &PNPM.replace("deny: npm *, yarn *", "deny: npm install, yarn install"));
        commit(&root, "narrow");
        assert_eq!(weakened(&root), [("pnpm-only".to_string(), "scope narrowed".to_string(), false)]);

        // 4. The whole skill file is deleted.
        write(&root, "CLAUDE.md", PNPM);
        commit(&root, "restore");
        std::fs::remove_dir_all(root.join(".claude")).unwrap();
        commit(&root, "delete the skill");
        assert_eq!(weakened(&root), [("lockfile".to_string(), "rule deleted".to_string(), false)]);

        // 5. Everything is deleted: there is no head plan at all.
        std::fs::remove_file(root.join("CLAUDE.md")).unwrap();
        commit(&root, "delete everything");
        assert!(plan_at(&root, "HEAD").is_none());
        assert_eq!(weakened(&root), [("pnpm-only".to_string(), "rule deleted".to_string(), false)]);
    }

    #[test]
    fn strengthening_and_moving_a_rule_are_not_weakenings() {
        let root = temp_dir("plan-weaken-not");
        crate::testutil::git(&root, &["init", "-q"]);
        write(&root, "CLAUDE.md", PNPM);
        commit(&root, "base");
        // More programs, more examples, new prose, a new heading above (same id by `id:`).
        write(&root, "CLAUDE.md", &PNPM.replace("deny: npm *, yarn *", "id: pnpm-only\ndeny: npm *, yarn *, bun *").replace("bad: npm install ms", "bad: npm install ms\nbad: bun add ms").replace("## pnpm-only", "## Package manager\nNew prose."));
        commit(&root, "strengthen");
        assert!(weakened(&root).is_empty(), "{:?}", weakened(&root));

        // Block -> checks.yaml with the same content, and back to a `kind:` block.
        let rule = plan_at(&root, "HEAD").unwrap().rules.remove(0);
        write(&root, "CLAUDE.md", "# Rules\nNew prose.\n");
        write(&root, CHECKS_FILE, &checks::render_checks(&[Rule { from: ratchet_core::types::Provenance { line: None, ..rule.from.clone() }, ..rule }], &[]));
        commit(&root, "move to checks.yaml");
        assert!(weakened(&root).is_empty(), "{:?}", weakened(&root));
        let yaml = std::fs::read_to_string(root.join(CHECKS_FILE)).unwrap();
        let body: String = yaml.lines().skip(2).filter(|l| !l.contains("from:")).map(|l| format!("{}\n", l.strip_prefix("  - ").or(l.strip_prefix("    ")).unwrap_or(l))).collect();
        std::fs::remove_dir_all(root.join(".ratchet")).unwrap();
        write(&root, "CLAUDE.md", &format!("# Rules\nNew prose.\n\n```rule\n{body}```\n"));
        commit(&root, "move to a kind block");
        assert!(weakened(&root).is_empty(), "{:?}", weakened(&root));
        assert_eq!(ids(&plan_at(&root, "HEAD").unwrap()), ["pnpm-only"]);

        // A head whose block does not compile cannot be compared: an error (CI fails closed).
        write(&root, "CLAUDE.md", "# Rules\n\n```rule\nid: pnpm-only\nwhen: run\n```\n");
        commit(&root, "break");
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        let error = format!("{:#}", load_plan_at(&root, "HEAD", &|_| None, deadline).unwrap_err());
        assert!(error.contains("CLAUDE.md:3:1: error[E001]"), "{error}");
        assert!(load_plan_at(&root, "no-such-rev", &|_| None, deadline).is_err());
    }

    #[test]
    fn sources_outside_the_repo_are_refused() {
        let root = temp_dir("plan-sources");
        write(&root, "docs/AGENTS.md", "Always use pnpm.\n");
        assert_eq!(read_source(&root, "docs/AGENTS.md").as_deref(), Some("Always use pnpm.\n"));
        assert_eq!(read_source(&root, "./docs/AGENTS.md").as_deref(), Some("Always use pnpm.\n"));
        assert_eq!(read_source(&root, "../x"), None);
        assert_eq!(read_source(&root, "/etc/hostname"), None);
        assert_eq!(read_source(&root, "docs"), None);
        assert_eq!(read_source(&root, ""), None);
    }
}
