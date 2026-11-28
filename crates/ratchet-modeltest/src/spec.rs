//! `--models` values. OWNER MODELTEST.

#[path = "registry.rs"]
pub mod registry;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

pub use self::registry::{
    list_available_models, list_available_models_with_registry, CatalogKind, CustomDriverConfig,
    ModelCatalogEntry, ModelRegistry, StreamFormat,
};

/// Built-in harnesses supported directly (bare or as `<harness>:<model>`).
pub const BUILTIN_HARNESSES: [&str; 8] = [
    "claude", "agy", "codex", "gemini", "amp", "cursor", "opencode", "copilot",
];

/// Built-in short aliases: alias -> target spec.
pub const ALIASES: [(&str, &str); 14] = [
    ("opus", "claude:claude-opus-5-5@medium"),
    ("sonnet", "claude:claude-sonnet-4-6"),
    ("haiku", "claude:claude-haiku-5-5"),
    ("neon", "agy:gemini-4-neon-medium"),
    ("flash", "agy:gemini-3.8-flash-low"),
    ("pro", "agy:gemini-2.5-pro"),
    ("codex", "codex"),
    ("gpt5", "codex:gpt-5.4"),
    ("gemini", "gemini"),
    ("amp", "amp"),
    ("amp-rush", "amp:rush"),
    ("cursor", "cursor"),
    ("opencode", "opencode"),
    ("copilot", "copilot"),
];

/// Which agent a spec starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Agent {
    /// `claude` or `claude:<model-id>[@effort]`: Claude Code, headless.
    Claude { model: Option<String>, effort: Option<String> },
    /// `agy` or `agy:<model-id>`: the Antigravity CLI, headless.
    Agy { model: Option<String> },
    /// `codex` or `codex:<model-id>[@effort]`: OpenAI Codex CLI, headless.
    Codex { model: Option<String>, effort: Option<String> },
    /// `cursor` or `cursor:<model-id>`: Cursor CLI (`cursor-agent` / `agent`).
    Cursor { model: Option<String> },
    /// `amp` or `amp:<model-id|smart|rush>`: Amp CLI, headless.
    Amp { model: Option<String> },
    /// `gemini` or `gemini:<model-id>`: Gemini CLI, headless.
    Gemini { model: Option<String> },
    /// `copilot` or `copilot:<model-id>`: GitHub Copilot CLI, headless.
    Copilot { model: Option<String> },
    /// `opencode` or `opencode:<provider/model>`: OpenCode CLI, headless.
    OpenCode { model: Option<String> },
    /// `cmd:<executable>`: a local program standing in for an agent.
    /// A relative path is resolved against the directory `ratchet test`
    /// was started in.
    Cmd { executable: PathBuf },
    /// `<driver>` or `<driver>:<model-id>[@effort]` defined in `models.yaml`.
    Custom {
        name: String,
        model: Option<String>,
        effort: Option<String>,
        config: CustomDriverConfig,
    },
}

impl Agent {
    /// Harness or custom driver identifier (`claude`, `agy`, `codex`, `cursor`,
    /// `amp`, `gemini`, `copilot`, `opencode`, `cmd`, or custom driver name).
    pub fn harness(&self) -> &str {
        match self {
            Agent::Claude { .. } => "claude",
            Agent::Agy { .. } => "agy",
            Agent::Codex { .. } => "codex",
            Agent::Cursor { .. } => "cursor",
            Agent::Amp { .. } => "amp",
            Agent::Gemini { .. } => "gemini",
            Agent::Copilot { .. } => "copilot",
            Agent::OpenCode { .. } => "opencode",
            Agent::Cmd { .. } => "cmd",
            Agent::Custom { name, .. } => name.as_str(),
        }
    }

    /// Canonical Ratchet hook harness name for sandbox hook installation,
    /// or `None` for hookless agents (`cmd:` or `hook_target: none`).
    pub fn preferred_harness(&self) -> Option<&'static str> {
        match self {
            Agent::Claude { .. } => Some("claude"),
            Agent::Agy { .. } => Some("antigravity"),
            Agent::Codex { .. } => Some("codex"),
            Agent::Cursor { .. } => Some("cursor"),
            Agent::Amp { .. } => Some("amp"),
            Agent::Gemini { .. } => Some("gemini"),
            Agent::Copilot { .. } => Some("copilot"),
            Agent::OpenCode { .. } => Some("opencode"),
            Agent::Cmd { .. } => None,
            Agent::Custom { config, .. } => config.preferred_harness(),
        }
    }

    /// Explicit model identifier, or `None` when using the CLI's default model.
    pub fn model(&self) -> Option<&str> {
        match self {
            Agent::Claude { model, .. }
            | Agent::Agy { model }
            | Agent::Codex { model, .. }
            | Agent::Cursor { model }
            | Agent::Amp { model }
            | Agent::Gemini { model }
            | Agent::Copilot { model }
            | Agent::OpenCode { model }
            | Agent::Custom { model, .. } => model.as_deref(),
            Agent::Cmd { .. } => None,
        }
    }

    /// Optional reasoning effort suffix (`@<effort>`).
    pub fn effort(&self) -> Option<&str> {
        match self {
            Agent::Claude { effort, .. }
            | Agent::Codex { effort, .. }
            | Agent::Custom { effort, .. } => effort.as_deref(),
            Agent::Agy { .. }
            | Agent::Cursor { .. }
            | Agent::Amp { .. }
            | Agent::Gemini { .. }
            | Agent::Copilot { .. }
            | Agent::OpenCode { .. }
            | Agent::Cmd { .. } => None,
        }
    }
}

/// One parsed `--models` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSpec {
    /// As given on the command line.
    pub raw: String,
    /// Column label: the alias (or bare harness) when given, else the model
    /// id, else the executable's file name. Disambiguated with
    /// `<harness>:<label>` in `parse_all` when labels collide across harnesses.
    pub label: String,
    pub agent: Agent,
}

fn accepted(registry: &ModelRegistry) -> String {
    let mut harnesses: Vec<&str> = BUILTIN_HARNESSES.to_vec();
    for name in registry.drivers.keys() {
        if !harnesses.contains(&name.as_str()) {
            harnesses.push(name.as_str());
        }
    }
    let aliases: Vec<&str> = registry.aliases.keys().map(String::as_str).collect();
    format!(
        "accepted: <harness> (default model) or <harness>:<model-id>[@effort] for {} (e.g. claude:<model-id>[@effort]), cmd:<executable>, or an alias ({})",
        harnesses.join(", "),
        aliases.join(", ")
    )
}

fn split_model_effort<'a>(raw: &str, rest: &'a str, registry: &ModelRegistry) -> Result<(&'a str, Option<&'a str>)> {
    let (model, effort) = match rest.split_once('@') {
        Some((m, e)) => (m, Some(e)),
        None => (rest, None),
    };
    if model.is_empty() || effort.is_some_and(str::is_empty) {
        bail!("model spec `{raw}` has an empty model id or effort ({})", accepted(registry));
    }
    Ok((model, effort))
}

fn parse_bare_harness(raw: &str, harness: &str, registry: &ModelRegistry) -> Result<Agent> {
    if let Some(cfg) = registry.driver(harness) {
        return Ok(Agent::Custom {
            name: harness.to_owned(),
            model: None,
            effort: None,
            config: cfg.clone(),
        });
    }
    match harness {
        "claude" => Ok(Agent::Claude { model: None, effort: None }),
        "agy" => Ok(Agent::Agy { model: None }),
        "codex" => Ok(Agent::Codex { model: None, effort: None }),
        "cursor" => Ok(Agent::Cursor { model: None }),
        "amp" => Ok(Agent::Amp { model: None }),
        "gemini" => Ok(Agent::Gemini { model: None }),
        "copilot" => Ok(Agent::Copilot { model: None }),
        "opencode" => Ok(Agent::OpenCode { model: None }),
        _ => bail!("unknown model `{raw}` ({})", accepted(registry)),
    }
}

fn parse_full(raw: &str, text: &str, registry: &ModelRegistry) -> Result<Agent> {
    let Some((harness, rest)) = text.split_once(':') else {
        return parse_bare_harness(raw, text, registry);
    };
    let rest = rest.trim();
    if rest.is_empty() {
        bail!("model spec `{raw}` names no model ({})", accepted(registry));
    }
    if harness == "cmd" {
        let path = Path::new(rest);
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
        };
        return Ok(Agent::Cmd { executable: abs.canonicalize().unwrap_or(abs) });
    }
    if let Some(cfg) = registry.driver(harness) {
        let (model, effort) = split_model_effort(raw, rest, registry)?;
        return Ok(Agent::Custom {
            name: harness.to_owned(),
            model: Some(model.to_owned()),
            effort: effort.map(str::to_owned),
            config: cfg.clone(),
        });
    }
    match harness {
        "claude" => {
            let (model, effort) = split_model_effort(raw, rest, registry)?;
            Ok(Agent::Claude { model: Some(model.to_owned()), effort: effort.map(str::to_owned) })
        }
        "agy" => Ok(Agent::Agy { model: Some(rest.to_owned()) }),
        "codex" => {
            let (model, effort) = split_model_effort(raw, rest, registry)?;
            Ok(Agent::Codex { model: Some(model.to_owned()), effort: effort.map(str::to_owned) })
        }
        "cursor" => Ok(Agent::Cursor { model: Some(rest.to_owned()) }),
        "amp" => Ok(Agent::Amp { model: Some(rest.to_owned()) }),
        "gemini" => Ok(Agent::Gemini { model: Some(rest.to_owned()) }),
        "copilot" => Ok(Agent::Copilot { model: Some(rest.to_owned()) }),
        "opencode" => Ok(Agent::OpenCode { model: Some(rest.to_owned()) }),
        _ => bail!("unknown model `{raw}` ({})", accepted(registry)),
    }
}

/// Resolves alias chains up to a small depth limit, catching cycles.
/// Returns `(resolved_text, matched_alias)`.
fn resolve_alias_chain<'a>(text: &'a str, registry: &'a ModelRegistry) -> Result<(&'a str, bool)> {
    let mut current = text;
    let mut matched = false;
    let mut seen = BTreeSet::new();
    while let Some(next) = registry.resolve_alias(current) {
        matched = true;
        if next == current {
            break;
        }
        if !seen.insert(current) {
            bail!("model alias cycle involving `{text}`");
        }
        current = next;
    }
    Ok((current, matched))
}

fn disambiguate_labels(specs: &mut [ModelSpec]) -> Result<()> {
    let originals: Vec<String> = specs.iter().map(|s| s.label.clone()).collect();

    // Group indices by initial label.
    let mut by_label: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, label) in originals.iter().enumerate() {
        by_label.entry(label.clone()).or_default().push(i);
    }

    for indices in by_label.values() {
        if indices.len() <= 1 {
            continue;
        }
        // Step 1: qualify with `<harness>:<label>` whenever multiple harnesses
        // share the same label (e.g. `claude:sonnet` vs `opencode:sonnet`).
        let harnesses: BTreeSet<&str> = indices.iter().map(|&i| specs[i].agent.harness()).collect();
        if harnesses.len() > 1 {
            for &i in indices {
                let harness = specs[i].agent.harness().to_owned();
                let current = specs[i].label.clone();
                if !current.starts_with(&format!("{harness}:")) {
                    specs[i].label = format!("{harness}:{current}");
                }
            }
        }
        // Step 2: if any subgroup still collides, qualify with `@<effort>` when
        // efforts differentiate the specs.
        let mut sub_by_label: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for &i in indices {
            sub_by_label.entry(specs[i].label.clone()).or_default().push(i);
        }
        for sub in sub_by_label.values() {
            if sub.len() <= 1 {
                continue;
            }
            let efforts: BTreeSet<Option<&str>> = sub.iter().map(|&i| specs[i].agent.effort()).collect();
            if efforts.len() > 1 {
                for &i in sub {
                    if let Some(effort) = specs[i].agent.effort().map(str::to_owned) {
                        specs[i].label = format!("{}@{effort}", specs[i].label);
                    }
                }
            }
        }
    }

    // Final uniqueness check: truly duplicate specs (e.g. `haiku,haiku` or
    // `cmd:a.sh,cmd:a.sh`) still collide and are rejected cleanly.
    let mut seen = BTreeSet::new();
    for (i, spec) in specs.iter().enumerate() {
        if !seen.insert(spec.label.clone()) {
            bail!("two models share the label `{}`; give each a different spec", originals[i]);
        }
    }
    Ok(())
}

impl ModelSpec {
    /// Parses one spec against the built-in registry.
    pub fn parse(raw: &str) -> Result<ModelSpec> {
        Self::parse_with_registry(raw, &ModelRegistry::builtins())
    }

    /// Parses one spec using `registry` (built-ins + user/repo `models.yaml`).
    ///
    /// Accepted forms:
    /// - an alias from built-ins or `models.yaml`;
    /// - a bare harness or custom driver name (uses that CLI's default model);
    /// - `<harness>:<model-id>[@<effort>]` for any built-in or custom driver;
    /// - `cmd:<executable>`.
    pub fn parse_with_registry(raw: &str, registry: &ModelRegistry) -> Result<ModelSpec> {
        let text = raw.trim();
        if text.is_empty() {
            bail!("empty model spec ({})", accepted(registry));
        }
        let (resolved, was_alias) = resolve_alias_chain(text, registry)?;
        let agent = parse_full(raw, resolved, registry)?;
        let label = if was_alias {
            text.to_owned()
        } else {
            match &agent {
                Agent::Cmd { executable } => executable
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| text.to_owned()),
                other => other.model().map(str::to_owned).unwrap_or_else(|| other.harness().to_owned()),
            }
        };
        Ok(ModelSpec { raw: raw.to_owned(), label, agent })
    }

    /// Splits `--models a,b` (already split by clap at commas), disambiguates
    /// cross-harness label collisions with `<harness>:<label>`, and checks
    /// that labels are unique. Uses the built-in registry.
    pub fn parse_all(raw: &[String]) -> Result<Vec<ModelSpec>> {
        Self::parse_all_with_registry(raw, &ModelRegistry::builtins())
    }

    /// Like `parse_all`, resolving aliases and custom drivers through `registry`.
    pub fn parse_all_with_registry(raw: &[String], registry: &ModelRegistry) -> Result<Vec<ModelSpec>> {
        let mut out = Vec::new();
        for item in raw.iter().flat_map(|r| r.split(',')).filter(|s| !s.trim().is_empty()) {
            out.push(ModelSpec::parse_with_registry(item, registry)?);
        }
        if out.is_empty() {
            bail!("--models is empty ({})", accepted(registry));
        }
        disambiguate_labels(&mut out)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_full_specs() {
        let s = ModelSpec::parse("opus").unwrap();
        assert_eq!(s.label, "opus");
        assert_eq!(
            s.agent,
            Agent::Claude { model: Some("claude-opus-5-5".into()), effort: Some("medium".into()) }
        );
        let s = ModelSpec::parse("sonnet").unwrap();
        assert_eq!(s.label, "sonnet");
        assert_eq!(s.agent.harness(), "claude");
        assert_eq!(s.agent.model(), Some("claude-sonnet-4-6"));

        let s = ModelSpec::parse("haiku").unwrap();
        assert_eq!(s.agent, Agent::Claude { model: Some("claude-haiku-5-5".into()), effort: None });
        assert_eq!(
            ModelSpec::parse("neon").unwrap().agent,
            Agent::Agy { model: Some("gemini-4-neon-medium".into()) }
        );
        let s = ModelSpec::parse("flash").unwrap();
        assert_eq!((s.label.as_str(), s.agent.harness()), ("flash", "agy"));
        let s = ModelSpec::parse("pro").unwrap();
        assert_eq!((s.label.as_str(), s.agent.harness(), s.agent.model()), ("pro", "agy", Some("gemini-2.5-pro")));

        let s = ModelSpec::parse("claude:some-model@high").unwrap();
        assert_eq!(s.label, "some-model");
        assert_eq!(s.agent, Agent::Claude { model: Some("some-model".into()), effort: Some("high".into()) });

        let s = ModelSpec::parse("cmd:/tmp/x/fake-agent.sh").unwrap();
        assert_eq!(s.label, "fake-agent.sh");
        assert!(matches!(s.agent, Agent::Cmd { ref executable } if executable.is_absolute()));
        let s = ModelSpec::parse("cmd:rel/fake.sh").unwrap();
        assert!(matches!(s.agent, Agent::Cmd { ref executable } if executable.is_absolute()));
    }

    #[test]
    fn all_new_harnesses_bare_and_explicit() {
        // Bare harnesses use default model (model = None).
        for (raw, harness, hook) in [
            ("claude", "claude", Some("claude")),
            ("agy", "agy", Some("antigravity")),
            ("codex", "codex", Some("codex")),
            ("gemini", "gemini", Some("gemini")),
            ("amp", "amp", Some("amp")),
            ("cursor", "cursor", Some("cursor")),
            ("opencode", "opencode", Some("opencode")),
            ("copilot", "copilot", Some("copilot")),
        ] {
            let s = ModelSpec::parse(raw).unwrap();
            assert_eq!(s.label, raw);
            assert_eq!(s.agent.harness(), harness);
            assert_eq!(s.agent.model(), None);
            assert_eq!(s.agent.preferred_harness(), hook);
        }

        // Built-in aliases for new harnesses.
        let gpt5 = ModelSpec::parse("gpt5").unwrap();
        assert_eq!((gpt5.label.as_str(), gpt5.agent.harness(), gpt5.agent.model()), ("gpt5", "codex", Some("gpt-5.4")));
        let rush = ModelSpec::parse("amp-rush").unwrap();
        assert_eq!((rush.label.as_str(), rush.agent.harness(), rush.agent.model()), ("amp-rush", "amp", Some("rush")));

        // Provider-prefixed and effort-suffixed specs.
        let oc = ModelSpec::parse("opencode:anthropic/claude-sonnet-4-5").unwrap();
        assert_eq!(oc.label, "anthropic/claude-sonnet-4-5");
        assert_eq!(oc.agent.harness(), "opencode");
        assert_eq!(oc.agent.model(), Some("anthropic/claude-sonnet-4-5"));

        let amp = ModelSpec::parse("amp:anthropic/claude-sonnet-4-5").unwrap();
        assert_eq!(amp.agent.harness(), "amp");
        assert_eq!(amp.agent.model(), Some("anthropic/claude-sonnet-4-5"));

        let codex = ModelSpec::parse("codex:gpt-5.4@high").unwrap();
        assert_eq!(codex.label, "gpt-5.4");
        assert_eq!(codex.agent.model(), Some("gpt-5.4"));
        assert_eq!(codex.agent.effort(), Some("high"));

        let gemini = ModelSpec::parse("gemini:gemini-2.5-pro").unwrap();
        assert_eq!(gemini.agent.harness(), "gemini");
        assert_eq!(gemini.agent.model(), Some("gemini-2.5-pro"));

        let cursor = ModelSpec::parse("cursor:sonnet-4").unwrap();
        assert_eq!(cursor.agent.harness(), "cursor");
        assert_eq!(cursor.agent.model(), Some("sonnet-4"));

        let copilot = ModelSpec::parse("copilot:gpt-5").unwrap();
        assert_eq!(copilot.agent.harness(), "copilot");
        assert_eq!(copilot.agent.model(), Some("gpt-5"));
    }

    #[test]
    fn custom_registry_aliases_drivers_and_cycles() {
        let mut reg = ModelRegistry::builtins();
        reg.apply_yaml(
            r#"
aliases:
  my-gpt: codex:gpt-5.4@high
  local-qwen: ollama-agent:qwen3-coder:32b
  chain: my-gpt
  loop-a: loop-b
  loop-b: loop-a
drivers:
  ollama-agent:
    program: my-agent
    args: ["--model", "{model}", "--prompt", "{task}"]
    args_no_model: ["--prompt", "{task}"]
    hook_target: windsurf
    stream_format: jsonl
"#,
            "models.yaml",
        )
        .unwrap();

        let s = ModelSpec::parse_with_registry("my-gpt", &reg).unwrap();
        assert_eq!(s.label, "my-gpt");
        assert_eq!(s.agent, Agent::Codex { model: Some("gpt-5.4".into()), effort: Some("high".into()) });

        let s = ModelSpec::parse_with_registry("chain", &reg).unwrap();
        assert_eq!(s.label, "chain");
        assert_eq!(s.agent, Agent::Codex { model: Some("gpt-5.4".into()), effort: Some("high".into()) });

        // Ollama tag with colon in model id works cleanly.
        let s = ModelSpec::parse_with_registry("local-qwen", &reg).unwrap();
        assert_eq!(s.label, "local-qwen");
        assert_eq!(s.agent.harness(), "ollama-agent");
        assert_eq!(s.agent.model(), Some("qwen3-coder:32b"));
        assert_eq!(s.agent.preferred_harness(), Some("windsurf"));

        // Bare custom driver works with model = None.
        let bare = ModelSpec::parse_with_registry("ollama-agent", &reg).unwrap();
        assert_eq!(bare.label, "ollama-agent");
        assert_eq!(bare.agent.model(), None);

        // Alias cycle returns an error.
        let err = ModelSpec::parse_with_registry("loop-a", &reg).unwrap_err().to_string();
        assert!(err.contains("cycle"), "{err}");
    }

    #[test]
    fn bad_specs_name_the_accepted_forms() {
        for bad in ["", "gpt", "claude:", "claude:@high", "claude:m@", "codex:", "codex:@high", "agy:", "cmd:", "other:x"] {
            let err = ModelSpec::parse(bad).unwrap_err().to_string();
            assert!(err.contains("claude:<model-id>") && err.contains("haiku"), "{bad}: {err}");
        }
    }

    #[test]
    fn labels_are_unique_and_disambiguated_across_harnesses() {
        assert!(ModelSpec::parse_all(&["opus".into(), "claude:claude-opus-5-5".into()]).is_ok());

        // True duplicates still error with original label.
        let err = ModelSpec::parse_all(&["haiku".into(), "haiku".into()]).unwrap_err().to_string();
        assert!(err.contains("haiku"), "{err}");

        assert_eq!(ModelSpec::parse_all(&["opus,flash".into()]).unwrap().len(), 2);
        assert!(ModelSpec::parse_all(&[]).is_err());

        // Same model across two harnesses -> auto-disambiguated with `<harness>:<label>`.
        let specs = ModelSpec::parse_all(&[
            "claude:claude-sonnet-4-5".into(),
            "opencode:claude-sonnet-4-5".into(),
        ])
        .unwrap();
        assert_eq!(specs[0].label, "claude:claude-sonnet-4-5");
        assert_eq!(specs[1].label, "opencode:claude-sonnet-4-5");

        // Same model with different efforts -> auto-disambiguated with `@<effort>`.
        let specs = ModelSpec::parse_all(&[
            "codex:gpt-5.4@low".into(),
            "codex:gpt-5.4@high".into(),
        ])
        .unwrap();
        assert_eq!(specs[0].label, "gpt-5.4@low");
        assert_eq!(specs[1].label, "gpt-5.4@high");
    }
}
